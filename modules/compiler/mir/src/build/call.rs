//! Evaluate receiver and arguments in source order. The call itself contains
//! only stable operands in declaration order, with omitted defaults filled in.
use folio_hir::{
    Argument, CallTarget, Constant, Dispatch as BoundDispatch, ExprId, ExpressionFact,
    ExpressionKind, Place, Type,
};

use super::{Builder, Effect};
use crate::{Dispatch, Operand, Rvalue};

impl Builder<'_> {
    pub(super) fn effects(&mut self, id: ExprId) -> Effect {
        if let Some(effect) = self.effects[id.index()] {
            return effect;
        }
        let effect = match &self.body[id].kind {
            ExpressionKind::Block { statements, tail } => {
                if statements.is_empty() {
                    tail.map_or(Effect::Pure, |value| self.effects(value))
                } else {
                    Effect::Write
                }
            },
            ExpressionKind::If {
                condition,
                then_branch,
                else_if,
                else_branch,
            } => else_if
                .iter()
                .fold(
                    self.effects(*condition).max(self.effects(*then_branch)),
                    |effect, (test, branch)| {
                        effect.max(self.effects(*test)).max(self.effects(*branch))
                    },
                )
                .max(else_branch.map_or(Effect::Pure, |id| self.effects(id))),
            ExpressionKind::Call {
                target, arguments, ..
            } => {
                // The bound dispatch owns evaluation of the receiver. The
                // syntactic callee can be a bare name even for a bound method.
                let receiver = match target.as_ref().map(|target| &target.dispatch) {
                    Some(
                        BoundDispatch::Method { receiver: Some(id) }
                        | BoundDispatch::ArrayFind { array: id, .. },
                    ) => self.effects(*id),
                    _ => Effect::Pure,
                };
                arguments
                    .iter()
                    .fold(Effect::Call.max(receiver), |effect, arg| {
                        effect.max(self.effects(arg.value))
                    })
            },
            ExpressionKind::Place(Place::Property { receiver }) => {
                receiver.map_or(Effect::Call, |id| self.effects(id).max(Effect::Call))
            },
            ExpressionKind::Binary { left, right, .. }
            | ExpressionKind::Place(Place::Element {
                array: left,
                index: right,
            }) => self.effects(*left).max(self.effects(*right)),
            ExpressionKind::Parenthesized(value)
            | ExpressionKind::AssumeSome(value)
            | ExpressionKind::Member { owner: value, .. }
            | ExpressionKind::Cast { value, .. }
            | ExpressionKind::Unary { operand: value, .. }
            | ExpressionKind::ArrayLength { array: value, .. }
            | ExpressionKind::NewArray { length: value, .. } => self.effects(*value),
            ExpressionKind::Literal(_)
            | ExpressionKind::Place(Place::Field | Place::Frame | Place::AutoProperty { .. })
            | ExpressionKind::Reference(_)
            | ExpressionKind::Missing => Effect::Pure,
        };
        self.effects[id.index()] = Some(effect);
        effect
    }

    fn dispatch(&mut self, dispatch: &BoundDispatch, effect: Effect) -> Option<Dispatch> {
        Some(match dispatch {
            BoundDispatch::Method { receiver } => Dispatch::Method {
                receiver: if let Some(id) = receiver {
                    self.check_receiver(*id);
                    self.operand(*id, effect)?
                } else {
                    Operand::SelfRef
                },
            },
            BoundDispatch::Parent => Dispatch::Parent,
            BoundDispatch::Global { script } => Dispatch::Global {
                script: script.clone(),
            },
            BoundDispatch::ArrayFind { array, reverse } => {
                self.check_receiver(*array);
                Dispatch::ArrayFind {
                    array: self.operand(*array, effect)?,
                    reverse: *reverse,
                }
            },
        })
    }

    pub(super) fn call(
        &mut self,
        expr: &ExpressionFact,
        target: &CallTarget,
        arguments: &[Argument],
        defaults: &[Option<(Type, Constant)>],
    ) -> Option<Operand> {
        if defaults.len() != target.parameters.len() {
            self.issue(
                "lowering.call-arity",
                "call argument binding is incomplete",
                expr.span,
            );
            return None;
        }
        let mut after = vec![Effect::Pure; arguments.len()];
        let mut effect = Effect::Pure;
        for (index, arg) in arguments.iter().enumerate().rev() {
            after[index] = effect;
            if effect != Effect::Write {
                effect = effect.max(self.effects(arg.value));
            }
        }
        let dispatch = self.dispatch(&target.dispatch, effect)?;
        let mut ordered = vec![None; target.parameters.len()];
        for (arg, effects) in arguments.iter().zip(after) {
            let actual = &self.body[arg.value];
            let Some(slot) = arg
                .parameter
                .filter(|&n| n < ordered.len() && ordered[n].is_none() && defaults[n].is_none())
            else {
                self.issue(
                    "lowering.call-binding",
                    "call argument mapping is invalid",
                    actual.span,
                );
                return None;
            };
            let operand = self.operand(arg.value, effects)?;
            let expected = &target.parameters[slot];
            self.check_presence(actual.result_type(), expected, actual.span);
            // T and T? use the same runtime representation. A subtype
            // conversion still needs an explicit conversion in the HIR.
            let widening = matches!(expected, Type::Nullable(ty)
                if actual.result_type() == &Type::None || actual.result_type().same_type(ty));
            if !widening && !actual.result_type().same_type(expected) {
                self.issue(
                    "lowering.call-type",
                    "argument lacks the required conversion",
                    actual.span,
                );
                return None;
            }
            ordered[slot] = Some(operand);
        }
        let arguments = ordered
            .into_iter()
            .enumerate()
            .map(|(slot, value)| {
                if let Some(value) = value {
                    return Some(value);
                }
                let Some((ty, literal)) = defaults[slot].as_ref() else {
                    self.issue(
                        "lowering.call-default",
                        "required argument is missing",
                        expr.span,
                    );
                    return None;
                };
                if !ty.same_type(&target.parameters[slot]) {
                    self.issue(
                        "target.call-default",
                        "default argument type does not match the parameter",
                        expr.span,
                    );
                    return None;
                }
                if matches!(literal.value(), Some(folio_hir::ConstantValue::None)) {
                    self.check_presence(&Type::None, ty, expr.span);
                }
                Some(Operand::Constant {
                    ty: ty.clone(),
                    literal: literal.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(self.compute(
            &expr.ty,
            Rvalue::Call {
                name: target.name.clone(),
                dispatch,
                arguments,
            },
            expr.span,
        ))
    }
}
