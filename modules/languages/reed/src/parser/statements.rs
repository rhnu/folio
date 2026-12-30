use super::{K, Parser, declarations::fragment_keyword};
use crate::{Block, Expr, ExprKind, Stmt, StmtKind};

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
                let stmt = self.statement(remaining, &mut tail);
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

    fn statement(&mut self, remaining: usize, tail: &mut Option<Box<Expr>>) -> Option<Stmt> {
        let start = self.start();
        let kind = match self.text() {
            "return" => {
                self.begin(K::ReturnStmt);
                self.bump();
                let value = if self.at(K::Semicolon) || self.at(K::RBrace) {
                    None
                } else {
                    Some(self.expression(remaining))
                };
                self.expect(K::Semicolon, "expected ';' after return");
                StmtKind::Return(value)
            },
            "let" | "const" | "var" => self.local(remaining),
            "while" => {
                if remaining == 0 {
                    self.nesting_error();
                    return None;
                }
                self.begin(K::WhileStmt);
                self.bump();
                let siblings = std::mem::take(&mut self.height);
                let condition = self.expression(remaining - 1);
                let body = self.block(remaining - 1);
                self.height = siblings.max(self.height + 1);
                StmtKind::While { condition, body }
            },
            _ => self.value_statement(remaining, tail)?,
        };
        self.finish();
        Some(Stmt {
            kind,
            range: self.range(start),
        })
    }

    fn local(&mut self, remaining: usize) -> StmtKind {
        self.begin(K::LocalStmt);
        let keyword = self.text();
        self.bump();
        let name = self.name("expected local name");
        let binding = self.binding(keyword, remaining);
        let otherwise = if keyword == "let" && self.eat_word("else") {
            if remaining == 0 {
                self.nesting_error();
                None
            } else {
                let siblings = std::mem::take(&mut self.height);
                let block = self.block(remaining - 1);
                self.height = siblings.max(self.height + 1);
                Some(block)
            }
        } else {
            None
        };
        self.expect(K::Semicolon, "expected ';' after local declaration");
        StmtKind::Local {
            name,
            binding,
            otherwise,
        }
    }

    fn value_statement(
        &mut self,
        remaining: usize,
        tail: &mut Option<Box<Expr>>,
    ) -> Option<StmtKind> {
        let checkpoint = self.mark();
        let expr = self.expression(remaining);
        if matches!(self.text(), "=" | "+=" | "-=" | "*=" | "/=" | "%=") {
            self.wrap(checkpoint, K::AssignStmt);
            let token = self.current().expect("assignment operator");
            self.bump();
            let value = self.expression(remaining);
            self.expect(K::Semicolon, "expected ';' after assignment");
            Some(StmtKind::Assign {
                target: expr,
                op: token.text(self.source).into(),
                op_range: token.range,
                value,
            })
        } else if self.at(K::RBrace) {
            self.wrap(checkpoint, K::TailExpr);
            *tail = Some(Box::new(expr));
            self.finish();
            None
        } else {
            self.wrap(checkpoint, K::ExprStmt);
            if !self.eat(K::Semicolon)
                && !matches!(expr.kind, ExprKind::If { .. } | ExprKind::Block(_))
            {
                self.missing("expected ';' after expression");
            }
            Some(StmtKind::Expr(expr))
        }
    }
}
