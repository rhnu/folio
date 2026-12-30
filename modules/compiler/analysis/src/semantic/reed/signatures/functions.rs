//! A callable's declaration fixes its dispatch identity and public signature.
use super::{
    Access, Collector, Entry, HashSet, HirMemberKind, InlinePolicy, MemberFact, MemberInfo,
    MemberKind, MemberNamespace, ParameterDefault, ParameterFact, PropertyForm, Type, ast,
    constants, contracts, implementation, insert, key, modifiers, runtime_symbol,
};

impl<'a> Collector<'a, '_> {
    pub(super) fn function(
        &mut self,
        member: &'a ast::Member,
        function: &'a ast::Function,
        state: Option<&str>,
    ) {
        let part = self.part;
        let at = part.at(&member.name);
        let event = matches!(member.kind, ast::MemberKind::Event(_));
        let mods = &member.modifiers;
        let global = self.module() || mods.has("global");
        let native = mods.has("native");
        let inline = if mods.has("inline") {
            Some(InlinePolicy::Always)
        } else if self.module() {
            Some(InlinePolicy::Prefer)
        } else {
            None
        };
        self.function_form(member, function, event);
        let infer = !event
            && state.is_none()
            && !mods.has("override")
            && Access::explicit(mods).unwrap_or(Access::Private) == Access::Private
            && function.return_type.is_none()
            && matches!(function.body, ast::Body::Expr(_));
        let ty = if let Some(node) = &function.return_type {
            self.ty(node)
        } else if infer {
            Type::Error
        } else {
            Type::Void
        };
        let parameters = self.parameters(function);
        let info = MemberInfo {
            name: member.name.text.clone(),
            ty: ty.clone(),
            kind: if event {
                MemberKind::Event
            } else {
                MemberKind::Function
            },
            global,
            native,
            property: PropertyForm::NotProperty,
            definition: Some(at),
            parameters: function
                .parameters
                .iter()
                .zip(&parameters)
                .map(|(source, p)| (source.name.text.clone(), p.ty.clone(), p.default.clone()))
                .collect(),
        };
        let (access, inherited) =
            contracts::callable(self.world, part, member, state, &info, self.facts);
        self.dispatch_form(member, state, inherited.as_ref(), access);
        if access == Access::Export {
            self.export_parameters(function, &parameters);
            if let Some(node) = &function.return_type {
                self.check_external_type(node, &ty);
            }
        }
        let symbol = runtime_symbol(
            part,
            member,
            MemberNamespace::Callable,
            access,
            state,
            inherited.as_ref(),
        );
        let entry = Entry {
            symbol: symbol.clone(),
            info,
            access,
            read: None,
            write: None,
            inline,
            constant: None,
        };
        if !insert(self.world, part, state, entry, self.facts) {
            return;
        }
        let id = self.add(
            MemberFact {
                symbol,
                kind: HirMemberKind::Function {
                    event,
                    global,
                    native,
                },
                ty,
                parameters,
                flags: Vec::new(),
                initial_literal: None,
                span: at,
            },
            implementation(&function.body),
            infer,
        );
        if let Some(policy) = inline {
            self.script.inline.insert(id, policy);
        }
    }

    fn function_form(&mut self, member: &ast::Member, function: &ast::Function, event: bool) {
        let part = self.part;
        let at = part.at(&member.name);
        let mods = &member.modifiers;
        let native = mods.has("native");
        let allowed: &[&str] = if self.module() {
            &["pub", "private", "inline"]
        } else if event {
            &["export", "override", "native"]
        } else {
            &[
                "pub", "private", "export", "override", "native", "global", "inline",
            ]
        };
        modifiers(part, mods, allowed, &[], self.facts);
        if self.module() && event {
            self.facts.error(
                at,
                "reed.module-member",
                "a module cannot respond to events",
            );
        }
        if event && function.return_type.is_some() {
            self.facts
                .error(at, "reed.event-return", "an event has no return type");
        }
        if native != matches!(function.body, ast::Body::Declaration) {
            self.facts.error(
                at,
                "reed.function-body",
                "a native declaration ends in a semicolon and other functions require bodies",
            );
        }
    }

    fn dispatch_form(
        &mut self,
        member: &ast::Member,
        state: Option<&str>,
        inherited: Option<&Entry>,
        access: Access,
    ) {
        let at = self.part.at(&member.name);
        let inline = member.modifiers.has("inline");
        let native = member.modifiers.has("native");
        let event = matches!(member.kind, ast::MemberKind::Event(_));
        if state.is_some()
            && let Some(base) = inherited
            && self.script.inline.iter().any(|(id, policy)| {
                *policy == InlinePolicy::Always && self.script.members[id.0].symbol == base.symbol
            })
        {
            self.facts.conflict(
                at,
                "reed.inline-dispatch",
                "a state cannot replace an explicitly inlined method",
                base.info.definition,
            );
        }
        if inline
            && (state.is_some()
                || inherited.is_some()
                || native
                || event
                || (!self.module() && access != Access::Private))
        {
            self.facts.error(
                at,
                "reed.inline-dispatch",
                "explicit inline requires a statically bound function with a body",
            );
        }
        if native && access != Access::Export {
            self.facts.error(
                at,
                "reed.native-abi",
                "a native function requires an exported runtime name",
            );
        }
    }

    fn export_parameters(&mut self, function: &ast::Function, parameters: &[ParameterFact]) {
        let mut seen = std::collections::BTreeMap::new();
        for (parameter, runtime) in function.parameters.iter().zip(parameters) {
            self.exported_input(&parameter.ty, &runtime.ty);
            let name = &parameter.name.text;
            if let Some(first) = seen.insert(key(name), runtime.span) {
                self.facts.conflict(
                    runtime.span,
                    "reed.abi-collision",
                    format!("exported parameter {name} must be unique ignoring case"),
                    Some(first),
                );
            } else if !self.script.dialect.is_identifier(name) || runtime.name != *name {
                self.facts.error(
                    runtime.span,
                    "reed.export-name",
                    format!("{name} is not a valid Papyrus parameter name"),
                );
            }
        }
    }

    fn parameters(&mut self, function: &ast::Function) -> Vec<ParameterFact> {
        let mut seen = HashSet::new();
        let mut runtime = HashSet::new();
        let mut optional = false;
        let mut result = Vec::new();
        for parameter in &function.parameters {
            let at = self.part.at(&parameter.name);
            let name = &parameter.name.text;
            if !seen.insert(name) {
                self.facts.error(
                    at,
                    "reed.duplicate-parameter",
                    format!("duplicate parameter {name}"),
                );
            }
            let ty = self.ty(&parameter.ty);
            let default = if let Some(expr) = &parameter.default {
                optional = true;
                constants::initializer(self.world, self.part, self.facts, expr, &ty)
                    .map_or(ParameterDefault::Required, ParameterDefault::Literal)
            } else {
                if optional {
                    self.facts.error(
                        at,
                        "reed.parameter-order",
                        "a required parameter cannot follow an optional parameter",
                    );
                }
                ParameterDefault::Required
            };
            let name = if !runtime.insert(key(name))
                || key(name).starts_with("__reed_")
                || name.eq_ignore_ascii_case("self")
            {
                format!("__reed_arg_{}", result.len())
            } else {
                name.clone()
            };
            result.push(ParameterFact {
                name,
                ty,
                default,
                span: at,
            });
        }
        result
    }
}
