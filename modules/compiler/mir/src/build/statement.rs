//! Single-evaluation lvalues and transfers between statement regions.
use folio_hir::{
    BinaryOperatorToken, ExprId, ExpressionFact, ExpressionKind, Place as BoundPlace, Statement,
    StmtId, Symbol, Type,
};
use folio_source::SourceSpan;

use super::{Builder, Effect, LoopTargets};
use crate::{BlockId, Local, Op, Operand, Place, Rvalue, Storage, Terminator};

impl Builder<'_> {
    pub(super) fn statements(&mut self, statements: &[StmtId]) {
        let mut detached = false;
        for &id in statements {
            if self.stop() {
                return;
            }
            if !self.flow.is_open() {
                // Keep checking unreachable operations without inventing an
                // edge from a return or another terminating expression.
                self.begin();
                detached = true;
            }
            self.statement(&self.body[id]);
        }
        if detached {
            self.end_detached(self.member.span);
        }
    }

    pub(super) fn end_detached(&mut self, at: SourceSpan) {
        if self.flow.is_open() {
            self.flow.terminate(Terminator::Unreachable, at);
        }
    }

    pub(super) fn fork(&mut self, condition: ExprId) -> Option<(BlockId, BlockId)> {
        let value = self.expr(condition)?;
        let yes = self.flow.reserve();
        let no = self.flow.reserve();
        self.flow.terminate(
            Terminator::Branch {
                condition: value,
                when_true: yes,
                when_false: no,
            },
            self.body[condition].span,
        );
        Some((yes, no))
    }

    pub(super) fn join(&mut self, merge: &mut Option<BlockId>, span: SourceSpan) {
        if self.flow.is_open() {
            let join = *merge.get_or_insert_with(|| self.flow.reserve());
            self.flow.terminate(Terminator::Goto(join), span);
        }
    }

    fn statement(&mut self, statement: &Statement) {
        match statement {
            Statement::Return { span, value } => {
                let result = if let Some(id) = value {
                    self.check_presence(self.body[*id].result_type(), &self.member.ty, *span);
                    let Some(value) = self.expr(*id) else { return };
                    value
                } else {
                    if self.member.ty != Type::Void {
                        self.issue(
                            "target.missing-return",
                            "a non-void function must return a value",
                            *span,
                        );
                    }
                    Operand::Unit
                };
                self.flow.terminate(Terminator::Return(result), *span);
            },
            Statement::Variable { declaration, value } => {
                let Symbol::Local { name, .. } = &declaration.symbol else {
                    self.issue(
                        "lowering.invalid-local",
                        "expected a local variable declaration",
                        declaration.span,
                    );
                    return;
                };
                let slot = self.local(Local {
                    name: Some(name.clone()),
                    ty: declaration.ty.clone(),
                    span: declaration.span,
                    needs_default: value.is_none(),
                });
                if self
                    .slots
                    .insert(declaration.symbol.clone(), Storage::Local(slot))
                    .is_some()
                {
                    self.issue(
                        "lowering.duplicate-local",
                        "local storage was already assigned",
                        declaration.span,
                    );
                    return;
                }
                self.flow.emit(Op::Declare(slot), declaration.span);
                if let Some(id) = value {
                    self.check_presence(
                        self.body[*id].result_type(),
                        &declaration.ty,
                        declaration.span,
                    );
                    if let Some(value) = self.expr(*id) {
                        self.assign(slot, value, declaration.span);
                    }
                }
            },
            Statement::Assignment {
                span,
                target,
                value,
                compound,
            } => self.assignment(*span, &self.body[*target], *value, *compound),
            Statement::Expression(value) => {
                self.expr(*value);
            },
            Statement::While {
                span,
                condition,
                body,
            } => self.while_loop(*span, *condition, body),
            Statement::Break(span) | Statement::Continue(span) => {
                let Some(targets) = &self.loop_targets else {
                    self.issue(
                        "lowering.invalid-loop-transfer",
                        "loop transfer outside a loop body",
                        *span,
                    );
                    return;
                };
                let target = if matches!(statement, Statement::Break(_)) {
                    targets.end
                } else {
                    targets.header
                };
                self.flow.terminate(Terminator::Goto(target), *span);
            },
            Statement::Error(span) => self.issue(
                "lowering.invalid-statement",
                "cannot lower an erroneous statement",
                *span,
            ),
        }
    }

    fn while_loop(&mut self, span: SourceSpan, condition: ExprId, body: &[StmtId]) {
        let header = self.flow.loop_header(span);
        let Some((selected, end)) = self.fork(condition) else {
            return;
        };
        self.flow.enter(selected);
        let outer = self.loop_targets.replace(LoopTargets { header, end });
        self.statements(body);
        self.loop_targets = outer;
        if self.flow.is_open() {
            self.flow.terminate(Terminator::Goto(header), span);
        }
        self.flow.enter(end);
    }

    fn assignment(
        &mut self,
        span: SourceSpan,
        target: &ExpressionFact,
        value: ExprId,
        compound: Option<BinaryOperatorToken>,
    ) {
        let effects = self.effects(value).max(Effect::Call);
        let Some(place) = self.place(target, effects) else {
            if self.flow.is_open() {
                self.issue(
                    "lowering.invalid-target",
                    "assignment target is not representable",
                    span,
                );
            }
            return;
        };
        let prior = compound.map(|operator| {
            let read = self.load(&place, &target.ty, span);
            (operator, self.capture(read, &target.ty, span, effects))
        });
        self.check_presence(self.body[value].result_type(), &target.ty, span);
        let Some(mut result) = self.expr(value) else {
            return;
        };
        if let Some((operator, left)) = prior {
            result = self.compute(
                &target.ty,
                Rvalue::Binary {
                    operator,
                    operand_type: target.ty.clone(),
                    left,
                    right: result,
                    compound: true,
                },
                operator.span,
            );
        }
        self.flow.emit(
            Op::Store {
                place,
                value: result,
            },
            span,
        );
    }

    /// Evaluate the address before the right operand. The read and write of
    /// a compound assignment share these exact receiver and index values.
    fn place(&mut self, expr: &ExpressionFact, later: Effect) -> Option<Place> {
        let ExpressionKind::Place(place) = &expr.kind else {
            return None;
        };
        if let BoundPlace::Element { array, index } = place {
            self.check_receiver(*array);
            let array = self.operand(*array, later.max(self.effects(*index)).max(Effect::Call))?;
            let index = self.operand(*index, later)?;
            return Some(Place::Element { array, index });
        }
        let binding = expr.binding.as_ref()?;
        match place {
            BoundPlace::Frame => self.slots.get(&binding.symbol).cloned().map(Place::Storage),
            BoundPlace::Field | BoundPlace::AutoProperty { read_only: false } => Some(
                Place::Storage(Storage::Field(Box::new(binding.symbol.clone()))),
            ),
            BoundPlace::Property { receiver } => {
                let receiver = if let Some(id) = receiver {
                    self.check_receiver(*id);
                    self.operand(*id, later)?
                } else {
                    Operand::SelfRef
                };
                let Symbol::Member { name, .. } = &binding.symbol else {
                    return None;
                };
                Some(Place::Property {
                    name: name.clone(),
                    receiver,
                })
            },
            BoundPlace::Element { .. } | BoundPlace::AutoProperty { read_only: true } => None,
        }
    }

    pub(super) fn read(&mut self, expr: &ExpressionFact) -> Option<Operand> {
        if matches!(
            expr.kind,
            ExpressionKind::Place(BoundPlace::AutoProperty { read_only: true })
        ) && let Some(binding) = &expr.binding
        {
            return Some(Operand::ReadOnly(Box::new(binding.symbol.clone())));
        }
        let Some(place) = self.place(expr, Effect::Pure) else {
            if self.flow.is_open() {
                self.issue(
                    "lowering.invalid-place",
                    "storage reference is incomplete",
                    expr.span,
                );
            }
            return None;
        };
        Some(self.load(&place, &expr.ty, expr.span))
    }

    fn load(&mut self, place: &Place, ty: &Type, span: SourceSpan) -> Operand {
        if let Place::Storage(slot) = place {
            return Operand::Storage(slot.clone());
        }
        self.compute(ty, Rvalue::Load(place.clone()), span)
    }
}
