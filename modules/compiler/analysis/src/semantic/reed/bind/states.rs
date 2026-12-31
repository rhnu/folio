//! Check the owner of stateof without changing ordinary String operations.
use folio_hir::Dispatch;

use super::{Binder, E, ExprId, Place, Symbol, Type, assignable};

impl Binder<'_> {
    /// Keep the state proof through immutable aliases and value-preserving
    /// operations. An arbitrary string-producing expression is still dynamic.
    pub(super) fn state_source(&self, mut id: ExprId) -> Option<ExprId> {
        loop {
            let fact = &self.nodes[id];
            match &fact.kind {
                E::Parenthesized(value)
                | E::Block {
                    tail: Some(value), ..
                }
                | E::Cast {
                    value,
                    target: Type::String,
                } => id = *value,
                E::Place(Place::Frame) => {
                    return self
                        .state_aliases
                        .get(&fact.binding.as_ref()?.definition?)
                        .copied();
                },
                E::Literal(_) if matches!(fact.binding.as_ref()?.symbol, Symbol::State { .. }) => {
                    return Some(id);
                },
                E::Call { callee, .. }
                    if matches!(&self.nodes[*callee].binding.as_ref()?.symbol,
                        Symbol::Intrinsic { name } if name == "GetState") =>
                {
                    return Some(id);
                },
                _ => return None,
            }
        }
    }

    pub(super) fn check_state_comparison(&mut self, left: ExprId, right: ExprId) {
        for (get, state) in [(left, right), (right, left)] {
            if let Some(id) = self.state_source(get)
                && let E::Call {
                    target: Some(target),
                    ..
                } = &self.nodes[id].kind
                && let Dispatch::Method { receiver } = target.dispatch
            {
                self.check_state_target(receiver, state);
                return;
            }
        }
    }

    pub(super) fn check_state_target(&mut self, receiver: Option<ExprId>, state: ExprId) {
        let Some(id) = self.state_source(state) else {
            return;
        };
        let Some(binding) = &self.nodes[id].binding else {
            return;
        };
        let Symbol::State { script, name } = &binding.symbol else {
            return;
        };
        let receiver = self.method_owner(receiver);
        if !assignable(
            self.world,
            &Type::Script(receiver.into()),
            &Type::Script(script.clone()),
        ) {
            self.facts.conflict(
                self.nodes[state].span,
                "reed.state-target",
                format!("state {script}.{name} does not belong to {receiver} or its ancestors"),
                binding.definition,
            );
        }
    }
}
