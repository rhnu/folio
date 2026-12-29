//! Automatic storage is independent of the permissions on each accessor.
use super::{
    Access, Collector, Entry, HirMemberKind, Implementation, MemberFact, MemberInfo, MemberKind,
    MemberNamespace, ParameterDefault, ParameterFact, PropertyForm, Symbol, Type, ast,
    implementation, insert, modifiers, runtime_symbol,
};

impl<'a> Collector<'a, '_> {
    pub(super) fn property(&mut self, member: &'a ast::Member, property: &'a ast::Property) {
        let part = self.part;
        let at = part.at(&member.name);
        modifiers(
            part,
            &member.modifiers,
            &["pub", "private", "export"],
            &["editor"],
            self.facts,
        );
        if self.module() {
            self.facts.error(
                at,
                "folio.module-member",
                "a module cannot declare instance properties",
            );
            return;
        }
        let access = Access::explicit(&member.modifiers).unwrap_or(Access::Private);
        let ty = self.ty(&property.ty);
        let editor = member.modifiers.annotated("editor");
        let (auto, read, write) = self.property_access(member, property, access);
        // Uninitialized automatic storage already requires a nullable type.
        if write == Some(Access::Export) && (!auto || property.initializer.is_some()) {
            self.exported_input(&property.ty, &ty);
        }
        let initial_literal = if auto {
            self.storage(at, &ty, property.initializer.as_ref())
        } else {
            None
        };
        let symbol = runtime_symbol(part, member, MemberNamespace::Property, access, None, None);
        let entry = Entry {
            info: MemberInfo {
                name: member.name.text.clone(),
                ty: ty.clone(),
                kind: MemberKind::Property,
                global: false,
                native: false,
                parameters: Vec::new(),
                definition: Some(at),
                property: if auto {
                    PropertyForm::Auto
                } else {
                    PropertyForm::Manual {
                        readable: read.is_some(),
                        writable: write.is_some(),
                    }
                },
            },
            symbol: symbol.clone(),
            access,
            read,
            write,
            inline: None,
            constant: None,
        };
        let runtime = entry.runtime().to_owned();
        if !insert(self.world, part, None, entry, self.facts) {
            return;
        }
        self.add(
            MemberFact {
                symbol,
                ty: ty.clone(),
                kind: HirMemberKind::Property {
                    auto,
                    read_only: false,
                },
                flags: if editor {
                    Vec::new()
                } else {
                    vec!["Hidden".into()]
                },
                initial_literal,
                span: at,
                parameters: Vec::new(),
            },
            None,
            false,
        );
        self.accessor_bodies(member, property, &runtime, &ty);
    }

    fn property_access(
        &mut self,
        member: &ast::Member,
        property: &ast::Property,
        access: Access,
    ) -> (bool, Option<Access>, Option<Access>) {
        let part = self.part;
        let at = part.at(&member.name);
        let editor = member.modifiers.annotated("editor");
        let auto = property.computed.is_none()
            && property
                .accessors
                .iter()
                .all(|a| matches!(a.body, ast::Body::Declaration));
        let mut read = (auto || property.computed.is_some()).then_some(access);
        let mut write = auto.then_some(access);
        let mut seen = std::collections::HashSet::new();
        for accessor in &property.accessors {
            let here = part.at(&accessor.name);
            let name = accessor.name.text.as_str();
            if !seen.insert(name) {
                self.facts.error(
                    here,
                    "folio.duplicate-accessor",
                    format!("duplicate {name} accessor"),
                );
            }
            modifiers(
                part,
                &accessor.modifiers,
                &["private", "pub", "export"],
                &[],
                self.facts,
            );
            let restriction = Access::explicit(&accessor.modifiers);
            if restriction.is_some_and(|a| a >= access) {
                self.facts.error(
                    here,
                    "folio.accessor-access",
                    "an explicit accessor permission must narrow the property permission",
                );
            }
            if !auto && matches!(accessor.body, ast::Body::Declaration) {
                self.facts.error(
                    here,
                    "folio.accessor-body",
                    "a manual property cannot mix automatic and implemented accessors",
                );
            }
            if auto && accessor.parameter.is_some() {
                self.facts.error(
                    here,
                    "folio.accessor-body",
                    "only a setter with a body accepts a parameter",
                );
            }
            let permission = Some(restriction.unwrap_or(access));
            if name == "get" {
                read = permission;
            } else {
                write = permission;
            }
        }
        if editor && !auto {
            self.facts.error(
                at,
                "folio.editor-property",
                "@editor requires writable automatic storage",
            );
        }
        if !auto && property.initializer.is_some() {
            self.facts.error(
                at,
                "folio.property-initializer",
                "a manual property cannot have a storage initializer",
            );
        }
        if let Some(parent) = self
            .world
            .exact_script(part.name())
            .and_then(|script| script.parent.as_deref())
            && let Some(base) = self.world.entry(parent, &member.name.text, false)
            && base.info.kind == MemberKind::Property
            && base.access != Access::Private
        {
            self.facts.conflict(
                at,
                "folio.property-override",
                "an inherited property cannot be redeclared",
                base.info.definition,
            );
        }
        (auto, read, write)
    }

    fn accessor_bodies(
        &mut self,
        member: &ast::Member,
        property: &'a ast::Property,
        runtime: &str,
        ty: &Type,
    ) {
        let part = self.part;
        if let Some(expr) = &property.computed {
            self.accessor(
                runtime,
                ty,
                &member.name,
                None,
                Implementation::Expression(expr),
            );
        }
        for accessor in &property.accessors {
            if let Some(body) = implementation(&accessor.body) {
                if accessor.name.text == "set" && accessor.parameter.is_none() {
                    self.facts.error(
                        part.at(&accessor.name),
                        "folio.setter-parameter",
                        "name the input value with set(value)",
                    );
                }
                self.accessor(
                    runtime,
                    ty,
                    &accessor.name,
                    accessor.parameter.as_ref(),
                    body,
                );
            }
        }
    }

    fn accessor(
        &mut self,
        property: &str,
        ty: &Type,
        name: &ast::Name,
        parameter: Option<&ast::Name>,
        body: Implementation<'a>,
    ) {
        let setter = name.text == "set" && parameter.is_some();
        let parameters = parameter
            .into_iter()
            .map(|p| ParameterFact {
                name: p.text.clone(),
                ty: ty.clone(),
                default: ParameterDefault::Required,
                span: self.part.at(p),
            })
            .collect();
        self.add(
            MemberFact {
                symbol: Symbol::PropertyAccessor {
                    script: self.part.name().into(),
                    property: property.into(),
                    name: if setter { "Set".into() } else { "Get".into() },
                },
                kind: HirMemberKind::Function {
                    event: false,
                    global: false,
                    native: false,
                },
                ty: if setter { Type::Void } else { ty.clone() },
                parameters,
                flags: Vec::new(),
                initial_literal: None,
                span: self.part.at(name),
            },
            Some(body),
            false,
        );
    }
}
