//! Typed expression formation. Operators never inherit Papyrus truthiness
//! or implicit string conversion.
use folio_hir::UnaryOperator;

use super::{
    Binder, Constant, E, ExprId, Op, SourceSpan, Type, ast, base, check_type, constants,
    control::safe_operation, display, nullable, places::Access, types,
};

pub(super) fn binary_operator(op: &str) -> Option<Op> {
    Some(match op {
        "+" => Op::Add,
        "-" => Op::Subtract,
        "*" => Op::Multiply,
        "/" => Op::Divide,
        "%" => Op::Remainder,
        "==" => Op::Equal,
        "!=" => Op::NotEqual,
        "<" => Op::Less,
        ">" => Op::Greater,
        "<=" => Op::LessEqual,
        ">=" => Op::GreaterEqual,
        _ => return None,
    })
}

pub(super) fn arithmetic(op: Op, ty: &Type) -> bool {
    match ty {
        Type::Int => true,
        Type::Float => op != Op::Remainder,
        Type::String => op == Op::Add,
        _ => false,
    }
}

impl Binder<'_> {
    pub(super) fn expr(&mut self, expr: &ast::Expr) -> ExprId { self.expr_expected(expr, None) }

    /// A destination can supply an array literal's element type. All conversions
    /// on ordinary expressions still run at the enclosing assignment or join.
    pub(super) fn expr_expected(&mut self, expr: &ast::Expr, expected: Option<&Type>) -> ExprId {
        use ast::ExprKind as X;
        let at = self.at(expr.range);
        if self.stopped() {
            return self.missing(at);
        }
        if let Some(operation) = safe_operation(expr) {
            return self.safe(operation, None, at, false);
        }
        match &expr.kind {
            X::Error => self.missing(at),
            X::Literal(raw) => self.literal(at, Constant::from(raw.as_str())),
            X::Array(items) => self.array_literal(items, expected, at),
            X::Interpolated(parts) => self.interpolate(parts, at),
            X::Range { .. } => self.error(
                at,
                "reed.range-context",
                "use an integer range as a for loop source or the right operand of in or !in",
            ),
            X::Name(_) | X::Member { .. } | X::Index { .. } => self.place(expr, Access::Read),
            X::Block(block) => self.block_expected(block, expected),
            X::Match { subject, arms } => self.matching(subject, arms, at, expected),
            X::If {
                condition,
                then_branch,
                else_branch,
            } => self.conditional(condition, then_branch, else_branch.as_deref(), at, expected),
            X::Unary { op, operand } => self.unary(expr, op, operand, at),
            X::Binary {
                left, op, right, ..
            } if op == "??" => {
                if let Some(operation) = safe_operation(left) {
                    self.safe(operation, Some(right), at, false)
                } else {
                    let value = self.expr(left);
                    self.coalesce(value, right, at)
                }
            },
            X::Binary {
                left,
                op,
                op_range,
                right,
            } => self.binary(left, op, self.at(*op_range), right, at),
            X::Call { callee, arguments } => match &callee.kind {
                X::Name(name) => self.call(None, name, arguments, at),
                X::Member { receiver, name, .. } => {
                    let id = self.receiver(receiver);
                    self.call(Some(id), name, arguments, at)
                },
                _ => self.error(
                    at,
                    "reed.not-callable",
                    "a function call must name a callable declaration",
                ),
            },
            X::Cast { value, ty } => {
                let value = self.expr(value);
                let actual = self.ty(value);
                if self.exits(value) {
                    return value;
                }
                let requested = check_type(self.world, self.scope, self.file, ty, &mut self.facts);
                if !types::castable(self.world, base(&actual), base(&requested))
                    && requested != Type::Error
                {
                    return self.error(
                        at,
                        "reed.invalid-cast",
                        format!(
                            "cannot cast {} to {}",
                            display(&actual),
                            display(&requested)
                        ),
                    );
                }
                // An unresolved operand cannot prove a reference cast is
                // non-null, even when the requested type is already known.
                let target = if actual == Type::Error
                    && matches!(requested, Type::Script(_) | Type::Array(_))
                {
                    Type::Error
                } else if matches!(actual, Type::Nullable(_) | Type::None)
                    || !super::assignable(self.world, &actual, &requested)
                {
                    nullable(requested)
                } else {
                    requested
                };
                self.push(at, target.clone(), E::Cast { value, target }, None)
            },
            X::NewArray { element, length } => self.new_array(element, length, at),
        }
    }

    fn new_array(&mut self, element: &ast::TypeRef, length: &ast::Expr, at: SourceSpan) -> ExprId {
        let element_type = check_type(self.world, self.scope, self.file, element, &mut self.facts);
        if !self.world.permits_zero(&element_type) {
            self.facts.error(
                self.at(element.range),
                "reed.enum-initializer",
                "this enum has no zero member. Use an array literal with explicit values",
            );
        }
        if matches!(element_type, Type::Nullable(_) | Type::Array(_)) {
            self.facts.error(
                self.at(element.range),
                "reed.array-element",
                "specify a scalar or script element type. Object array reads already allow none",
            );
        }
        let length = self.expr(length);
        self.coerce(length, &Type::Int);
        self.push(
            at,
            Type::Array(Box::new(element_type.clone())),
            E::NewArray {
                element_type,
                length,
            },
            None,
        )
    }

    fn unary(&mut self, expr: &ast::Expr, op: &str, operand: &ast::Expr, at: SourceSpan) -> ExprId {
        if op == "-"
            && matches!(operand.kind, ast::ExprKind::Literal(_))
            && let Some(folded) = constants::evaluate(expr, &mut |_, _| None)
        {
            return self.literal(at, folded.value);
        }
        let id = self.expr(operand);
        if self.exits(id) {
            return id;
        }
        let ty = self.ty(id);
        let operator = match op {
            "!" => {
                self.coerce(id, &Type::Bool);
                UnaryOperator::Not
            },
            "+" | "-" => {
                if !matches!(ty, Type::Float | Type::Int | Type::Error) {
                    return self.error(at, "reed.invalid-unary", "expected a numeric operand");
                }
                if op == "+" {
                    UnaryOperator::Positive
                } else {
                    UnaryOperator::Negative
                }
            },
            _ => return self.missing(at),
        };
        self.push(
            at,
            ty,
            E::Unary {
                operator,
                operand: id,
            },
            None,
        )
    }

    /// Build a comparison or logical operation for already-checked operands.
    pub(super) fn bool_binary(
        &mut self,
        at: SourceSpan,
        op: Op,
        left: ExprId,
        right: ExprId,
    ) -> ExprId {
        self.push(
            at,
            Type::Bool,
            E::Binary {
                operator: op.at(at),
                left,
                right,
            },
            None,
        )
    }

    fn binary(
        &mut self,
        left: &ast::Expr,
        token: &str,
        location: SourceSpan,
        right: &ast::Expr,
        at: SourceSpan,
    ) -> ExprId {
        if let Some(test) = self.binary_condition(left, token, location, right, at) {
            self.flow = test.yes;
            self.flow.intersect(&test.no);
            return test.value;
        }
        if matches!(token, "|" | "&" | "in" | "!in") {
            let lhs = self.expr(left);
            let rhs = self.expr(right);
            return self.set_operation(lhs, token, location, rhs, at);
        }
        let Some(op) = binary_operator(token) else {
            return self.missing(at);
        };
        let left = self.expr(left);
        let right = self.expr(right);
        if self.exits(left) || self.exits(right) {
            return self.push(
                at,
                Type::Never,
                E::Binary {
                    operator: op.at(location),
                    left,
                    right,
                },
                None,
            );
        }
        let a = self.ty(left);
        let b = self.ty(right);
        let equality = matches!(op, Op::Equal | Op::NotEqual);
        if equality && a == Type::String && b == Type::String {
            self.check_state_comparison(left, right);
        }
        let ordering = matches!(
            op,
            Op::Less | Op::LessEqual | Op::Greater | Op::GreaterEqual
        );
        let common = types::common(self.world, &a, &b);
        let valid = common.as_ref().is_some_and(|ty| match ty {
            Type::Void | Type::Never | Type::None => false,
            Type::Error => true,
            _ if equality => true,
            _ if ordering => matches!(ty, Type::Int | Type::Float),
            _ => arithmetic(op, ty),
        });
        if !valid {
            return self.error(
                location,
                "reed.invalid-binary",
                format!(
                    "operator {token} cannot combine {} and {}",
                    display(&a),
                    display(&b)
                ),
            );
        }
        let ty = common.expect("a valid operator has a common operand type");
        self.coerce(left, &ty);
        self.coerce(right, &ty);
        let result = if equality || ordering { Type::Bool } else { ty };
        self.push(
            at,
            result,
            E::Binary {
                operator: op.at(location),
                left,
                right,
            },
            None,
        )
    }
}
