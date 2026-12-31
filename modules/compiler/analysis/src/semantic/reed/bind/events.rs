//! SKSE module events can only be consumed at the checked registration call.
//! The runtime still receives two Strings in the original argument order.
use folio_hir::{Argument, ExprId, MemberNamespace};

use super::{Binder, Entry, MemberKind, ParameterDefault, Symbol, Type, assignable};

impl Entry {
    pub(super) fn registers_mod_event(&self) -> bool {
        self.info.name == "RegisterForModEvent"
            && matches!(self.owner(), "Form" | "Alias" | "ActiveMagicEffect")
            && self.external_callback()
            && self.info.kind == MemberKind::Function
            && self.info.native
            && self.info.ty == Type::Void
            && matches!(
                &self.info.parameters[..],
                [
                    (_, Type::String, ParameterDefault::Required),
                    (_, Type::String, ParameterDefault::Required)
                ]
            )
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
        let Some(event) = argument(0).and_then(|expr| expr.binding.as_ref()) else {
            return;
        };
        let Symbol::ModEvent { script, name } = &event.symbol else {
            return;
        };
        let declaration = &self.world.reed.units[script].names.members[name];
        // Value lookup already diagnosed an inaccessible event name.
        if !declaration.visible(&self.scope.owner)
            || !self
                .world
                .require_mod_events(event.name.span, &mut self.facts)
        {
            return;
        }
        let contract = &declaration.info;
        let Some(value) = argument(1) else {
            return;
        };
        if value.ty == Type::Error {
            return;
        }
        let Some(Symbol::Member {
            namespace: MemberNamespace::Callable,
            script: owner,
            name: callback,
        }) = value.binding.as_ref().map(|b| &b.symbol)
        else {
            self.facts.conflict(
                value.span,
                "reed.mod-event-callback",
                "a module event requires nameof with an exported instance callback",
                contract.definition,
            );
            return;
        };
        let receiver = self.method_owner(receiver);
        let entry = self.world.entry(receiver, callback, true);
        if !assignable(
            self.world,
            &Type::Script(receiver.into()),
            &Type::Script(owner.clone()),
        ) || !entry.as_ref().is_some_and(|entry| {
            entry.external_callback()
                && entry.info.kind == MemberKind::Event
                && entry.info.parameters.len() == contract.parameters.len()
                && entry
                    .info
                    .parameters
                    .iter()
                    .zip(&contract.parameters)
                    .all(|((_, actual, _), (_, expected, _))| actual.same_type(expected))
        }) {
            self.facts.conflict(value.span, "reed.mod-event-signature",
                format!("{receiver}.{callback} must be an exported instance event matching {script}.{name}"),
                contract.definition);
        }
    }
}
