//! Single-evaluation lvalues and transfers between statement regions.
use folio_hir::{
    BinaryOperatorToken, ExprId, ExpressionFact, ExpressionKind, Place as BoundPlace, Statement,
    StmtId, Symbol, Type,
};
use folio_source::SourceSpan;

use super::{Builder, Effect, LoopTargets};
use crate::{BlockId, Local, Op, Operand, Place, Rvalue, Storage, Terminator};

impl<'a> Builder<'a> {
    pub(super) fn scope(&mut self, statements: &[StmtId], tail: Option<ExprId>) -> Option<Operand> {
        let depth = self.deferred.len();
        let mut detached = false;
        for &id in statements {
            if self.stop() {
                return None;
            }
            // Check unreachable operations on disconnected paths, including
            // any cleanup that would run on the way out of such a path.
            if !self.flow.is_open() {
                self.begin();
                detached = true;
            }
            self.statement(&self.body[id]);
        }
        let value = if let Some(id) = tail {
            if !self.flow.is_open() {
                self.begin();
                detached = true;
            }
            self.exit_value(id, depth)
        } else {
            Some(Operand::Unit)
        };
        if self.flow.is_open() {
            self.run_deferred(depth);
        }
        self.deferred.truncate(depth);
        if detached {
            self.end_detached(self.member.span);
        }
        value.filter(|_| self.flow.is_open())
    }

    /// A cleanup may overwrite the slot named by a tail or return expression.
    fn exit_value(&mut self, id: ExprId, depth: usize) -> Option<Operand> {
        if self.deferred.len() == depth {
            self.expr(id)
        } else {
            self.operand(id, Effect::Write)
        }
    }

    fn run_deferred(&mut self, depth: usize) {
        if self.deferred.len() == depth {
            return;
        }
        // Additional exits from sibling paths still need the same registrations.
        // A cleanup has its own scope and cannot transfer into a surrounding loop.
        let active = std::mem::take(&mut self.deferred);
        let targets = self.loop_targets.take();
        let outer_bindings = self.cleanup_bindings.replace(Vec::new());
        for &body in active[depth..].iter().rev() {
            if self.expr(body).is_none() {
                break;
            }
        }
        // A copied cleanup may declare locals. Each outgoing path gets its own
        // storage, while references to the enclosing frame stay bound.
        let bindings = std::mem::replace(&mut self.cleanup_bindings, outer_bindings)
            .expect("the current cleanup owns its bindings");
        for symbol in bindings {
            self.slots.remove(symbol);
        }
        self.loop_targets = targets;
        self.deferred = active;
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

    fn transfer(&mut self, depth: usize, target: Terminator, span: SourceSpan) {
        self.run_deferred(depth);
        if self.flow.is_open() {
            self.flow.terminate(target, span);
        }
    }

    fn statement(&mut self, statement: &'a Statement) {
        match statement {
            Statement::Defer(body) => self.deferred.push(*body),
            Statement::Return { span, value } => {
                let result = if let Some(id) = value {
                    self.check_presence(self.body[*id].result_type(), &self.member.ty, *span);
                    let Some(value) = self.exit_value(*id, 0) else {
                        return;
                    };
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
                self.transfer(0, Terminator::Return(result), *span);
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
                if let Some(bindings) = &mut self.cleanup_bindings {
                    bindings.push(&declaration.symbol);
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
                self.transfer(targets.cleanup_depth, Terminator::Goto(target), *span);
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
        let outer = self.loop_targets.replace(LoopTargets {
            header,
            end,
            cleanup_depth: self.deferred.len(),
        });
        self.scope(body, None);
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
            let effects = later.max(self.effects(*index)).max(Effect::Call);
            let array = self.operand(*array, effects)?;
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
