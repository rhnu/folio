//! Name and member lookup with the existing binding precedence.
use folio_hir::ReceiverKind;

use super::{
    super::{MemberInfo, ScriptInfo},
    Access, Binding, MemberKind, NameRef, Scope, Symbol, Type, key, lookup_callable_member,
    lookup_member, lookup_state_member, state_runtime_intrinsic_type,
};

/// Fields and properties remain accessible alongside the generated state methods.
fn selects_value(access: Access, kind: Option<MemberKind>) -> bool {
    access != Access::Callee && matches!(kind, Some(MemberKind::Variable | MemberKind::Property))
}

fn member_binding(
    name: &NameRef,
    script: &ScriptInfo,
    member: &MemberInfo,
) -> (Type, Option<Binding>) {
    (
        member.ty.clone(),
        Some(Binding {
            name: name.clone(),
            symbol: Symbol::Member {
                namespace: member.kind.namespace(),
                script: script.name.clone(),
                name: member.name.clone(),
            },
            definition: member.definition,
        }),
    )
}

impl Scope<'_> {
    pub(super) fn resolve_name(
        &mut self,
        name: &NameRef,
        access: Access,
    ) -> (Type, Option<Binding>) {
        if let Some(local) = self.locals.get(&key(&name.text)) {
            return (
                local.ty.clone(),
                Some(Binding {
                    name: name.clone(),
                    symbol: local.symbol.clone(),
                    definition: Some(local.definition),
                }),
            );
        }
        if let Some(receiver) = self.resolve_receiver(name) {
            return receiver;
        }
        let member = self.resolve_script_member(&self.script.name, &name.text, access, None);
        if !selects_value(access, member.map(|(_, item)| item.kind))
            && let Some(ty) = state_runtime_intrinsic_type(&name.text)
        {
            if self.global {
                self.issue(
                    "semantic.instance-member",
                    "state runtime methods require an instance",
                    name.span,
                );
                return (Type::Error, None);
            }
            return (
                ty,
                Some(Binding {
                    name: name.clone(),
                    symbol: Symbol::Intrinsic {
                        name: name.text.clone(),
                    },
                    definition: None,
                }),
            );
        }
        if access == Access::Callee
            && let Some(state) = &self.state
            && let Some((owner, member)) =
                lookup_state_member(self.world, &self.script.name, state, &name.text)
        {
            return (
                member.ty.clone(),
                Some(Binding {
                    name: name.clone(),
                    symbol: Symbol::StateMember {
                        script: owner.name.clone(),
                        state: state.clone(),
                        name: member.name.clone(),
                    },
                    definition: member.definition,
                }),
            );
        }
        if let Some((owner, member)) = member {
            if self.global && !member.global {
                self.issue(
                    "semantic.instance-member",
                    "instance member requires an explicit receiver in a global function",
                    name.span,
                );
                return (Type::Error, None);
            }
            return member_binding(name, owner, member);
        }
        if let Some(script) = self.world.scripts.get(&key(&name.text)) {
            return (
                Type::Script(script.name.clone()),
                Some(Binding {
                    name: name.clone(),
                    symbol: Symbol::Script(script.name.clone()),
                    definition: script.definition,
                }),
            );
        }
        self.resolve_imported_name(name)
    }

    fn resolve_receiver(&mut self, name: &NameRef) -> Option<(Type, Option<Binding>)> {
        if name.text.eq_ignore_ascii_case("self") {
            if self.global {
                self.issue(
                    "semantic.instance-member",
                    "Self is not available in a global function",
                    name.span,
                );
                return Some((Type::Error, None));
            }
            return Some((
                Type::Script(self.script.name.clone()),
                Some(Binding {
                    name: name.clone(),
                    symbol: Symbol::SelfReceiver {
                        script: self.script.name.clone(),
                    },
                    definition: self.script.definition,
                }),
            ));
        }
        if name.text.eq_ignore_ascii_case("parent")
            && let Some(parent) = &self.script.parent
        {
            return Some((
                Type::Script(parent.clone()),
                Some(Binding {
                    name: name.clone(),
                    symbol: Symbol::ParentReceiver {
                        script: parent.clone(),
                    },
                    definition: self
                        .world
                        .scripts
                        .get(&key(parent))
                        .and_then(|script| script.definition),
                }),
            ));
        }
        None
    }

    fn resolve_script_member<'a>(
        &'a self,
        script: &str,
        name: &str,
        access: Access,
        receiver: Option<ReceiverKind>,
    ) -> Option<(&'a ScriptInfo, &'a MemberInfo)> {
        if access == Access::Callee
            && let Some(callable) = lookup_callable_member(self.world, script, name)
        {
            return Some(callable);
        }
        lookup_member(self.world, script, name, receiver)
    }

    /// Imported globals participate only after local, instance, and script lookup.
    fn resolve_imported_name(&mut self, name: &NameRef) -> (Type, Option<Binding>) {
        let imported = self
            .imports
            .iter()
            .filter_map(|script| lookup_callable_member(self.world, script, &name.text))
            .filter(|(_, member)| member.global)
            .collect::<Vec<_>>();
        if let [(owner, member)] = imported.as_slice() {
            return member_binding(name, owner, member);
        }
        if imported.len() > 1 {
            self.issue(
                "semantic.ambiguous-import",
                format!("ambiguous imported member {}", name.text),
                name.span,
            );
        } else if let Some(definition) = std::iter::once(&self.script.name)
            .chain(self.imports.iter())
            .find_map(|owner| self.world.hidden_definition(owner, &name.text))
        {
            self.issue_related(
                "semantic.not-exported",
                format!("{} is not exported to Papyrus", name.text),
                name.span,
                Some(definition),
            );
        } else {
            self.issue(
                "semantic.unknown-name",
                format!("unknown name {}", name.text),
                name.span,
            );
        }
        (Type::Error, None)
    }

    pub(super) fn resolve_member(
        &mut self,
        receiver: folio_hir::ExprId,
        name: &NameRef,
        access: Access,
    ) -> (Type, Option<Binding>) {
        let owner = &self.nodes[receiver];
        let kind = owner.receiver_kind();
        if kind == ReceiverKind::Parent && access != Access::Callee {
            self.issue(
                "semantic.parent-context",
                "Parent requires an inherited instance function call",
                name.span,
            );
            return (Type::Error, None);
        }
        let member = match &owner.ty {
            Type::Script(script) => {
                self.resolve_script_member(script, &name.text, access, Some(kind))
            },
            _ => None,
        };
        if !selects_value(access, member.map(|(_, item)| item.kind))
            && let Some(signature) = crate::intrinsic_signature(&name.text, Some(&owner.ty))
        {
            if kind == ReceiverKind::Script {
                self.issue(
                    "semantic.instance-member",
                    "state runtime methods require an instance",
                    name.span,
                );
                return (Type::Error, None);
            }
            return (
                signature.result,
                signature.callable.then(|| Binding {
                    name: name.clone(),
                    symbol: Symbol::Intrinsic {
                        name: signature.name,
                    },
                    definition: None,
                }),
            );
        }
        let Type::Script(script_name) = &owner.ty else {
            if owner.ty != Type::Error {
                self.issue(
                    "semantic.no-member",
                    format!("type {:?} has no member {}", owner.ty, name.text),
                    name.span,
                );
            }
            return (Type::Error, None);
        };
        let Some((script, member)) = member else {
            if let Some(definition) = self.world.hidden_definition(script_name, &name.text) {
                self.issue_related(
                    "semantic.not-exported",
                    format!("{} is not exported to Papyrus", name.text),
                    name.span,
                    Some(definition),
                );
            } else if self.world.scripts.contains_key(&key(script_name)) {
                self.issue(
                    "semantic.unknown-member",
                    format!("unknown member {}", name.text),
                    name.span,
                );
            }
            return (Type::Error, None);
        };
        if kind == ReceiverKind::Parent
            && member.kind.namespace() != folio_hir::MemberNamespace::Callable
        {
            self.issue(
                "semantic.parent-context",
                "Parent is only a function call receiver",
                name.span,
            );
            return (Type::Error, None);
        }
        if kind == ReceiverKind::Script && !member.global {
            self.issue(
                "semantic.instance-member",
                format!("{} requires an instance", name.text),
                name.span,
            );
            return (Type::Error, None);
        }
        if kind != ReceiverKind::Script && member.global {
            self.issue(
                "semantic.global-member",
                "global function requires a script qualifier",
                name.span,
            );
            return (Type::Error, None);
        }
        if member.kind == MemberKind::Variable && kind != ReceiverKind::SelfRef {
            self.issue(
                "semantic.foreign-variable",
                "script variables can only be accessed through Self",
                name.span,
            );
            return (Type::Error, None);
        }
        member_binding(name, script, member)
    }
}
