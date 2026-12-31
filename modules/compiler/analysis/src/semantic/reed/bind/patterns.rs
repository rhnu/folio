//! A pattern evaluates its input in the condition and reads slots only on the
//! success edge. The saved input and any saved length are hidden frame locals.
use folio_hir::{StmtId, UnaryOperator};

use super::{
    BTreeMap, Binder, Block, DeclarationFact, E, ExprId, Local, NameRef, Op, Place, SourceSpan,
    Statement, Symbol, Type, ast, base, control::Condition, display, nullable,
};

type Bindings<'a> = Vec<(&'a ast::Name, ExprId)>;

impl Binder<'_> {
    pub(super) fn if_condition<'a>(
        &mut self,
        condition: &'a ast::IfCondition,
    ) -> (Condition, Bindings<'a>) {
        let Some(pattern) = &condition.pattern else {
            return (self.condition(&condition.value), Vec::new());
        };
        let value = self.expr(&condition.value);
        let (test, bindings) = match pattern {
            ast::Pattern::Name(name) => {
                if !self.exits(value)
                    && let Some((store, test, present)) = self.snapshot(value)
                {
                    (self.saved_test(store, test), vec![(name, present)])
                } else {
                    (value, vec![(name, self.missing(self.at(name.range)))])
                }
            },
            ast::Pattern::Array(pattern) => self.array_pattern(pattern, value),
        };
        (
            Condition {
                value: test,
                yes: self.flow.clone(),
                no: self.flow.clone(),
            },
            bindings,
        )
    }

    pub(super) fn destructure(
        &mut self,
        at: SourceSpan,
        pattern: &ast::ArrayPattern,
        source: &ast::Expr,
        otherwise: &ast::Block,
        statements: &mut Block,
    ) -> bool {
        let value = self.expr(source);
        if self.exits(value) {
            statements.push(self.nodes.push_stmt(Statement::Expression(value)));
            return true;
        }
        let (test, bindings) = self.array_pattern(pattern, value);
        let failure = self.failure_block(otherwise);
        let mismatch = self.push(
            self.at(pattern.range),
            Type::Bool,
            E::Unary {
                operator: UnaryOperator::Not,
                operand: test,
            },
            None,
        );
        let guard = self.push(
            at,
            Type::Void,
            E::If {
                condition: mismatch,
                then_branch: failure,
                else_if: Vec::new(),
                else_branch: None,
            },
            None,
        );
        statements.push(self.nodes.push_stmt(Statement::Expression(guard)));
        for (name, slot) in bindings {
            self.bind_value(name, slot, at.range.end, statements);
        }
        false
    }

    fn array_pattern<'a>(
        &mut self,
        pattern: &'a ast::ArrayPattern,
        value: ExprId,
    ) -> (ExprId, Bindings<'a>) {
        let ty = self.ty(value);
        if !matches!(base(&ty), Type::Array(_)) {
            if !matches!(ty, Type::Never | Type::Error) {
                self.facts.error(
                    self.nodes[value].span,
                    "reed.array-required",
                    format!("an array pattern requires an array, found {}", display(&ty)),
                );
            }
            return (
                value,
                pattern
                    .names
                    .iter()
                    .map(|name| (name, self.missing(self.at(name.range))))
                    .collect(),
            );
        }
        let (store, present, array) = if matches!(ty, Type::Nullable(_)) {
            let (store, test, array) = self.snapshot(value).expect("nullable array");
            (store, Some(test), array)
        } else {
            let (store, array) = self.save(value, "items");
            (store, None, array)
        };
        let at = self.at(pattern.range);
        let count = pattern.names.len();
        let prefix = pattern.rest.unwrap_or(count);
        let length = self.array_length(at, array);
        // Suffix indices share the length already used by the bounds check.
        let (save, length) = if prefix < count {
            let (save, read) = self.save(length, "length");
            (Some(save), read)
        } else {
            (None, length)
        };
        let limit = self.literal(at, count.to_string().into());
        let compare = if pattern.rest.is_some() {
            Op::GreaterEqual
        } else {
            Op::Equal
        };
        let mut test = self.push(
            at,
            Type::Bool,
            E::Binary {
                operator: compare.at(at),
                left: length,
                right: limit,
            },
            None,
        );
        if let Some(save) = save {
            test = self.saved_test(save, test);
        }
        if let Some(present) = present {
            // The length read itself must be skipped for a missing array.
            test = self.push(
                at,
                Type::Bool,
                E::Binary {
                    operator: Op::And.at(at),
                    left: present,
                    right: test,
                },
                None,
            );
        }
        let bindings = self.array_bindings(&pattern.names, prefix, array, length);
        (self.saved_test(store, test), bindings)
    }

    fn array_bindings<'a>(
        &mut self,
        names: &'a [ast::Name],
        prefix: usize,
        array: ExprId,
        length: ExprId,
    ) -> Bindings<'a> {
        let count = names.len();
        let mut seen = BTreeMap::new();
        let mut bindings = Vec::with_capacity(count);
        for (i, name) in names.iter().enumerate() {
            if self.stopped() {
                break;
            }
            let span = self.at(name.range);
            if let Some(earlier) = seen.insert(&name.text, span) {
                self.facts.conflict(
                    span,
                    "reed.duplicate-pattern-binding",
                    "array bindings need distinct names",
                    Some(earlier),
                );
            }
            let index = if i < prefix {
                self.literal(span, i.to_string().into())
            } else {
                let distance = self.literal(span, (count - i).to_string().into());
                self.push(
                    span,
                    Type::Int,
                    E::Binary {
                        operator: Op::Subtract.at(span),
                        left: length,
                        right: distance,
                    },
                    None,
                )
            };
            bindings.push((name, self.array_slot(span, array, index)));
        }
        bindings
    }

    pub(super) fn saved_test(&mut self, store: StmtId, test: ExprId) -> ExprId {
        self.push(
            self.nodes[test].span,
            Type::Bool,
            E::Block {
                statements: vec![store],
                tail: Some(test),
            },
            None,
        )
    }

    pub(super) fn array_length(&mut self, at: SourceSpan, array: ExprId) -> ExprId {
        self.push(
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
        )
    }

    pub(super) fn array_slot(&mut self, at: SourceSpan, array: ExprId, index: ExprId) -> ExprId {
        let ty = match self.ty(array) {
            Type::Array(element) => nullable(*element),
            _ => Type::Error,
        };
        self.push(at, ty, E::Place(Place::Element { array, index }), None)
    }

    pub(super) fn bind_value(
        &mut self,
        name: &ast::Name,
        value: ExprId,
        start: usize,
        body: &mut Block,
    ) {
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
}
