use super::{K, Parser, declarations::fragment_keyword};
use crate::{
    ArrayPattern, ArraySlot, Block, ConditionClause, Expr, ExprKind, Pattern, Stmt, StmtKind,
    is_keyword,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Context {
    Block,
    Unbraced,
}

impl Parser<'_> {
    pub(super) fn block(&mut self, remaining: usize) -> Block {
        let start = self.start();
        self.begin(K::Block);
        let mut statements = Vec::new();
        let mut tail = None;
        if self.expect(K::LBrace, "expected '{' to begin block") {
            while self.current().is_some() && !self.at(K::RBrace) {
                // A missing closing brace should not conceal the next member.
                if fragment_keyword(self.text())
                    || matches!(
                        self.text(),
                        "fn" | "event"
                            | "state"
                            | "property"
                            | "import"
                            | "pub"
                            | "export"
                            | "override"
                            | "inline"
                            | "native"
                            | "global"
                            | "@"
                            | "else"
                    )
                {
                    break;
                }
                let before = self.cursor;
                let stmt = self.statement(remaining, &mut tail, Context::Block);
                if let Some(stmt) = stmt {
                    statements.push(stmt);
                }
                if self.cursor == before {
                    self.unexpected("unexpected token in block");
                }
            }
            self.expect(K::RBrace, "expected '}' after block");
        }
        self.finish();
        Block {
            statements,
            tail,
            range: self.range(start),
        }
    }

    /// A direct match arm or guard exit leaves its separator to the enclosing
    /// construct. Both have the same scope as a single-statement block.
    pub(super) fn unbraced_body(&mut self, remaining: usize) -> Block {
        let start = self.start();
        let mut tail = None;
        let statement = self.statement(remaining, &mut tail, Context::Unbraced);
        Block {
            statements: statement.into_iter().collect(),
            tail,
            range: self.range(start),
        }
    }

    fn statement(
        &mut self,
        remaining: usize,
        tail: &mut Option<Box<Expr>>,
        context: Context,
    ) -> Option<Stmt> {
        let start = self.start();
        let kind = match self.text() {
            "return" => {
                self.begin(K::ReturnStmt);
                self.bump();
                let value = if self.at(K::Semicolon)
                    || self.at(K::RBrace)
                    || (context == Context::Unbraced && self.at(K::Comma))
                {
                    None
                } else {
                    Some(self.expression(remaining))
                };
                if context == Context::Block {
                    self.expect(K::Semicolon, "expected ';' after return");
                }
                StmtKind::Return(value)
            },
            "let" | "const" | "var" if context == Context::Block => self.local(remaining),
            "guard" if context == Context::Block => self.guard_statement(remaining),
            "break" | "continue" => {
                let (node, transfer) = if self.text() == "break" {
                    (K::BreakStmt, StmtKind::Break)
                } else {
                    (K::ContinueStmt, StmtKind::Continue)
                };
                self.begin(node);
                self.bump();
                if context == Context::Block {
                    self.expect(K::Semicolon, "expected ';' after loop transfer");
                }
                transfer
            },
            "while" | "for" | "defer" if context == Context::Block => {
                if remaining == 0 {
                    self.nesting_error();
                    return None;
                }
                let siblings = std::mem::take(&mut self.height);
                let statement = if self.text() == "defer" {
                    self.begin(K::DeferStmt);
                    self.bump();
                    StmtKind::Defer(self.block(remaining - 1))
                } else if self.text() == "for" {
                    self.for_statement(remaining - 1)
                } else {
                    self.begin(K::WhileStmt);
                    self.bump();
                    let condition = self.expression(remaining - 1);
                    let body = self.block(remaining - 1);
                    StmtKind::While { condition, body }
                };
                self.height = siblings.max(self.height + 1);
                statement
            },
            _ => self.value_statement(remaining, tail, context)?,
        };
        self.finish();
        Some(Stmt {
            kind,
            range: self.range(start),
        })
    }

    fn for_statement(&mut self, remaining: usize) -> StmtKind {
        self.begin(K::ForStmt);
        self.bump();
        let skip_none = self.eat_word("let");
        let (index, item) = if self.eat(K::LParen) {
            let index = self.name("expected loop index name");
            self.expect(K::Comma, "expected ',' between loop bindings");
            let item = self.name("expected loop item name");
            self.expect(K::RParen, "expected ')' after loop bindings");
            (Some(index), item)
        } else {
            (None, self.name("expected loop binding"))
        };
        if !self.eat_word("in") {
            self.missing("expected 'in' after loop binding");
        }
        let iterable = self.expression(remaining);
        let body = self.block(remaining);
        StmtKind::For {
            binding: crate::ForBinding {
                index,
                item,
                skip_none,
            },
            iterable,
            body,
        }
    }

    fn local(&mut self, remaining: usize) -> StmtKind {
        self.begin(K::LocalStmt);
        let keyword = self.text();
        self.bump();
        let first = if self.at(K::LBracket) {
            self.conditional_binding(remaining)
        } else {
            let name = self.name("expected local name");
            let binding = self.binding(keyword, remaining);
            if !self.at(K::Comma) && self.text() != "else" {
                self.expect(K::Semicolon, "expected ';' after local declaration");
                return StmtKind::Local { name, binding };
            }
            ConditionClause {
                pattern: Some(Pattern::Name {
                    name,
                    ty: binding.ty,
                }),
                value: binding.initializer.unwrap_or_else(|| Expr {
                    range: self.missing("expected an initializer for the binding"),
                    kind: ExprKind::Error,
                }),
            }
        };
        if keyword != "let" {
            self.missing("use 'let' for conditional bindings");
        }
        let bindings = self.conditional_bindings(first, remaining);
        if !self.eat_word("else") {
            self.missing("conditional bindings require an 'else' exit");
        }
        let otherwise = self.failure_block(remaining);
        self.expect(K::Semicolon, "expected ';' after local declaration");
        StmtKind::LetElse {
            bindings,
            otherwise,
        }
    }

    fn guard_statement(&mut self, remaining: usize) -> StmtKind {
        self.begin(K::GuardStmt);
        self.bump();
        let mut clauses = Vec::new();
        loop {
            let clause = if self.text() == "let" {
                self.begin(K::LetCondition);
                self.bump();
                let binding = self.conditional_binding(remaining);
                self.finish();
                binding
            } else {
                let value = self.expression(remaining);
                if self.at(K::Equals) {
                    self.unexpected("start each guard binding with 'let'");
                    self.expression(remaining);
                }
                ConditionClause {
                    pattern: None,
                    value,
                }
            };
            clauses.push(clause);
            if !self.eat(K::Comma) {
                break;
            }
        }
        if !self.eat_word("else") {
            self.missing("expected 'else' after guard conditions");
        }
        let braced = self.at(K::LBrace);
        let otherwise = self.failure_block(remaining);
        if !braced {
            self.expect(K::Semicolon, "expected ';' after guard exit");
        }
        StmtKind::Guard { clauses, otherwise }
    }

    pub(super) fn conditional_binding(&mut self, remaining: usize) -> ConditionClause {
        let pattern = if self.at(K::LBracket) {
            Pattern::Array(self.array_pattern(remaining))
        } else {
            let name = self.name("expected a binding name or array pattern");
            let ty = self.eat(K::Colon).then(|| self.type_ref(true));
            Pattern::Name { name, ty }
        };
        self.expect(K::Equals, "expected '=' after pattern");
        ConditionClause {
            pattern: Some(pattern),
            value: self.expression(remaining),
        }
    }

    pub(super) fn conditional_bindings(
        &mut self,
        first: ConditionClause,
        remaining: usize,
    ) -> Vec<ConditionClause> {
        let mut bindings = vec![first];
        while self.eat(K::Comma) {
            bindings.push(self.conditional_binding(remaining));
        }
        bindings
    }

    fn failure_block(&mut self, remaining: usize) -> Block {
        let transfer = matches!(self.text(), "return" | "break" | "continue");
        if remaining == 0 || (!transfer && !self.at(K::LBrace)) {
            let start = self.start();
            if remaining == 0 {
                self.nesting_error();
            } else {
                self.missing("expected a block, return, break or continue after 'else'");
            }
            return Block {
                statements: Vec::new(),
                tail: None,
                range: self.range(start),
            };
        }
        let siblings = std::mem::take(&mut self.height);
        let block = if transfer {
            self.unbraced_body(remaining - 1)
        } else {
            self.block(remaining - 1)
        };
        self.height = siblings.max(self.height + 1);
        block
    }

    pub(super) fn array_pattern(&mut self, remaining: usize) -> ArrayPattern {
        let start = self.start();
        self.begin(K::ArrayPattern);
        self.bump();
        let mut slots = Vec::new();
        let mut rest = None;
        while self.current().is_some() && !self.at(K::RBracket) {
            if self.at(K::DotDot) {
                if rest.is_some() {
                    self.unexpected("an array pattern permits only one '..'");
                } else {
                    rest = Some(slots.len());
                    self.bump();
                }
            } else if self.text() == "_" {
                slots.push(ArraySlot::Ignore(self.word().range));
            } else if self.at(K::Ident)
                && !is_keyword(self.text())
                && self
                    .significant()
                    .nth(1)
                    .is_none_or(|t| matches!(t.kind, K::Comma | K::RBracket))
            {
                slots.push(ArraySlot::Binding(self.word()));
            } else {
                slots.push(ArraySlot::Value(self.expression(remaining)));
            }
            if !self.eat(K::Comma) {
                break;
            }
        }
        self.expect(K::RBracket, "expected ']' after array pattern");
        self.finish();
        ArrayPattern {
            slots,
            rest,
            range: self.range(start),
        }
    }

    fn value_statement(
        &mut self,
        remaining: usize,
        tail: &mut Option<Box<Expr>>,
        context: Context,
    ) -> Option<StmtKind> {
        let checkpoint = self.mark();
        let expr = self.expression(remaining);
        if matches!(
            self.text(),
            "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "|=" | "&=" | "??="
        ) {
            self.wrap(checkpoint, K::AssignStmt);
            let token = self.current().expect("assignment operator");
            self.bump();
            let value = self.expression(remaining);
            if context == Context::Block {
                self.expect(K::Semicolon, "expected ';' after assignment");
            }
            Some(StmtKind::Assign {
                target: expr,
                op: token.text(self.source).into(),
                op_range: token.range,
                value,
            })
        } else if self.at(K::RBrace) || context == Context::Unbraced {
            self.wrap(checkpoint, K::TailExpr);
            *tail = Some(Box::new(expr));
            self.finish();
            None
        } else {
            self.wrap(checkpoint, K::ExprStmt);
            if !self.eat(K::Semicolon)
                && !matches!(
                    expr.kind,
                    ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Block(_)
                )
            {
                self.missing("expected ';' after expression");
            }
            Some(StmtKind::Expr(expr))
        }
    }
}
