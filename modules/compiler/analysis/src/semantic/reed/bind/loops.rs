//! Bind iteration to a preheader and an ordinary HIR while. Values exposed
//! to user code are immutable per iteration.
use folio_hir::StmtId;

use super::{Binder, Block, E, ExprId, Flow, Op, SourceSpan, Statement, Type, ast, base, display};

struct Bounds {
    start: ExprId,
    end: ExprId,
    array: Option<ExprId>,
    reverse: bool,
    inclusive: bool,
}

impl Binder<'_> {
    /// A second iteration may see a different value of a mutable binding.
    pub(super) fn forget_mutable_presence(&mut self) {
        for local in self.locals.values().filter(|local| local.mutable) {
            self.flow.present.remove(&local.declaration.symbol);
        }
    }

    fn loop_body(&mut self, body: &ast::Block, exit: Flow, statements: &mut Block) {
        let outer = self.loop_exit.replace(exit);
        let pending = std::mem::take(&mut self.pending);
        let inner = self.block(body);
        self.pending = pending;
        statements.push(self.nodes.push_stmt(Statement::Expression(inner)));
        self.flow = std::mem::replace(&mut self.loop_exit, outer).expect("active loop");
    }

    pub(super) fn loop_transfer(&mut self, at: SourceSpan, leave: bool) -> Statement {
        let Some(exit) = &mut self.loop_exit else {
            self.facts.error(
                at,
                "reed.loop-required",
                "break and continue require an enclosing loop body",
            );
            return Statement::Error(at);
        };
        if leave {
            // Only cleanups registered inside this loop run before the join.
            for write in &self.pending {
                write.apply(&mut self.flow);
            }
            exit.intersect(&self.flow);
            Statement::Break(at)
        } else {
            Statement::Continue(at)
        }
    }

    pub(super) fn while_loop(
        &mut self,
        at: SourceSpan,
        condition: &ast::Expr,
        block: &ast::Block,
    ) -> Statement {
        self.forget_mutable_presence();
        let test = self.condition(condition);
        self.flow = test.yes;
        let mut body = Block::new();
        self.loop_body(block, test.no, &mut body);
        Statement::While {
            span: at,
            condition: test.value,
            body,
        }
    }

    pub(super) fn for_loop(
        &mut self,
        at: SourceSpan,
        binding: &ast::ForBinding,
        iterable: &ast::Expr,
        block: &ast::Block,
        statements: &mut Block,
    ) -> bool {
        let Some(bounds) = self.bounds(iterable, statements) else {
            return true;
        };
        let Bounds {
            start,
            end,
            array,
            reverse,
            inclusive,
        } = bounds;
        let cursor = if reverse { end } else { start };
        let one = self.literal(at, "1".into());
        let step = self.nodes.push_stmt(Statement::Assignment {
            span: at,
            target: cursor,
            value: one,
            compound: Some(if reverse { Op::Subtract } else { Op::Add }.at(at)),
        });

        let outer = self.locals.clone();
        let enclosing_end = std::mem::replace(&mut self.block_end, block.range.end);
        self.forget_mutable_presence();
        let exit = self.flow.clone();
        let mut body = Block::new();
        // A half-open range excludes its upper bound, so start < end proves
        // the reverse step is safe before binding the current value.
        if reverse && !inclusive {
            body.push(step);
        }
        let item = &binding.item;
        if let Some(index) = &binding.index {
            if array.is_none() {
                self.facts.error(
                    self.at(index.range),
                    "reed.range-index",
                    "a range binds one integer. Use a single loop variable",
                );
            }
            if index.text == item.text {
                self.facts.conflict(
                    self.at(item.range),
                    "reed.duplicate-loop-binding",
                    "the index and element need different names",
                    Some(self.at(index.range)),
                );
            }
            self.bind_value(index, cursor, block.range.start, &mut body);
        }
        let value = if let Some(array) = array {
            self.array_slot(self.at(item.range), array, cursor)
        } else {
            cursor
        };
        let filter = if binding.skip_none {
            match self.ty(value) {
                Type::Nullable(_) => self.snapshot(value),
                Type::Error => None,
                _ => {
                    self.facts.error(
                        self.at(iterable.range),
                        "reed.for-let-source",
                        "for let requires an array of objects. Use for to visit every value",
                    );
                    None
                },
            }
        } else {
            None
        };
        if let Some((store, ..)) = filter {
            body.push(store);
        } else {
            self.bind_value(item, value, block.range.start, &mut body);
        }
        // Advance after binding the current values but before user code, so even
        // a continue in a nested guard reaches the next iteration.
        let condition = if inclusive {
            self.inclusive_step(at, &bounds, step, statements, &mut body)
        } else {
            if !reverse {
                body.push(step);
            }
            self.bool_binary(at, Op::Less, start, end)
        };
        if let Some((_, test, present)) = filter {
            // The slot was read before stepping. Leave the original index
            // untouched and only enter the user's scope for a present value.
            let mut visit = Block::new();
            self.bind_value(item, present, block.range.start, &mut visit);
            self.loop_body(block, exit, &mut visit);
            self.conditional_step(at, test, visit, &mut body);
        } else {
            self.loop_body(block, exit, &mut body);
        }
        self.block_end = enclosing_end;
        self.locals = outer;
        statements.push(self.nodes.push_stmt(Statement::While {
            span: at,
            condition,
            body,
        }));
        false
    }

    /// An inclusive loop can end at `Int::MAX` or `Int::MIN`. Keep a separate
    /// continuation flag so the cursor never steps past the final value.
    fn inclusive_step(
        &mut self,
        at: SourceSpan,
        bounds: &Bounds,
        step: StmtId,
        statements: &mut Block,
        body: &mut Block,
    ) -> ExprId {
        let initial = self.bool_binary(at, Op::LessEqual, bounds.start, bounds.end);
        let (store, more) = self.save(initial, "more");
        statements.push(store);
        let remaining = self.bool_binary(at, Op::Less, bounds.start, bounds.end);
        body.push(self.nodes.push_stmt(Statement::Assignment {
            span: at,
            target: more,
            value: remaining,
            compound: None,
        }));
        self.conditional_step(at, more, vec![step], body);
        more
    }

    fn conditional_step(
        &mut self,
        at: SourceSpan,
        condition: ExprId,
        statements: Block,
        body: &mut Block,
    ) {
        let then_branch = self.push(
            at,
            Type::Void,
            E::Block {
                statements,
                tail: None,
            },
            None,
        );
        let guarded = self.push(
            at,
            Type::Void,
            E::If {
                condition,
                then_branch,
                else_if: Vec::new(),
                else_branch: None,
            },
            None,
        );
        body.push(self.nodes.push_stmt(Statement::Expression(guarded)));
    }

    /// Save both bounds in source order, including when evaluating the upper
    /// bound changes a field or local used in the lower bound.
    fn bounds(&mut self, iterable: &ast::Expr, statements: &mut Block) -> Option<Bounds> {
        use ast::ExprKind as X;
        let reversed = match &iterable.kind {
            X::Call { callee, arguments } if arguments.is_empty() => match &callee.kind {
                X::Member {
                    receiver,
                    name,
                    safe: false,
                } if name.text == "Reversed" => Some((receiver.as_ref(), name)),
                _ => None,
            },
            _ => None,
        };
        let source = reversed.map_or(iterable, |(receiver, _)| receiver);
        let mut reverse = reversed.is_some();
        if let X::Range {
            start,
            end,
            inclusive,
        } = &source.kind
        {
            let start = self.expr(start);
            self.coerce(start, &Type::Int);
            let start = self.loop_input(start, "start", statements)?;
            let end = self.expr(end);
            self.coerce(end, &Type::Int);
            let end = self.loop_input(end, "end", statements)?;
            return Some(Bounds {
                start,
                end,
                array: None,
                reverse,
                inclusive: *inclusive,
            });
        }

        let value = if let Some((receiver, name)) = reversed {
            let owner = self.receiver(receiver);
            if matches!(base(&self.ty(owner)), Type::Script(_)) {
                // A script's ordinary Reversed method keeps its declared meaning.
                reverse = false;
                self.call(Some(owner), name, &[], self.at(iterable.range))
            } else {
                owner
            }
        } else {
            self.expr(source)
        };
        let at = self.nodes[value].span;
        match self.ty(value) {
            Type::Array(_) | Type::Never | Type::Error => {},
            Type::Nullable(inner) if matches!(*inner, Type::Array(_)) => {
                self.facts.error(
                    at,
                    "reed.nullable-receiver",
                    "check the array for none before iteration",
                );
            },
            ty => self.facts.error(
                at,
                "reed.not-iterable",
                format!("expected an array or integer range, found {}", display(&ty)),
            ),
        }
        let array = self.loop_input(value, "items", statements)?;
        let zero = self.literal(at, "0".into());
        let start = self.loop_input(zero, "start", statements)?;
        let length = self.array_length(at, array);
        let end = self.loop_input(length, "end", statements)?;
        Some(Bounds {
            start,
            end,
            array: Some(array),
            reverse,
            inclusive: false,
        })
    }

    fn loop_input(
        &mut self,
        value: ExprId,
        purpose: &str,
        statements: &mut Block,
    ) -> Option<ExprId> {
        if self.exits(value) {
            statements.push(self.nodes.push_stmt(Statement::Expression(value)));
            return None;
        }
        let (store, saved) = self.save(value, purpose);
        statements.push(store);
        Some(saved)
    }
}
