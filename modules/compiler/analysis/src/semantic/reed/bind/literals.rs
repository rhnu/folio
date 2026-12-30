//! Runtime literals expand to existing typed operations. Target array bounds,
//! casts and concatenation keep the same rules as their hand-written forms.
use super::{
    Binder, E, ExprId, Op, Place, SourceSpan, Statement, Type, ast, base, display, nullable, types,
};

impl Binder<'_> {
    pub(super) fn array_literal(
        &mut self,
        items: &[ast::Expr],
        expected: Option<&Type>,
        at: SourceSpan,
    ) -> ExprId {
        if items.is_empty() {
            return self.error(
                at,
                "reed.empty-array",
                "an array literal needs at least one element",
            );
        }
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            if self.stopped() {
                return self.missing(at);
            }
            values.push(self.expr(item));
        }
        let element_type = match expected.map(base) {
            Some(Type::Array(element)) => element.as_ref().clone(),
            _ => match self.infer_element(&values, at) {
                Type::Error => return self.missing(at),
                Type::Never => return values[0],
                ty => ty,
            },
        };

        // Save one fresh array per evaluation. The store for each slot is the
        // only use of its initializer, including calls that may suspend.
        let ty = Type::Array(Box::new(element_type.clone()));
        // The synthetic length has no token. Anchor it at the opening bracket
        // without hiding the type of the array in editor queries.
        let mut length_at = at;
        length_at.range.end = length_at.range.start;
        let length = self.literal(length_at, items.len().to_string().into());
        let slot = nullable(element_type.clone());
        let allocation = self.push(
            at,
            ty.clone(),
            E::NewArray {
                element_type,
                length,
            },
            None,
        );
        let (store, array) = self.save(allocation, "array");
        let mut statements = Vec::with_capacity(values.len() + 1);
        statements.push(store);
        let mut exits = false;
        for (ordinal, value) in values.into_iter().enumerate() {
            self.coerce(value, &slot);
            exits |= self.exits(value);
            let span = self.nodes[value].span;
            let index = self.literal(span, ordinal.to_string().into());
            let target = self.push(
                span,
                slot.clone(),
                E::Place(Place::Element { array, index }),
                None,
            );
            statements.push(self.nodes.push_stmt(Statement::Assignment {
                span,
                target,
                value,
                compound: None,
            }));
        }
        self.push(
            at,
            if exits { Type::Never } else { ty },
            E::Block {
                statements,
                tail: Some(array),
            },
            None,
        )
    }

    fn infer_element(&mut self, values: &[ExprId], at: SourceSpan) -> Type {
        let mut element = Type::Never;
        for &id in values {
            let next = self.ty(id);
            if matches!(base(&next), Type::Array(_) | Type::Void) {
                self.facts.error(
                    self.nodes[id].span,
                    "reed.array-element",
                    "expected a scalar or script reference as an array element",
                );
                return Type::Error;
            }
            let Some(common) = types::common(self.world, &element, &next) else {
                self.facts.error(
                    self.nodes[id].span,
                    "reed.array-element",
                    format!(
                        "array elements of types {} and {} have no common type",
                        display(&element),
                        display(&next)
                    ),
                );
                return Type::Error;
            };
            element = common;
        }
        if element == Type::None {
            self.facts.error(
                at,
                "reed.type-required",
                "an array containing only none needs an explicit object array type",
            );
            return Type::Error;
        }
        // The array stores the declared script type. Reads add nullability.
        base(&element).clone()
    }

    pub(super) fn interpolate(&mut self, parts: &[ast::Expr], at: SourceSpan) -> ExprId {
        if parts.is_empty() {
            return self.literal(at, "\"\"".into());
        }
        let mut strings = Vec::with_capacity(parts.len());
        for part in parts {
            if self.stopped() {
                return self.missing(at);
            }
            let value = self.expr(part);
            let ty = self.ty(value);
            let span = self.at(part.range);
            strings.push(if matches!(ty, Type::String | Type::Never) {
                value
            } else if super::super::super::castable(self.world, base(&ty), &Type::String) {
                self.push(
                    span,
                    Type::String,
                    E::Cast {
                        value,
                        target: Type::String,
                    },
                    None,
                )
            } else {
                self.error(
                    span,
                    "reed.interpolation-type",
                    format!("cannot interpolate {} as a String", display(&ty)),
                )
            });
        }
        if let [value] = strings.as_slice() {
            return self.push(at, self.ty(*value), E::Parenthesized(*value), None);
        }
        self.concatenate(&strings, at)
    }

    /// Balance the generated tree so a long flat interpolation cannot cause
    /// linear recursion in later passes. Operands still run left to right.
    fn concatenate(&mut self, parts: &[ExprId], at: SourceSpan) -> ExprId {
        if let [value] = parts {
            return *value;
        }
        let (first, rest) = parts.split_at(parts.len() / 2);
        let left = self.concatenate(first, at);
        let right = self.concatenate(rest, at);
        self.push(
            at,
            Type::String,
            E::Binary {
                operator: Op::Add.at(at),
                left,
                right,
            },
            None,
        )
    }
}
