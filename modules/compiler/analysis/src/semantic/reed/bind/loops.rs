//! Bind iteration to a preheader and an ordinary HIR while. Only the hidden
//! cursor changes. Values exposed to user code are immutable per iteration.
use super::{
    Binder, Block, DeclarationFact, E, ExprId, Flow, Local, NameRef, Op, Place, SourceSpan,
    Statement, Symbol, Type, ast, base, display, nullable,
};

struct Bounds {
    start: ExprId,
    end: ExprId,
    array: Option<ExprId>,
    reverse: bool,
}

impl Binder<'_> {
    /// A second iteration may see a different value of a mutable binding.
    fn loop_header(&mut self) {
        for local in self.locals.values().filter(|local| local.mutable) {
            self.flow.present.remove(&local.declaration.symbol);
        }
    }

    fn loop_body(&mut self, body: &ast::Block, exit: Flow, statements: &mut Block) {
        let outer = self.loop_exit.replace(exit);
        let inner = self.block(body);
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
        self.loop_header();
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
        index: Option<&ast::Name>,
        item: &ast::Name,
        iterable: &ast::Expr,
        block: &ast::Block,
        statements: &mut Block,
    ) -> bool {
        let Some(Bounds {
            start,
            end,
            array,
            reverse,
        }) = self.bounds(iterable, statements)
        else {
            return true;
        };
        let cursor = if reverse { end } else { start };
        let condition = self.push(
            at,
            Type::Bool,
            E::Binary {
                operator: Op::Less.at(at),
                left: start,
                right: end,
            },
            None,
        );
        let one = self.literal(at, "1".into());
        let step = self.nodes.push_stmt(Statement::Assignment {
            span: at,
            target: cursor,
            value: one,
            compound: Some(if reverse { Op::Subtract } else { Op::Add }.at(at)),
        });

        let outer = self.locals.clone();
        let enclosing_end = std::mem::replace(&mut self.block_end, block.range.end);
        self.loop_header();
        let exit = self.flow.clone();
        let mut body = Block::new();
        // The test proves start < end. Decrement before reading on the reverse
        // path, including at Int::MIN. Never compute a potentially overflowing size.
        if reverse {
            body.push(step);
        }
        if let Some(index) = index {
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
            self.loop_binding(index, cursor, block.range.start, &mut body);
        }
        let value = if let Some(array) = array {
            let ty = match self.ty(array) {
                Type::Array(element) => nullable(*element),
                _ => Type::Error,
            };
            self.push(
                self.at(item.range),
                ty,
                E::Place(Place::Element {
                    array,
                    index: cursor,
                }),
                None,
            )
        } else {
            cursor
        };
        self.loop_binding(item, value, block.range.start, &mut body);
        // Advance after binding the current values but before user code, so even
        // a continue in a nested guard reaches the next iteration.
        if !reverse {
            body.push(step);
        }
        self.loop_body(block, exit, &mut body);
        self.block_end = enclosing_end;
        self.locals = outer;
        statements.push(self.nodes.push_stmt(Statement::While {
            span: at,
            condition,
            body,
        }));
        false
    }

    fn loop_binding(&mut self, name: &ast::Name, value: ExprId, start: usize, body: &mut Block) {
        let declaration = DeclarationFact {
            symbol: Symbol::Local {
                owner: Box::new(self.member.symbol.clone()),
                name: name.text.clone(),
                identity: name.range.start,
            },
            ty: self.ty(value),
            span: self.at(name.range),
        };
        self.define(
            &name.text,
            Local {
                declaration: declaration.clone(),
                mutable: false,
                constant: None,
            },
            start,
            true,
        );
        body.push(self.nodes.push_stmt(Statement::Variable {
            declaration,
            value: Some(value),
        }));
    }

    /// Save both bounds in source order, including when evaluating the upper
    /// bound changes a field or local used in the lower bound.
    fn bounds(&mut self, iterable: &ast::Expr, statements: &mut Block) -> Option<Bounds> {
        use ast::ExprKind as X;
        let rev = match &iterable.kind {
            X::Call { callee, arguments } if arguments.is_empty() => match &callee.kind {
                X::Member {
                    receiver,
                    name,
                    safe: false,
                } if name.text == "rev" => Some((receiver.as_ref(), name)),
                _ => None,
            },
            _ => None,
        };
        let source = rev.map_or(iterable, |(receiver, _)| receiver);
        let mut reverse = rev.is_some();
        if let X::Range { start, end } = &source.kind {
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
            });
        }

        let value = if let Some((receiver, name)) = rev {
            let owner = self.receiver(receiver);
            if matches!(base(&self.ty(owner)), Type::Script(_)) {
                // A script's ordinary rev method keeps its declared meaning.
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
        let length = self.push(
            at,
            Type::Int,
            E::ArrayLength {
                array,
                name: NameRef {
                    text: "Length".into(),
                    span: at,
                },
            },
            None,
        );
        let end = self.loop_input(length, "end", statements)?;
        Some(Bounds {
            start,
            end,
            array: Some(array),
            reverse,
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
