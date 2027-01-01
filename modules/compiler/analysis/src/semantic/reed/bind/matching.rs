//! Compile an ordered match to a saved subject and a single conditional.
//! Array tests can read a slot after proving bounds. Only the selected body runs.
use std::collections::{HashMap, hash_map::Entry};

use folio_hir::ConstantValue as Value;

use super::{
    Binder, Binding, Block, E, ExprId, Flow, HashSet, Op, Place, SourceSpan, Statement, Symbol,
    Type, World, ast, base,
    control::Condition,
    display,
    patterns::{ArrayShape, Bindings, SharedChoice},
    reference,
};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Pattern {
    Literal(Value),
    Frame(SourceSpan),
}

#[derive(Clone)]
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

/// Facts retained on the unmatched path between consecutive arms.
struct MatchState {
    saved: ExprId,
    local: Option<Symbol>,
    coverage: Coverage,
    choice: Option<SharedChoice>,
    next: Flow,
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
        let mut state = MatchState {
            saved,
            local,
            coverage: Coverage::new(self.world, &ty),
            choice: SharedChoice::for_match(arms),
            next: self.flow.clone(),
        };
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
            let (test, body) = self.match_arm(arm, &ty, expected, &mut state);
            if !self.exits(body) {
                if let Some(joined) = &mut joined {
                    joined.intersect(&self.flow);
                } else {
                    joined = Some(self.flow.clone());
                }
                result = self.branch_type(&result, &self.ty(body), self.nodes[body].span);
            }
            if let Some(test) = test {
                branches.push((test, body));
            } else {
                fallback = Some(body);
            }
        }
        self.flow = joined.unwrap_or(state.next);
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

    /// A missing test marks the unconditional final branch.
    fn match_arm(
        &mut self,
        arm: &ast::MatchArm,
        ty: &Type,
        expected: Option<&Type>,
        state: &mut MatchState,
    ) -> (Option<ExprId>, ExprId) {
        self.flow.clone_from(&state.next);
        // Within a guarded arm earlier alternatives still exclude later
        // alternatives. No guarded pattern covers a later arm.
        let mut tentative = arm.guard.as_ref().map(|_| state.coverage.clone());
        let current = tentative.as_mut().unwrap_or(&mut state.coverage);
        let outer = (arm.guard.is_some() || arm.patterns.len() > 1).then(|| self.locals.clone());
        let enclosing_end = std::mem::replace(&mut self.block_end, arm.body.range.end);
        let (mut test, bindings, present) =
            self.arm_tests(arm, state.saved, ty, current, &mut state.choice);
        let total = test.is_none() || current.complete();
        // Only a stable local still names the saved value after the tests.
        if let Some(local) = &state.local {
            if current.seen.contains_key(&Pattern::Literal(Value::None)) {
                state.next.present.insert(local.clone());
            }
            if present {
                self.flow.present.insert(local.clone());
            }
        }
        let body = if let Some(guard) = &arm.guard {
            let Condition {
                value: check,
                yes,
                no,
            } = self.arm_guard(guard, bindings, &mut state.coverage, &mut state.local);
            self.flow = yes;
            let body = self.block_expected(&arm.body, expected);
            if self.exits(check) {
                // The guard itself leaves this function or loop. Preserve
                // the exit on the selected path without joining its body.
                test.get_or_insert_with(|| self.literal(self.at(arm.range), "true".into()));
                check
            } else {
                // Unless the patterns cover the entire remaining input,
                // later arms may also be reached without running the guard.
                if total {
                    state.next = no;
                } else {
                    state.next.intersect(&no);
                }
                test = Some(test.map_or(check, |matched| {
                    self.bool_binary(self.at(arm.range), Op::And, matched, check)
                }));
                body
            }
        } else {
            self.block_with_bindings(&arm.body, expected, &bindings)
        };
        self.block_end = enclosing_end;
        if let Some(outer) = outer {
            self.locals = outer;
        }
        if total && arm.guard.is_none() {
            test = None;
        }
        (test, body)
    }

    fn arm_tests<'a>(
        &mut self,
        arm: &'a ast::MatchArm,
        saved: ExprId,
        ty: &Type,
        coverage: &mut Coverage,
        choice: &mut Option<SharedChoice>,
    ) -> (Option<ExprId>, Bindings<'a>, bool) {
        let mut tests = Vec::with_capacity(arm.patterns.len());
        let mut bindings = Vec::with_capacity(arm.patterns.len());
        let mut present = !arm.patterns.is_empty();
        for pattern in &arm.patterns {
            match pattern {
                ast::MatchPattern::Value(expr) => {
                    let id = self.match_pattern(expr, ty, coverage);
                    present &= matches!(self.nodes[id].ty, Type::Script(_) | Type::Array(_));
                    tests.push(self.bool_binary(self.at(expr.range), Op::Equal, saved, id));
                    bindings.push(Vec::new());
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
                    bindings.push(checked.bindings);
                    tests.push(checked.test);
                },
            }
        }
        if tests.len() > 1 && bindings.iter().any(|group| !group.is_empty()) {
            let start = arm
                .guard
                .as_ref()
                .map_or(arm.body.range.start, |g| g.range.start);
            let test = self.alternative_captures(&mut tests, &bindings, start, self.at(arm.range));
            return (Some(test), Vec::new(), present);
        }
        let test = (!tests.is_empty()).then(|| self.pattern_tests(Op::Or, &tests));
        (test, bindings.pop().unwrap_or_default(), present)
    }

    /// Initialize captures on the matched edge, before testing the guard.
    /// The arm then reads these same locals even if the guard changes a slot.
    fn arm_guard(
        &mut self,
        guard: &ast::Expr,
        bindings: Bindings<'_>,
        coverage: &mut Coverage,
        subject: &mut Option<Symbol>,
    ) -> Condition {
        let mut captures = Block::new();
        for (name, value) in bindings {
            self.bind_value(name, value, guard.range.start, &mut captures);
        }
        let begin = (
            self.nodes.statements().len(),
            self.nodes.expressions().len(),
        );
        let mut checked = self.condition(guard);
        self.guard_effects(begin, coverage, subject);
        if !captures.is_empty() {
            checked.value = self.push(
                self.at(guard.range),
                self.ty(checked.value),
                E::Block {
                    statements: captures,
                    tail: Some(checked.value),
                },
                None,
            );
        }
        checked
    }

    /// A rejected guard can change previously tested frame values or mutate
    /// a slot through an alias. The saved subject and its length remain stable.
    fn guard_effects(
        &self,
        (statements, expressions): (usize, usize),
        coverage: &mut Coverage,
        subject: &mut Option<Symbol>,
    ) {
        let mut slots_changed = self
            .nodes
            .expressions()
            .skip(expressions)
            .any(|fact| matches!(fact.kind, E::Call { .. } | E::Place(Place::Property { .. })));
        for statement in self.nodes.statements().skip(statements) {
            let Statement::Assignment { target, .. } = statement else {
                continue;
            };
            let target = &self.nodes[*target];
            if matches!(target.kind, E::Place(Place::Element { .. })) {
                slots_changed = true;
            }
            if let E::Place(Place::Frame) = target.kind
                && let Some(binding) = &target.binding
                && let Some(at) = binding.definition
            {
                if subject.as_ref() == Some(&binding.symbol) {
                    *subject = None;
                }
                coverage.seen.remove(&Pattern::Frame(at));
                coverage.arrays.retain(|(shape, _)| !shape.depends_on(at));
            }
        }
        if slots_changed {
            coverage.arrays.retain(|(shape, _)| !shape.constrained());
        }
    }

    /// Allocate each binding once. A successful alternative writes its values
    /// in source order, even when their names occur in a different order.
    fn alternative_captures(
        &mut self,
        tests: &mut [ExprId],
        groups: &[Bindings<'_>],
        start: usize,
        at: SourceSpan,
    ) -> ExprId {
        let mut targets = HashMap::new();
        let mut declarations = Block::new();
        for &(name, value) in &groups[0] {
            let ty = self.ty(value);
            let declaration = self.declare_capture(name, ty.clone(), start);
            let target = self.push(
                declaration.span,
                ty,
                E::Place(Place::Frame),
                Some(Binding {
                    name: reference(self.file, name),
                    symbol: declaration.symbol.clone(),
                    definition: Some(declaration.span),
                }),
            );
            targets.insert(&name.text, target);
            declarations.push(self.nodes.push_stmt(Statement::Variable {
                declaration,
                value: None,
            }));
        }
        for (test, group) in tests.iter_mut().zip(groups) {
            let site = self.nodes[*test].span;
            let mut stores = Block::new();
            for &(name, value) in group {
                let Some(&target) = targets.get(&name.text) else {
                    continue;
                };
                let declaration = &self.nodes[target];
                if self.ty(value) != declaration.ty {
                    continue;
                }
                let span = self.at(name.range);
                if span != declaration.span {
                    let binding = declaration.binding.as_ref().expect("declared capture");
                    self.facts.record(
                        span,
                        binding.symbol.clone(),
                        declaration.ty.clone(),
                        binding.definition,
                        true,
                    );
                }
                stores.push(self.nodes.push_stmt(Statement::Assignment {
                    span,
                    target,
                    value,
                    compound: None,
                }));
            }
            if stores.len() != targets.len() || stores.len() != group.len() {
                self.facts.error(
                    site,
                    "reed.alternative-binding",
                    "each alternative must bind the same names with matching types",
                );
                continue;
            }
            let success = self.literal(site, "true".into());
            let capture = self.push(
                site,
                Type::Bool,
                E::Block {
                    statements: stores,
                    tail: Some(success),
                },
                None,
            );
            *test = self.bool_binary(site, Op::And, *test, capture);
        }
        let selected = self.pattern_tests(Op::Or, tests);
        self.push(
            at,
            Type::Bool,
            E::Block {
                statements: declarations,
                tail: Some(selected),
            },
            None,
        )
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
        self.bool_binary(self.nodes[left].span, op, left, right)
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
