//! Values, short-circuit paths and joins of expression-valued blocks.
use folio_hir::{
    BinaryOperator, BinaryOperatorToken, ExprId, ExpressionFact, ExpressionKind, MemberNamespace,
    Symbol, Type, UnaryOperator,
};

use super::{Builder, Effect};
use crate::{BlockId, LocalId, Op, Operand, Rewrite, Rvalue, Storage, Terminator};

impl Builder<'_> {
    /// None means that evaluation diverged or diagnostics have been recorded.
    /// Unit is an ordinary result of a block and still has a successor.
    pub(super) fn expr(&mut self, id: ExprId) -> Option<Operand> {
        if self.stop() {
            return None;
        }
        let expr = &self.body[id];
        let value = self.value(expr)?;
        if expr.ty == Type::Never {
            self.issue(
                "lowering.invalid-divergence",
                "diverging expression has a reachable successor",
                expr.span,
            );
            return None;
        }
        if let Some(target) = &expr.conversion {
            Some(self.convert(value, &expr.ty, target, expr.span, true))
        } else if expr.ty == Type::Void {
            // A backend call still needs a result sink. No caller may read it.
            Some(Operand::Unit)
        } else {
            Some(value)
        }
    }

    fn convert(
        &mut self,
        value: Operand,
        source: &Type,
        target: &Type,
        at: folio_source::SourceSpan,
        implicit: bool,
    ) -> Operand {
        self.check_presence(source, target, at);
        // Enum values and masks already use the same Int slots and literals
        // as their Papyrus callers. Only the source type changes here.
        if matches!(
            (source, target),
            (Type::Enum { .. }, Type::Int) | (Type::Int, Type::Enum { flags: true, .. })
        ) {
            return value;
        }
        self.compute(target, Rvalue::Cast { value, implicit }, at)
    }

    /// Evaluate the expression before applying its contextual conversion.
    fn value(&mut self, expr: &ExpressionFact) -> Option<Operand> {
        Some(match &expr.kind {
            ExpressionKind::Missing => {
                self.issue(
                    "lowering.invalid-expression",
                    "cannot lower an erroneous expression",
                    expr.span,
                );
                return None;
            },
            ExpressionKind::Literal(literal) => {
                if literal.value().is_none() {
                    self.issue("target.invalid-literal", "invalid literal", expr.span);
                    return None;
                }
                if matches!(literal.value(), Some(folio_hir::ConstantValue::None)) {
                    self.check_presence(&Type::None, &expr.ty, expr.span);
                    if expr.ty == Type::None {
                        return Some(Operand::None);
                    }
                }
                Operand::Constant {
                    literal: literal.clone(),
                    ty: expr.ty.clone(),
                }
            },
            ExpressionKind::Reference(_) | ExpressionKind::Member { .. } => self.reference(expr)?,
            ExpressionKind::Place(_) => self.read(expr)?,
            ExpressionKind::Parenthesized(inner) => {
                self.check_presence(self.body[*inner].result_type(), &expr.ty, expr.span);
                self.expr(*inner)?
            },
            ExpressionKind::AssumeSome(inner) => self.assume_some(expr, *inner)?,
            ExpressionKind::Block { statements, tail } => {
                self.block_value(expr, statements, *tail)?
            },
            ExpressionKind::If {
                condition,
                then_branch,
                else_if,
                else_branch,
            } => self.conditional(expr, *condition, *then_branch, else_if, *else_branch)?,
            ExpressionKind::Unary { operator, operand } => self.unary(expr, *operator, *operand)?,
            ExpressionKind::Binary {
                operator,
                left,
                right,
            } => self.binary(expr, *operator, *left, *right)?,
            ExpressionKind::Cast { value, target } => {
                let source = self.body[*value].result_type();
                let value = self.expr(*value)?;
                self.convert(value, source, target, expr.span, false)
            },
            ExpressionKind::ArrayLength { array, .. } => {
                self.check_receiver(*array);
                let array = self.expr(*array)?;
                self.compute(&Type::Int, Rvalue::ArrayLength(array), expr.span)
            },
            ExpressionKind::NewArray {
                element_type,
                length,
            } => {
                let bound = &self.body[*length];
                let length = self.expr(*length)?;
                self.compute(
                    &expr.ty,
                    Rvalue::NewArray {
                        element: element_type.clone(),
                        length_span: bound.span,
                        length,
                        literal: matches!(bound.kind, ExpressionKind::Literal(_)),
                    },
                    expr.span,
                )
            },
            ExpressionKind::Call {
                target,
                arguments,
                parameter_defaults,
                ..
            } => {
                let Some(target) = target else {
                    self.issue("lowering.unbound-call", "call target is unbound", expr.span);
                    return None;
                };
                self.call(expr, target, arguments, parameter_defaults)?
            },
        })
    }

    fn assume_some(&mut self, expr: &ExpressionFact, inner: ExprId) -> Option<Operand> {
        if !matches!(self.body[inner].result_type(), Type::Nullable(ty) if ty.same_type(&expr.ty)) {
            self.issue(
                "lowering.invalid-presence",
                "presence proof does not match the reference type",
                expr.span,
            );
            return None;
        }
        let value = self.expr(inner)?;
        // A guarded local constant can be a typed none. The branch is
        // unreachable at runtime, but its receiver still needs a type.
        if let Operand::Constant { literal, ty } = &value
            && matches!(literal.value(), Some(folio_hir::ConstantValue::None))
        {
            let slot = self.temp(ty, expr.span);
            self.assign(slot, value, expr.span);
            return Some(Operand::Storage(Storage::Local(slot)));
        }
        Some(value)
    }

    fn block_value(
        &mut self,
        expr: &ExpressionFact,
        statements: &[folio_hir::StmtId],
        tail: Option<ExprId>,
    ) -> Option<Operand> {
        let value = self.scope(statements, tail)?;
        if let Some(tail) = tail {
            self.check_presence(self.body[tail].result_type(), &expr.ty, expr.span);
        } else if expr.ty != Type::Void {
            self.issue(
                "lowering.missing-value",
                "a continuing block needs a tail value",
                expr.span,
            );
            return None;
        }
        Some(value)
    }

    fn binary(
        &mut self,
        expr: &ExpressionFact,
        operator: BinaryOperatorToken,
        left: ExprId,
        right: ExprId,
    ) -> Option<Operand> {
        if matches!(operator.kind, BinaryOperator::And | BinaryOperator::Or) {
            return self.short_circuit(expr, operator, left, right);
        }
        let operand_type = self.body[left].result_type().clone();
        let effects = self.effects(right).max(Effect::Call);
        let left = self.operand(left, effects)?;
        let right = self.expr(right)?;
        Some(self.compute(
            &expr.ty,
            Rvalue::Binary {
                operator,
                operand_type,
                left,
                right,
                compound: false,
            },
            expr.span,
        ))
    }

    fn unary(
        &mut self,
        expr: &ExpressionFact,
        operator: UnaryOperator,
        operand: ExprId,
    ) -> Option<Operand> {
        // Only a direct numeric token takes a signed magnitude. A named
        // constant or a previously folded negative already has its value.
        if operator == UnaryOperator::Negative
            && expr.ty == Type::Int
            && self.body[operand].binding.is_none()
            && let ExpressionKind::Literal(literal) = &self.body[operand].kind
            && !literal.spelling().trim_start().starts_with('-')
        {
            let Some(value) = literal.negated_integer() else {
                self.issue(
                    "target.invalid-literal",
                    "signed integer literal cannot be represented",
                    expr.span,
                );
                return None;
            };
            return Some(Operand::SignedInt(value));
        }
        let operand = self.expr(operand)?;
        if operator == UnaryOperator::Positive {
            self.flow.emit(Op::Rewrite(Rewrite::UnaryPlus), expr.span);
            return Some(operand);
        }
        Some(self.compute(&expr.ty, Rvalue::Unary { operator, operand }, expr.span))
    }

    fn short_circuit(
        &mut self,
        expr: &ExpressionFact,
        operator: BinaryOperatorToken,
        left: ExprId,
        right: ExprId,
    ) -> Option<Operand> {
        let dest = self.temp(&Type::Bool, expr.span);
        let left_value = self.expr(left)?;
        self.assign(dest, left_value, self.body[left].span);
        let rhs = self.flow.reserve();
        let end = self.flow.reserve();
        let (when_true, when_false) = if operator.kind == BinaryOperator::Or {
            (end, rhs)
        } else {
            (rhs, end)
        };
        self.flow.terminate(
            Terminator::Branch {
                condition: Operand::Storage(Storage::Local(dest)),
                when_true,
                when_false,
            },
            expr.span,
        );
        self.flow.enter(rhs);
        if let Some(value) = self.expr(right) {
            self.assign(dest, value, self.body[right].span);
            self.flow.terminate(Terminator::Goto(end), expr.span);
        }
        if self.flow.is_open() {
            self.end_detached(expr.span);
        }
        self.flow.enter(end);
        self.flow
            .emit(Op::Rewrite(Rewrite::ShortCircuit), operator.span);
        Some(Operand::Storage(Storage::Local(dest)))
    }

    /// Continuing arms initialize one shared result. When the only possible
    /// result is none, evaluate the arms for effects and forward that literal.
    /// A returning arm has no edge to the join.
    fn conditional(
        &mut self,
        expr: &ExpressionFact,
        condition: ExprId,
        then_branch: ExprId,
        else_if: &[(ExprId, ExprId)],
        else_branch: Option<ExprId>,
    ) -> Option<Operand> {
        let (yes, mut no) = self.fork(condition)?;
        let result = (!matches!(expr.ty, Type::Void | Type::Never | Type::None))
            .then(|| self.temp(&expr.ty, expr.span));
        let value = match result {
            Some(dest) => Operand::Storage(Storage::Local(dest)),
            None if expr.ty == Type::None => Operand::None,
            None => Operand::Unit,
        };
        let mut merge = None;
        self.arm(yes, Some(then_branch), expr, result, &mut merge);
        for &(test, branch) in else_if {
            self.flow.enter(no);
            let Some((selected, otherwise)) = self.fork(test) else {
                self.end_detached(expr.span);
                self.flow.enter(merge?);
                return Some(value);
            };
            self.arm(selected, Some(branch), expr, result, &mut merge);
            no = otherwise;
        }
        self.arm(no, else_branch, expr, result, &mut merge);
        self.flow.enter(merge?);
        Some(value)
    }

    fn arm(
        &mut self,
        block: BlockId,
        arm: Option<ExprId>,
        expr: &ExpressionFact,
        result: Option<LocalId>,
        merge: &mut Option<BlockId>,
    ) {
        self.flow.enter(block);
        if let Some(id) = arm {
            if let Some(value) = self.expr(id) {
                let branch = &self.body[id];
                if let Some(dest) = result {
                    self.check_presence(branch.result_type(), &expr.ty, branch.span);
                    self.assign(dest, value, branch.span);
                } else if expr.ty == Type::None && branch.result_type() != &Type::None {
                    self.issue(
                        "lowering.invalid-branch",
                        "a none-valued conditional requires none on every continuing branch",
                        branch.span,
                    );
                }
            }
        } else if !matches!(expr.ty, Type::Void | Type::Never) {
            self.issue(
                "lowering.missing-else",
                "a value-producing conditional needs an else branch",
                expr.span,
            );
        }
        self.join(merge, expr.span);
    }

    fn reference(&mut self, expr: &ExpressionFact) -> Option<Operand> {
        let (code, message) = match expr.binding.as_ref().map(|binding| &binding.symbol) {
            Some(Symbol::SelfReceiver { .. }) => {
                return Some(Operand::SelfRef);
            },
            Some(Symbol::ParentReceiver { .. }) => (
                "lowering.parent-value",
                "Parent is only a function call receiver",
            ),
            Some(
                Symbol::Member {
                    namespace: MemberNamespace::Callable,
                    ..
                }
                | Symbol::StateMember { .. }
                | Symbol::Intrinsic { .. },
            ) => (
                "lowering.function-value",
                "function is not a first-class value",
            ),
            _ => (
                "lowering.unbound-reference",
                "reference must name a resolved value",
            ),
        };
        self.issue(code, message, expr.span);
        None
    }
}
