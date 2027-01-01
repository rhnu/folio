use super::{K, Parser};
use crate::{
    Argument, ConditionClause, Expr, ExprKind, LexToken, MatchArm, MatchPattern, is_keyword,
};

const FLAG_UNION_POWER: u8 = 11;

/// High binding powers attach first. Null coalescing associates to the right.
fn extension(word: &str, range_power: u8) -> Option<(K, u8)> {
    Some(match word {
        "." | "?." => (K::MemberExpr, 23),
        "(" => (K::CallExpr, 23),
        "[" | "?[" => (K::IndexExpr, 23),
        "as" => (K::CastExpr, 21),
        "*" | "/" | "%" => (K::BinaryExpr, 17),
        "+" | "-" => (K::BinaryExpr, 15),
        "&" => (K::BinaryExpr, 13),
        "|" => (K::BinaryExpr, FLAG_UNION_POWER),
        "<" | "<=" | ">" | ">=" => (K::BinaryExpr, 9),
        ".." | "..=" => (K::RangeExpr, range_power),
        "==" | "!=" | "in" | "!in" => (K::BinaryExpr, 7),
        "&&" => (K::BinaryExpr, 5),
        "||" => (K::BinaryExpr, 3),
        "??" => (K::BinaryExpr, 1),
        _ => return None,
    })
}

impl Parser<'_> {
    pub(super) fn expression(&mut self, remaining: usize) -> Expr {
        self.subexpression(0, remaining)
    }

    fn subexpression(&mut self, min_power: u8, remaining: usize) -> Expr {
        self.operand(min_power, remaining, false)
    }

    /// Both recursive operands and iterative postfix/left-associative chains add
    /// to tree depth. Sibling arguments and independent statements do not.
    fn operand(&mut self, min_power: u8, remaining: usize, collection: bool) -> Expr {
        // Bind the range to the right of `in` before a following && or ||.
        // A standalone loop range still permits `0..items?.Length ?? 0`.
        let range_power = if collection { min_power } else { 0 };
        let siblings = std::mem::take(&mut self.height);
        let start = self.start();
        let checkpoint = self.mark();
        let mut left = self.prefix(remaining);
        while let Some((node, power)) = extension(self.text(), range_power) {
            if power < min_power {
                break;
            }
            if self.height >= remaining {
                self.nesting_error();
                break;
            }
            self.wrap(checkpoint, node);
            let token = self
                .current()
                .expect("an expression extension starts with a token");
            self.bump();
            let kind = self.extend(Box::new(left), node, token, power, remaining - 1);
            self.finish();
            left = Expr {
                kind,
                range: self.range(start),
            };
            self.height += 1;
        }
        self.height = self.height.max(siblings);
        left
    }

    fn extend(
        &mut self,
        left: Box<Expr>,
        node: K,
        token: LexToken,
        power: u8,
        remaining: usize,
    ) -> ExprKind {
        let op = token.text(self.source);
        match node {
            K::MemberExpr => ExprKind::Member {
                receiver: left,
                name: self.name("expected member name"),
                safe: op == "?.",
            },
            K::CallExpr => ExprKind::Call {
                callee: left,
                arguments: self.arguments(remaining),
            },
            K::IndexExpr => {
                let index = self.expression(remaining);
                self.expect(K::RBracket, "expected ']' after index");
                ExprKind::Index {
                    receiver: left,
                    index: Box::new(index),
                    safe: op == "?[",
                }
            },
            K::CastExpr => ExprKind::Cast {
                value: left,
                ty: self.type_ref(true),
            },
            K::RangeExpr => ExprKind::Range {
                start: left,
                end: Box::new(self.subexpression(power + 1, remaining)),
                inclusive: op == "..=",
            },
            _ => ExprKind::Binary {
                left,
                op: op.into(),
                op_range: token.range,
                right: Box::new(self.operand(
                    power + u8::from(op != "??"),
                    remaining,
                    matches!(op, "in" | "!in"),
                )),
            },
        }
    }

    fn arguments(&mut self, remaining: usize) -> Vec<Argument> {
        let mut arguments = Vec::new();
        while self.current().is_some() && !self.at(K::RParen) {
            let start = self.start();
            self.begin(K::Argument);
            let (label, value) = if self.eat(K::Dot) {
                self.begin(K::NameExpr);
                let name = self.name("expected a name after '.' in an argument");
                self.finish();
                let value = Expr {
                    range: name.range,
                    kind: ExprKind::Name(name.clone()),
                };
                (Some(name), value)
            } else {
                let named = self.at(K::Ident)
                    && self
                        .significant()
                        .nth(1)
                        .is_some_and(|token| token.kind == K::Equals);
                let label = named.then(|| {
                    let label = self.name("expected argument label");
                    self.expect(K::Equals, "expected '=' after argument label");
                    label
                });
                (label, self.expression(remaining))
            };
            self.finish();
            arguments.push(Argument {
                label,
                value,
                range: self.range(start),
            });
            if !self.eat(K::Comma) {
                break;
            }
        }
        self.expect(K::RParen, "expected ')' after arguments");
        arguments
    }

    fn prefix(&mut self, remaining: usize) -> Expr {
        let start = self.start();
        let word = self.text();
        let node = match word {
            "if" => K::IfExpr,
            "match" => K::MatchExpr,
            "new" => K::NewArrayExpr,
            "[" => K::ArrayExpr,
            _ if self.at(K::InterpolationStart) => K::InterpolatedExpr,
            "!" | "+" | "-" => K::UnaryExpr,
            "(" => K::ParenExpr,
            "{" => K::BlockExpr,
            "true" | "false" | "none" => K::LiteralExpr,
            "self" | "parent" | "nameof" | "stateof" => K::NameExpr,
            _ if self.at(K::Ident) && !is_keyword(word) => K::NameExpr,
            _ if matches!(
                self.current().map(|t| t.kind),
                Some(K::Number | K::String | K::UnclosedString)
            ) =>
            {
                K::LiteralExpr
            },
            _ => {
                let range = self.missing("expected an expression");
                return Expr {
                    kind: ExprKind::Error,
                    range,
                };
            },
        };
        if remaining == 0 && !matches!(node, K::LiteralExpr | K::NameExpr) {
            self.nesting_error();
            return Expr {
                kind: ExprKind::Error,
                range: self.range(start),
            };
        }
        self.begin(node);
        let kind = match node {
            K::NameExpr => ExprKind::Name(self.word()),
            K::LiteralExpr => {
                self.bump();
                ExprKind::Literal(word.into())
            },
            _ => {
                let nested = self.nested_prefix(node, remaining - 1);
                self.height += 1;
                nested
            },
        };
        self.finish();
        Expr {
            kind,
            range: self.range(start),
        }
    }

    fn nested_prefix(&mut self, node: K, remaining: usize) -> ExprKind {
        if node == K::BlockExpr {
            return ExprKind::Block(self.block(remaining));
        }
        let word = self.text();
        self.bump();
        match node {
            K::ArrayExpr => {
                let mut elements = Vec::new();
                while self.current().is_some() && !self.at(K::RBracket) {
                    elements.push(self.expression(remaining));
                    if !self.eat(K::Comma) {
                        break;
                    }
                }
                self.expect(K::RBracket, "expected ']' after array elements");
                ExprKind::Array(elements)
            },
            K::InterpolatedExpr => self.interpolated(remaining),
            K::NewArrayExpr => {
                let element = self.type_ref(false);
                self.expect(K::LBracket, "expected '[' before array length");
                let length = self.expression(remaining);
                self.expect(K::RBracket, "expected ']' after array length");
                ExprKind::NewArray {
                    element,
                    length: Box::new(length),
                }
            },
            K::UnaryExpr => ExprKind::Unary {
                op: word.into(),
                operand: Box::new(self.subexpression(19, remaining)),
            },
            K::IfExpr => self.conditional(remaining),
            K::MatchExpr => self.match_expression(remaining),
            _ => {
                let inner = self.expression(remaining);
                self.expect(K::RParen, "expected closing ')'");
                inner.kind
            },
        }
    }

    fn match_expression(&mut self, remaining: usize) -> ExprKind {
        let subject = Box::new(self.expression(remaining));
        let mut arms = Vec::new();
        if self.expect(K::LBrace, "expected '{' before match arms") {
            if self.at(K::RBrace) {
                self.missing("expected a match arm");
            }
            while self.current().is_some() && !self.at(K::RBrace) {
                let start = self.start();
                self.begin(K::MatchArm);
                let patterns = self.match_patterns(remaining);
                let guard = if self.text() == "if" {
                    self.begin(K::MatchGuard);
                    self.bump();
                    let condition = self.expression(remaining);
                    self.finish();
                    Some(condition)
                } else {
                    None
                };
                self.expect(K::Arrow, "expected '=>' after match pattern");
                let braced = self.at(K::LBrace);
                let body = if braced {
                    self.block(remaining)
                } else {
                    self.unbraced_body(remaining)
                };
                self.finish();
                arms.push(MatchArm {
                    patterns,
                    guard,
                    body,
                    range: self.range(start),
                });
                if !self.eat(K::Comma) && !braced && !self.at(K::RBrace) {
                    self.missing("expected ',' between match arms");
                    break;
                }
            }
            self.expect(K::RBrace, "expected '}' after match arms");
        }
        ExprKind::Match { subject, arms }
    }

    fn match_patterns(&mut self, remaining: usize) -> Vec<MatchPattern> {
        self.begin(K::MatchPattern);
        let mut patterns = Vec::new();
        loop {
            if self.text() == "_" {
                if !patterns.is_empty()
                    || self.significant().nth(1).is_some_and(|t| t.kind == K::Pipe)
                {
                    self.unexpected("the wildcard must be the only pattern in its arm");
                } else {
                    self.bump();
                }
            } else if self.at(K::LBracket) {
                patterns.push(MatchPattern::Array(self.array_pattern(remaining)));
            } else {
                // Parentheses re-enter normal expression parsing, so (A | B)
                // denotes a single combined mask rather than two alternatives.
                patterns.push(MatchPattern::Value(
                    self.subexpression(FLAG_UNION_POWER + 1, remaining),
                ));
            }
            if !self.eat(K::Pipe) {
                break;
            }
        }
        self.finish();
        patterns
    }

    fn interpolated(&mut self, remaining: usize) -> ExprKind {
        let mut parts = Vec::new();
        while let Some(token) = self.current() {
            match token.kind {
                K::StringChunk => {
                    let text = token
                        .text(self.source)
                        .replace("{{", "{")
                        .replace("}}", "}");
                    parts.push(Expr {
                        kind: ExprKind::Literal(format!("\"{text}\"")),
                        range: token.range,
                    });
                    self.bump();
                },
                K::InterpolationOpen => {
                    self.bump();
                    parts.push(self.expression(remaining));
                    if !self.expect(
                        K::InterpolationClose,
                        "expected '}' after interpolation expression",
                    ) {
                        break;
                    }
                },
                K::Unknown if self.text() == "}" => {
                    self.unexpected("use '}}' for a literal '}' in an interpolated string");
                },
                _ => break,
            }
        }
        self.expect(
            K::InterpolationEnd,
            "expected closing quote after interpolated string",
        );
        ExprKind::Interpolated(parts)
    }

    fn conditional(&mut self, remaining: usize) -> ExprKind {
        let condition = if self.text() == "let" {
            self.begin(K::LetCondition);
            self.bump();
            let first = self.conditional_binding(remaining);
            let bindings = self.conditional_bindings(first, remaining);
            self.finish();
            bindings
        } else {
            vec![ConditionClause {
                pattern: None,
                value: self.expression(remaining),
            }]
        };
        let then_branch = self.block(remaining);
        let else_branch = if self.eat_word("else") {
            if matches!(self.text(), "if" | "{") {
                // An operator following the final brace applies to the entire if.
                let siblings = std::mem::take(&mut self.height);
                let branch = self.prefix(remaining);
                self.height = self.height.max(siblings);
                Some(Box::new(branch))
            } else {
                self.missing("expected a block or 'if' after 'else'");
                None
            }
        } else {
            None
        };
        ExprKind::If {
            condition,
            then_branch,
            else_branch,
        }
    }
}
