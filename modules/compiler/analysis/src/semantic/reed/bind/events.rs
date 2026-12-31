//! SKSE registration and unregistration consume checked module events as Strings.
use folio_hir::{Argument, ExprId, MemberNamespace};

use super::{
    super::Registration, Binder, Entry, MemberKind, ParameterDefault, Symbol, Type, World,
    assignable,
};

impl Entry {
    pub(super) fn accepts_mod_event(&self) -> bool {
        let arity = match self.info.name.as_str() {
            "RegisterForModEvent" => 2,
            "UnregisterForModEvent" => 1,
            _ => return false,
        };
        matches!(self.owner(), "Form" | "Alias" | "ActiveMagicEffect")
            && self.external_callback()
            && self.info.kind == MemberKind::Function
            && self.info.native
            && self.info.ty == Type::Void
            && self.info.parameters.len() == arity
            && self
                .info
                .parameters
                .iter()
                .all(|p| matches!(p, (_, Type::String, ParameterDefault::Required)))
    }
}

impl Registration {
    pub(in super::super) fn matches(&self, world: &World, owner: &str, callback: &str) -> bool {
        if !assignable(
            world,
            &Type::Script(self.receiver.clone()),
            &Type::Script(owner.into()),
        ) {
            return false;
        }
        let Some(entry) = world
            .entry(&self.receiver, callback, true)
            .filter(Entry::external_callback)
        else {
            return false;
        };
        let Some(Symbol::ModEvent { script, name }) = &self.event else {
            return true;
        };
        let contract = &world.reed.units[script].names.members[name].info;
        entry.info.kind == MemberKind::Event
            && entry.info.parameters.len() == contract.parameters.len()
            && entry
                .info
                .parameters
                .iter()
                .zip(&contract.parameters)
                .all(|((_, actual, _), (_, expected, _))| actual.same_type(expected))
    }
}

impl Binder<'_> {
    pub(super) fn check_mod_event(&mut self, receiver: Option<ExprId>, arguments: &[Argument]) {
        let argument = |index| {
            arguments
                .iter()
                .find(|arg| arg.parameter == Some(index))
                .map(|arg| &self.nodes[arg.value])
        };
        let event = argument(0).and_then(|expr| expr.binding.as_ref());
        let contract = if let Some(event) = event
            && let Symbol::ModEvent { script, name } = &event.symbol
        {
            let declaration = &self.world.reed.units[script].names.members[name];
            // Value lookup already diagnosed an inaccessible event name.
            if !declaration.visible(&self.scope.owner)
                || !self
                    .world
                    .require_mod_events(event.name.span, &mut self.facts)
            {
                return;
            }
            Some((event, declaration))
        } else {
            None
        };
        let Some(value) = argument(1) else {
            return;
        };
        let registration = Registration {
            callback: value.span,
            receiver: self.method_owner(receiver).into(),
            event: contract.map(|(event, _)| event.symbol.clone()),
        };
        self.facts.registrations.push(registration.clone());
        if value.ty == Type::Error {
            return;
        }
        let Some(Symbol::Member {
            namespace: MemberNamespace::Callable,
            script: owner,
            name: callback,
        }) = value.binding.as_ref().map(|b| &b.symbol)
        else {
            if let Some((_, declaration)) = contract {
                self.facts.conflict(
                    value.span,
                    "reed.mod-event-callback",
                    "a module event requires nameof with an exported instance callback",
                    declaration.info.definition,
                );
            }
            return;
        };
        if !registration.matches(self.world, owner, callback) {
            let receiver = &registration.receiver;
            if let Some((_, declaration)) = contract {
                self.facts.conflict(
                    value.span,
                    "reed.mod-event-signature",
                    format!(
                        "{receiver}.{callback} must be an exported instance event matching {}.{}",
                        declaration.owner(),
                        declaration.info.name
                    ),
                    declaration.info.definition,
                );
            } else {
                self.facts.error(
                    value.span,
                    "reed.callback-target",
                    format!(
                        "{owner}.{callback} is not an exported instance callback on {receiver}"
                    ),
                );
            }
        }
    }
}
