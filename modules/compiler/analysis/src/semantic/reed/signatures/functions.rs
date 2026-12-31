//! A callable's declaration fixes its dispatch identity and public signature.
use super::{
    Access, Collector, Entry, HashSet, HirMemberKind, InlinePolicy, MemberFact, MemberInfo,
    MemberKind, MemberNamespace, ParameterDefault, ParameterFact, PropertyForm, Type, ast,
    constants, contracts, implementation, insert, key, modifiers, runtime_symbol,
};

/// Short event headers supply local bindings only. All runtime names, including
/// those of ignored slots, still come from the original event declaration.
fn event_contract<'a>(function: &ast::Function, inherited: Option<&'a Entry>) -> Option<&'a Entry> {
    inherited.filter(|entry| {
        entry.info.kind == MemberKind::Event
            && !entry.info.global
            && function
                .parameters
                .iter()
                .any(|p| p.ty.is_none() || p.name.text == "_")
    })
}

fn signature_parameters(
    function: &ast::Function,
    parameters: &[ParameterFact],
    inherited_names: bool,
) -> Vec<(String, Type, ParameterDefault)> {
    function
        .parameters
        .iter()
        .zip(parameters)
        .map(|(source, p)| {
            let name = if inherited_names {
                &p.name
            } else {
                &source.name.text
            };
            (name.clone(), p.ty.clone(), p.default.clone())
        })
        .collect()
}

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
        if self.module() && event {
            self.module_event(member, function);
            return;
        }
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
        let (ty, infer) = self.function_result(member, function, state);
        let inherited = self
            .world
            .callable_contract(part.name(), &member.name.text, state);
        let contract = if event {
            event_contract(function, inherited.as_ref())
        } else {
            None
        };
        let parameters = self.parameters(function, event, contract);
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
            parameters: signature_parameters(function, &parameters, contract.is_some()),
        };
        let access =
            contracts::callable(part, member, state, &info, inherited.as_ref(), self.facts);
        self.dispatch_form(member, state, inherited.as_ref(), access);
        if access == Access::Export {
            self.export_parameters(function, &parameters, &info);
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

    fn function_result(
        &mut self,
        member: &ast::Member,
        function: &ast::Function,
        state: Option<&str>,
    ) -> (Type, bool) {
        if let Some(node) = &function.return_type {
            return (self.ty(node), false);
        }
        if matches!(member.kind, ast::MemberKind::Function(_))
            && state.is_none()
            && !member.modifiers.has("override")
            && Access::declared(&member.modifiers) == Access::Private
            && matches!(function.body, ast::Body::Expr(_))
        {
            (Type::Error, true)
        } else {
            (Type::Void, false)
        }
    }

    fn function_form(&mut self, member: &ast::Member, function: &ast::Function, event: bool) {
        let part = self.part;
        let at = part.at(&member.name);
        let mods = &member.modifiers;
        let native = mods.has("native");
        let allowed: &[&str] = if self.module() {
            &["pub", "private", "inline"]
        } else if event && native {
            // Report a single native-access error for any explicit visibility.
            &["pub", "private", "export", "override", "native"]
        } else if event {
            &["export", "override", "native"]
        } else {
            &[
                "pub", "private", "export", "override", "native", "global", "inline",
            ]
        };
        modifiers(part, mods, allowed, &[], self.facts);
        if native && !self.module() && Access::explicit(mods).is_some() {
            self.facts.error(
                at,
                "reed.native-access",
                "native declarations are exported automatically. Remove the visibility modifier",
            );
        }
        if matches!(function.body, ast::Body::EventName(_)) {
            self.facts.error(
                at,
                "reed.module-event",
                "only module events can declare a runtime event name",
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
                if native {
                    "a native declaration ends in a semicolon and cannot supply a body"
                } else {
                    "a function declaring a result must supply a body"
                },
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

    fn export_parameters(
        &mut self,
        function: &ast::Function,
        parameters: &[ParameterFact],
        signature: &MemberInfo,
    ) {
        let mut seen = std::collections::BTreeMap::new();
        for ((parameter, runtime), (name, ..)) in function
            .parameters
            .iter()
            .zip(parameters)
            .zip(&signature.parameters)
        {
            if let Some(node) = &parameter.ty {
                self.exported_input(node, &runtime.ty);
            }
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

    fn parameters(
        &mut self,
        function: &ast::Function,
        event: bool,
        contract: Option<&Entry>,
    ) -> Vec<ParameterFact> {
        let mut seen = HashSet::new();
        let mut runtime = HashSet::new();
        let mut optional = false;
        let mut result = Vec::new();
        for (index, parameter) in function.parameters.iter().enumerate() {
            let at = self.part.at(&parameter.name);
            let name = &parameter.name.text;
            let slot = contract.and_then(|base| base.info.parameters.get(index));
            let ignored = event && name == "_";
            if !ignored && !seen.insert(name) {
                self.facts.error(
                    at,
                    "reed.duplicate-parameter",
                    format!("duplicate parameter {name}"),
                );
            }
            if event && (parameter.ty.is_none() || ignored) && slot.is_none() {
                self.facts.error(
                    at,
                    "reed.event-parameter",
                    "give this event parameter a name and type. Only a known event slot permits _ or an omitted type",
                );
            }
            let ty = if let Some(node) = &parameter.ty {
                self.ty(node)
            } else {
                slot.map_or(Type::Error, |(_, ty, _)| ty.clone())
            };
            let default = if let Some(expr) = &parameter.default {
                optional = true;
                if event && (self.module() || contract.is_some()) {
                    self.facts.error(
                        super::span(self.part.file, expr.range),
                        "reed.event-default",
                        "a module event or abbreviated event implementation cannot declare defaults",
                    );
                }
                constants::initializer(self.world, self.part, self.facts, expr, &ty)
                    .map_or(ParameterDefault::Required, ParameterDefault::Literal)
            } else if let Some((_, _, default)) = slot {
                default.clone()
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
            let name = if let Some((contract_name, ..)) = slot {
                contract_name.clone()
            } else if !runtime.insert(key(name))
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

    fn module_event(&mut self, member: &ast::Member, function: &ast::Function) {
        let part = self.part;
        let at = part.at(&member.name);
        modifiers(
            part,
            &member.modifiers,
            &["pub", "private"],
            &[],
            self.facts,
        );
        self.world.require_mod_events(at, self.facts);
        if function.return_type.is_some() {
            self.facts
                .error(at, "reed.event-return", "an event has no return type");
        }
        let ast::Body::EventName(expr) = &function.body else {
            self.facts.error(
                at,
                "reed.module-event",
                "a module event declares a runtime name with = and a string literal",
            );
            return;
        };
        let parameters = self.parameters(function, true, None);
        let mut signature = Vec::with_capacity(parameters.len());
        for (source, parameter) in function.parameters.iter().zip(parameters) {
            if let Some(node) = &source.ty {
                self.exported_input(node, &parameter.ty);
            }
            signature.push((source.name.text.clone(), parameter.ty, parameter.default));
        }
        let Some(value) = constants::initializer(self.world, part, self.facts, expr, &Type::String)
        else {
            return;
        };
        if !matches!(value.value(), Some(folio_hir::ConstantValue::String(s)) if !s.is_empty()) {
            self.facts.error(
                super::span(part.file, expr.range),
                "reed.mod-event-name",
                "the runtime event name must not be empty",
            );
            return;
        }
        let symbol = super::Symbol::ModEvent {
            script: part.name().into(),
            name: member.name.text.clone(),
        };
        let access = if member.modifiers.has("pub") {
            Access::Public
        } else {
            Access::Private
        };
        let mut entry = Entry::named(part, &member.name, access, symbol.clone(), Type::String);
        entry.info.parameters = signature;
        entry.constant = Some(value);
        if insert(self.world, part, None, entry, self.facts) {
            self.facts.declare(at, symbol, Type::String);
        }
    }
}
