//! Compile an ordered match to a saved subject and a single conditional.
//! Array tests can read a slot after proving bounds. Only the selected body runs.
use std::collections::{HashMap, hash_map::Entry};

use folio_hir::ConstantValue as Value;

use super::{
    Binder, E, ExprId, Flow, HashSet, Op, Place, SourceSpan, Type, World, ast, base, display,
    patterns::{ArrayShape, Bindings, SharedChoice},
};

#[derive(PartialEq, Eq, Hash)]
enum Pattern {
    Literal(Value),
    Frame(SourceSpan),
}

struct Coverage {
    // Only a closed set of values can be exhausted without a wildcard.
    remaining: Option<HashSet<Value>>,
    needs_array: bool,
    arrays: Vec<(ArrayShape, SourceSpan)>,
    seen: HashMap<Pattern, SourceSpan>,
}

impl Coverage {
    fn new(world: &World, ty: &Type) -> Self {
        let needs_array = matches!(base(ty), Type::Array(_));
        let remaining = match ty {
            Type::Array(_) => Some(HashSet::new()),
            Type::Nullable(_) if needs_array => Some(HashSet::from([Value::None])),
            Type::Bool => Some(HashSet::from([Value::Bool(false), Value::Bool(true)])),
            Type::Enum { flags: false, .. } => world.variants(ty).and_then(|variants| {
                variants
                    .values()
                    .map(|v| v.constant.as_ref()?.value().cloned())
                    .collect()
            }),
            _ => None,
        };
        Self {
            remaining,
            needs_array,
            arrays: Vec::new(),
            seen: HashMap::new(),
        }
    }

    fn complete(&self) -> bool {
        !self.needs_array && self.remaining.as_ref().is_some_and(HashSet::is_empty)
    }

    fn record(&mut self, pattern: Pattern, at: SourceSpan) -> Option<SourceSpan> {
        if let (Some(remaining), Pattern::Literal(value)) = (&mut self.remaining, &pattern) {
            remaining.remove(value);
        }
        match self.seen.entry(pattern) {
            Entry::Occupied(first) => Some(*first.get()),
            Entry::Vacant(slot) => {
                slot.insert(at);
                None
            },
        }
    }
}

impl Binder<'_> {
    pub(super) fn matching(
        &mut self,
        subject: &ast::Expr,
        arms: &[ast::MatchArm],
        at: SourceSpan,
        expected: Option<&Type>,
    ) -> ExprId {
        let value = self.expr(subject);
        let ty = self.ty(value);
        if ty == Type::Never {
            return value;
        }
        if matches!(ty, Type::Void | Type::None) {
            return self.error(
                self.at(subject.range),
                "reed.match-subject",
                "match requires a typed value",
            );
        }
        let local = match (&ty, &self.nodes[value].kind) {
            (Type::Nullable(_), E::Place(Place::Frame)) => self.nodes[value]
                .binding
                .as_ref()
                .map(|binding| binding.symbol.clone()),
            _ => None,
        };
        let (store, saved) = self.save(value, "match");
        let mut coverage = Coverage::new(self.world, &ty);
        let mut choice = SharedChoice::for_match(arms);
        let mut next = self.flow.clone();
        let mut joined: Option<Flow> = None;
        let mut result = Type::Never;
        let mut branches = Vec::new();
        let mut fallback = None;
        for arm in arms {
            if self.stopped() {
                return self.missing(at);
            }
            if fallback.is_some() {
                self.facts.error(
                    self.at(arm.range),
                    "reed.unreachable-arm",
                    "previous match arms cover every value",
                );
            }
            self.flow.clone_from(&next);
            let (tests, bindings, present) =
                self.arm_tests(arm, saved, &ty, &mut coverage, &mut choice);
            // Only a stable local still names the saved value after the tests.
            if let Some(local) = &local {
                if coverage.seen.contains_key(&Pattern::Literal(Value::None)) {
                    next.present.insert(local.clone());
                }
                if present {
                    self.flow.present.insert(local.clone());
                }
            }
            let body = self.block_with_bindings(&arm.body, expected, &bindings);
            if !self.exits(body) {
                if let Some(joined) = &mut joined {
                    joined.intersect(&self.flow);
                } else {
                    joined = Some(self.flow.clone());
                }
                result = self.branch_type(&result, &self.ty(body), self.nodes[body].span);
            }
            if tests.is_empty() || coverage.complete() {
                fallback = Some(body);
            } else {
                branches.push((self.pattern_tests(Op::Or, &tests), body));
            }
        }
        self.flow = joined.unwrap_or(next);
        let Some(last) = fallback else {
            return self.error(
                at,
                "reed.non-exhaustive-match",
                format!(
                    "match on {} needs the missing patterns or a final _ arm",
                    display(&ty)
                ),
            );
        };
        let tail = self.match_branches(at, &result, branches, last);
        self.push(
            at,
            result,
            E::Block {
                statements: vec![store],
                tail: Some(tail),
            },
            None,
        )
    }

    fn arm_tests<'a>(
        &mut self,
        arm: &'a ast::MatchArm,
        saved: ExprId,
        ty: &Type,
        coverage: &mut Coverage,
        choice: &mut Option<SharedChoice>,
    ) -> (Vec<ExprId>, Bindings<'a>, bool) {
        let mut tests = Vec::with_capacity(arm.patterns.len());
        let mut bindings = Vec::new();
        let mut present = !arm.patterns.is_empty();
        for pattern in &arm.patterns {
            match pattern {
                ast::MatchPattern::Value(expr) => {
                    let id = self.match_pattern(expr, ty, coverage);
                    present &= matches!(self.nodes[id].ty, Type::Script(_) | Type::Array(_));
                    tests.push(self.pattern_binary(self.at(expr.range), Op::Equal, saved, id));
                },
                ast::MatchPattern::Array(pattern) => {
                    let before = self.facts.diagnostics.len();
                    let checked = self.array_test(pattern, saved, choice.as_mut());
                    let at = self.at(pattern.range);
                    if let Some(shape) = checked.shape
                        && before == self.facts.diagnostics.len()
                        && !coverage.complete()
                    {
                        self.cover_array(shape, at, coverage);
                    }
                    if !checked.bindings.is_empty() && arm.patterns.len() > 1 {
                        self.facts.error(
                            at,
                            "reed.alternative-binding",
                            "an array pattern with bindings must be the only pattern in its arm",
                        );
                    } else {
                        bindings = checked.bindings;
                    }
                    tests.push(checked.test);
                },
            }
        }
        (tests, bindings, present)
    }

    fn cover_array(&mut self, shape: ArrayShape, at: SourceSpan, coverage: &mut Coverage) {
        if let Some((earlier, first)) = coverage
            .arrays
            .iter()
            .find(|(earlier, _)| earlier.covers(&shape))
        {
            let (code, message) = if earlier == &shape {
                (
                    "reed.duplicate-pattern",
                    "this array pattern was already matched",
                )
            } else {
                (
                    "reed.unreachable-arm",
                    "an earlier pattern covers every array matched here",
                )
            };
            self.facts.conflict(at, code, message, Some(*first));
            return;
        }
        if shape.all_present() {
            coverage.needs_array = false;
        }
        coverage.arrays.push((shape, at));
    }

    /// Coerce once the common type of all continuing arms is known. The last
    /// arm is unconditional even when its patterns prove exhaustiveness.
    fn match_branches(
        &mut self,
        at: SourceSpan,
        result: &Type,
        branches: Vec<(ExprId, ExprId)>,
        last: ExprId,
    ) -> ExprId {
        self.coerce(last, result);
        for &(_, body) in &branches {
            self.coerce(body, result);
        }
        let mut branches = branches.into_iter();
        let Some((condition, then_branch)) = branches.next() else {
            return last;
        };
        self.push(
            at,
            result.clone(),
            E::If {
                condition,
                then_branch,
                else_if: branches.collect(),
                else_branch: Some(last),
            },
            None,
        )
    }

    fn match_pattern(&mut self, pattern: &ast::Expr, ty: &Type, coverage: &mut Coverage) -> ExprId {
        let id = self.expr(pattern);
        let fact = &self.nodes[id];
        let at = self.at(pattern.range);
        let key = match &fact.kind {
            E::Literal(value) => value
                .value()
                .map(|v| Pattern::Literal(pattern_value(v, ty))),
            E::Place(Place::Frame) | E::AssumeSome(_) => fact
                .binding
                .as_ref()
                .and_then(|b| b.definition)
                .map(Pattern::Frame),
            _ => None,
        };
        if let Some(key) = key {
            self.cover_pattern(key, at, coverage);
        } else if fact.ty != Type::Error {
            self.facts.error(
                at,
                "reed.match-pattern",
                "match a literal, constant, enum member or local value",
            );
        }
        self.coerce(id, ty);
        id
    }

    fn cover_pattern(&mut self, key: Pattern, at: SourceSpan, coverage: &mut Coverage) {
        if let Some(first) = coverage.record(key, at) {
            self.facts.conflict(
                at,
                "reed.duplicate-pattern",
                "this value was already matched",
                Some(first),
            );
        }
    }

    /// Balance long lists of alternatives or slot constraints without changing
    /// the short-circuit order.
    pub(super) fn pattern_tests(&mut self, op: Op, tests: &[ExprId]) -> ExprId {
        if let [only] = tests {
            return *only;
        }
        let (first, rest) = tests.split_at(tests.len() / 2);
        let left = self.pattern_tests(op, first);
        let right = self.pattern_tests(op, rest);
        self.pattern_binary(self.nodes[left].span, op, left, right)
    }

    pub(super) fn pattern_binary(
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
}

#[expect(
    clippy::cast_precision_loss,
    reason = "compare after Skyrim's Int to Float conversion"
)]
pub(super) fn pattern_value(value: &Value, subject: &Type) -> Value {
    match value {
        Value::Int(n) if *subject == Type::Float => Value::FloatBits((*n as f32).to_bits()),
        Value::FloatBits(bits) if *bits == (-0f32).to_bits() => Value::FloatBits(0),
        // Skyrim compares strings without regard to ASCII case. Preserve the
        // source spelling in the literal and normalize only the coverage key.
        Value::String(text)
            if *subject == Type::String && text.bytes().any(|b| b.is_ascii_uppercase()) =>
        {
            Value::String(text.to_ascii_lowercase().into())
        },
        other => other.clone(),
    }
}
