//! Path facts apply only to stable frame values. A property, index or call
//! must be evaluated again unless a guard explicitly saves its result.
use folio_hir::StmtId;

use super::{
    Binder, Binding, DeclarationFact, E, ExprId, Flow, NameRef, Op, Place, SourceSpan, Statement,
    Symbol, TextRange, Type, ast, base, display, nullable, patterns::Success, places::Access,
    types,
};

#[derive(Clone, Copy)]
pub(super) struct Safe<'a> {
    range: TextRange,
    receiver: &'a ast::Expr,
    access: SafeAccess<'a>,
}

#[derive(Clone, Copy)]
enum SafeAccess<'a> {
    Member(&'a ast::Name, Option<&'a [ast::Argument]>),
    Index(&'a ast::Expr),
}

struct CheckedAccess {
    store: StmtId,
    test: ExprId,
    success: ExprId,
    miss: Flow,
}

pub(super) fn safe_operation(expr: &ast::Expr) -> Option<Safe<'_>> {
    let (member, arguments) = match &expr.kind {
        ast::ExprKind::Index {
            receiver,
            index,
            safe: true,
        } => {
            return Some(Safe {
                range: expr.range,
                receiver,
                access: SafeAccess::Index(index),
            });
        },
        ast::ExprKind::Call { callee, arguments } => (&callee.kind, Some(arguments.as_slice())),
        member => (member, None),
    };
    let ast::ExprKind::Member {
        receiver,
        name,
        safe: true,
    } = member
    else {
        return None;
    };
    Some(Safe {
        range: expr.range,
        receiver,
        access: SafeAccess::Member(name, arguments),
    })
}

pub(super) struct Condition {
    pub value: ExprId,
    pub yes: super::Flow,
    pub no: super::Flow,
}

impl Binder<'_> {
    pub(super) fn conditional(
        &mut self,
        condition: &[ast::ConditionClause],
        yes: &ast::Block,
        no: Option<&ast::Expr>,
        at: SourceSpan,
        expected: Option<&Type>,
    ) -> ExprId {
        let outer = (condition.len() > 1).then(|| self.locals.clone());
        let (test, passed) = self.clause_tests(condition, yes.range);
        self.flow = test.yes;
        let then_branch = match passed {
            Success::Bind(bindings) => self.block_with_bindings(yes, expected, &bindings),
            Success::Exit(exit) => exit,
        };
        if let Some(locals) = outer {
            self.locals = locals;
        }
        let yes_flow = std::mem::replace(&mut self.flow, test.no);
        let else_branch = no.map(|expr| self.expr_expected(expr, expected));
        let yes_ty = self.ty(then_branch);
        let no_ty = else_branch.map_or(Type::Void, |id| self.ty(id));
        if no_ty == Type::Never {
            self.flow = yes_flow;
        } else if yes_ty != Type::Never {
            self.flow.intersect(&yes_flow);
        }
        let ty = if let Some(other) = else_branch {
            self.join(then_branch, other, at)
        } else {
            Type::Void
        };
        self.push(
            at,
            ty,
            E::If {
                condition: test.value,
                then_branch,
                else_if: Vec::new(),
                else_branch,
            },
            None,
        )
    }

    fn join(&mut self, left: ExprId, right: ExprId, at: SourceSpan) -> Type {
        let ty = self.branch_type(&self.ty(left), &self.ty(right), at);
        self.coerce(left, &ty);
        self.coerce(right, &ty);
        ty
    }

    pub(super) fn branch_type(&mut self, a: &Type, b: &Type, at: SourceSpan) -> Type {
        types::common(self.world, a, b).unwrap_or_else(|| {
            self.facts.error(
                at,
                "reed.branch-type",
                format!(
                    "incompatible branch results {} and {}",
                    display(a),
                    display(b)
                ),
            );
            Type::Error
        })
    }

    /// Thread two independent exits through each short-circuit operand. A
    /// write in the right operand invalidates an earlier proof on that path.
    pub(super) fn condition(&mut self, expr: &ast::Expr) -> Condition {
        use ast::ExprKind as X;
        if let X::Unary { op, operand } = &expr.kind
            && op == "!"
        {
            let inner = self.condition(operand);
            let value = self.push(
                self.at(expr.range),
                Type::Bool,
                E::Unary {
                    operator: folio_hir::UnaryOperator::Not,
                    operand: inner.value,
                },
                None,
            );
            return Condition {
                value,
                yes: inner.no,
                no: inner.yes,
            };
        }
        if let X::Binary {
            left,
            op,
            op_range,
            right,
        } = &expr.kind
            && let Some(test) =
                self.binary_condition(left, op, self.at(*op_range), right, self.at(expr.range))
        {
            return test;
        }
        let value = self.expr(expr);
        self.coerce(value, &Type::Bool);
        let mut result = Condition {
            value,
            yes: self.flow.clone(),
            no: self.flow.clone(),
        };
        if let X::Binary {
            left, op, right, ..
        } = &expr.kind
            && matches!(op.as_str(), "==" | "!=")
        {
            let name = match (&left.kind, &right.kind) {
                (X::Name(name), X::Literal(literal)) | (X::Literal(literal), X::Name(name))
                    if literal == "none" =>
                {
                    name
                },
                _ => return result,
            };
            if let Some(local) = self.locals.get(&name.text)
                && matches!(local.declaration.ty, Type::Nullable(_))
            {
                let symbol = &local.declaration.symbol;
                let (present, absent) = if op == "!=" {
                    (&mut result.yes, &mut result.no)
                } else {
                    (&mut result.no, &mut result.yes)
                };
                present.present.insert(symbol.clone());
                absent.present.remove(symbol);
            }
        }
        result
    }

    /// Branching operators preserve separate flow facts in conditions. In a
    /// value context their continuing paths join after the expression.
    pub(super) fn binary_condition(
        &mut self,
        left: &ast::Expr,
        op: &str,
        token: SourceSpan,
        right: &ast::Expr,
        at: SourceSpan,
    ) -> Option<Condition> {
        match (op, &right.kind) {
            ("&&", _) => Some(self.logical(left, Op::And, token, right, at)),
            ("||", _) => Some(self.logical(left, Op::Or, token, right, at)),
            (
                "in" | "!in",
                ast::ExprKind::Range {
                    start,
                    end,
                    inclusive,
                },
            ) => Some(self.range_membership(left, start, end, *inclusive, op == "!in", at)),
            _ => None,
        }
    }

    fn logical(
        &mut self,
        left: &ast::Expr,
        op: Op,
        token: SourceSpan,
        right: &ast::Expr,
        at: SourceSpan,
    ) -> Condition {
        let lhs = self.condition(left);
        let and = op == Op::And;
        let (enter, skip) = if and {
            (lhs.yes, lhs.no)
        } else {
            (lhs.no, lhs.yes)
        };
        self.flow = enter;
        let mut rhs = self.condition(right);
        let joined = if and { &mut rhs.no } else { &mut rhs.yes };
        if self.exits(rhs.value) {
            *joined = skip;
        } else {
            joined.intersect(&skip);
        }
        let value = self.push(
            at,
            Type::Bool,
            E::Binary {
                operator: op.at(token),
                left: lhs.value,
                right: rhs.value,
            },
            None,
        );
        Condition {
            value,
            yes: rhs.yes,
            no: rhs.no,
        }
    }

    /// A snapshot is a compiler frame local. Both the test and its success
    /// arm use that local, so the original expression runs exactly once.
    pub(super) fn snapshot(&mut self, value: ExprId) -> Option<(StmtId, ExprId, ExprId)> {
        let at = self.nodes[value].span;
        let ty = self.ty(value);
        if !matches!(ty, Type::Nullable(_)) {
            if ty != Type::Error {
                self.facts.error(
                    at,
                    "reed.expected-nullable",
                    format!(
                        "a null guard requires a nullable reference, found {}",
                        display(&ty)
                    ),
                );
            }
            return None;
        }
        let (store, saved) = self.save(value, "guard");
        let (test, present) = self.present_test(saved);
        Some((store, test, present))
    }

    /// Test an already saved nullable input without evaluating it again.
    pub(super) fn present_test(&mut self, saved: ExprId) -> (ExprId, ExprId) {
        let at = self.nodes[saved].span;
        let none = self.literal(at, "none".into());
        let test = self.push(
            at,
            Type::Bool,
            E::Binary {
                operator: Op::NotEqual.at(at),
                left: saved,
                right: none,
            },
            None,
        );
        let present = self.push(
            at,
            base(&self.ty(saved)).clone(),
            E::AssumeSome(saved),
            None,
        );
        (test, present)
    }

    /// Emit the initializer once and reuse a frame-local read in generated HIR.
    pub(super) fn save(&mut self, value: ExprId, purpose: &str) -> (StmtId, ExprId) {
        let at = self.nodes[value].span;
        let ty = self.ty(value);
        let name = format!("__reed_{purpose}_{}", self.temporary);
        self.temporary += 1;
        let symbol = Symbol::Local {
            owner: Box::new(self.member.symbol.clone()),
            name: name.clone(),
            identity: at.range.start,
        };
        let declaration = DeclarationFact {
            symbol: symbol.clone(),
            ty: ty.clone(),
            span: at,
        };
        let store = self.nodes.push_stmt(Statement::Variable {
            declaration,
            value: Some(value),
        });
        let saved = self.push(
            at,
            ty,
            E::Place(Place::Frame),
            Some(Binding {
                symbol,
                definition: None,
                name: NameRef {
                    text: name,
                    span: at,
                },
            }),
        );
        (store, saved)
    }

    fn guarded(
        &mut self,
        at: SourceSpan,
        store: StmtId,
        condition: ExprId,
        then_branch: ExprId,
        else_branch: Option<ExprId>,
        ty: Type,
    ) -> ExprId {
        let branch = self.push(
            at,
            ty.clone(),
            E::If {
                condition,
                then_branch,
                else_if: Vec::new(),
                else_branch,
            },
            None,
        );
        self.push(
            at,
            ty,
            E::Block {
                statements: vec![store],
                tail: Some(branch),
            },
            None,
        )
    }

    pub(super) fn coalesce(
        &mut self,
        value: ExprId,
        fallback: &ast::Expr,
        at: SourceSpan,
    ) -> ExprId {
        if self.exits(value) {
            return value;
        }
        let snapshot = self.snapshot(value);
        let before = self.flow.clone();
        let other = self.expr_expected(fallback, Some(&self.ty(value)));
        if self.exits(other) {
            self.flow = before;
        } else {
            self.flow.intersect(&before);
        }
        let Some((store, test, present)) = snapshot else {
            return self.missing(at);
        };
        let ty = self.join(present, other, at);
        self.guarded(at, store, test, present, Some(other), ty)
    }

    /// The index runs only after the array is known to exist. Its writes
    /// reach a bounds failure but may be skipped on a missing array.
    fn checked_index(
        &mut self,
        value: ExprId,
        index: &ast::Expr,
        at: SourceSpan,
    ) -> Result<CheckedAccess, ExprId> {
        let ty = self.ty(value);
        if !matches!(base(&ty), Type::Array(_)) {
            return Err(if ty == Type::Error {
                self.missing(at)
            } else {
                self.error(at, "reed.array-required", "only arrays can be indexed")
            });
        }
        let (store, saved) = self.save(value, "array");
        let (presence, array) = if matches!(ty, Type::Nullable(_)) {
            let (test, array) = self.present_test(saved);
            (Some((test, self.flow.clone())), array)
        } else {
            (None, saved)
        };
        let offset = self.expr(index);
        self.coerce(offset, &Type::Int);
        if self.exits(offset) {
            if let Some((test, miss)) = presence {
                return Ok(CheckedAccess {
                    store,
                    test,
                    success: offset,
                    miss,
                });
            }
            return Err(self.push(
                at,
                Type::Never,
                E::Block {
                    statements: vec![store],
                    tail: Some(offset),
                },
                None,
            ));
        }
        let (save_index, index) = self.save(offset, "index");
        let zero = self.literal(at, "0".into());
        let nonnegative = self.bool_binary(at, Op::GreaterEqual, index, zero);
        let length = self.array_length(at, array);
        let below_length = self.bool_binary(at, Op::Less, index, length);
        let in_bounds = self.bool_binary(at, Op::And, nonnegative, below_length);
        let bounds = self.saved_test(save_index, in_bounds);
        let mut miss = self.flow.clone();
        let test = if let Some((present, absent)) = presence {
            miss.intersect(&absent);
            self.bool_binary(at, Op::And, present, bounds)
        } else {
            bounds
        };
        Ok(CheckedAccess {
            store,
            test,
            success: self.array_slot(at, array, index),
            miss,
        })
    }

    pub(super) fn safe(
        &mut self,
        operation: Safe<'_>,
        fallback: Option<&ast::Expr>,
        at: SourceSpan,
        discard: bool,
    ) -> ExprId {
        let value = self.expr(operation.receiver);
        if self.exits(value) {
            return value;
        }
        // The guarded operation ends before a following ?? fallback.
        let site = self.at(operation.range);
        let CheckedAccess {
            store,
            test,
            success,
            miss,
        } = match operation.access {
            SafeAccess::Member(name, arguments) => {
                let Some((store, test, present)) = self.snapshot(value) else {
                    return self.missing(at);
                };
                let miss = self.flow.clone();
                let success = if let Some(args) = arguments {
                    self.call(Some(present), name, args, site)
                } else {
                    self.member(present, name, site, Access::Read)
                };
                CheckedAccess {
                    store,
                    test,
                    success,
                    miss,
                }
            },
            SafeAccess::Index(index) => match self.checked_index(value, index, site) {
                Ok(access) => access,
                Err(exit) => return exit,
            },
        };
        let yes_ty = self.ty(success);
        let yes_flow = std::mem::replace(&mut self.flow, miss);
        if let Some(other) = fallback
            && !matches!(yes_ty, Type::Nullable(_))
        {
            let no = self.expr_expected(other, Some(&yes_ty));
            if self.exits(no) {
                self.flow = yes_flow;
            } else if !self.exits(success) {
                self.flow.intersect(&yes_flow);
            }
            let ty = self.join(success, no, at);
            return self.guarded(at, store, test, success, Some(no), ty);
        }
        if !self.exits(success) {
            self.flow.intersect(&yes_flow);
        }
        if (discard && matches!(operation.access, SafeAccess::Member(..))) || yes_ty == Type::Void {
            return self.guarded(at, store, test, success, None, Type::Void);
        }
        if !matches!(
            yes_ty,
            Type::Script(_) | Type::Array(_) | Type::Nullable(_) | Type::Error | Type::Never
        ) {
            return self.error(
                at,
                "reed.safe-value",
                "use ?? to supply a default for a scalar safe access",
            );
        }
        let none = self.literal(at, "none".into());
        let result = self.guarded(
            at,
            store,
            test,
            success,
            Some(none),
            if yes_ty == Type::Never {
                Type::None
            } else {
                nullable(yes_ty)
            },
        );
        // A nullable result may be absent even when the receiver was present.
        if let Some(other) = fallback {
            self.coalesce(result, other, at)
        } else {
            result
        }
    }
}
