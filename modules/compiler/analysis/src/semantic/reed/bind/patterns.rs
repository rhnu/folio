//! Array patterns test a saved reference before reading its length or slots.
//! The same short-circuit tests serve guards, conditional bindings and match arms.
use folio_hir::StmtId;

use super::{
    BTreeMap, Binder, Block, DeclarationFact, E, ExprId, Local, NameRef, Op, Place, SourceSpan,
    Statement, Symbol, TextRange, Type, ast, base, check_type, constants,
    control::Condition,
    display,
    matching::{Pattern, pattern_value},
    nullable,
};

pub(super) type Bindings<'a> = Vec<(&'a ast::Name, ExprId)>;

/// A later initializer that always leaves the function or loop is reached
/// only when all preceding tests succeeded.
pub(super) enum Success<'a> {
    Bind(Bindings<'a>),
    Exit(ExprId),
}

/// Coverage depends on the length and constrained slots, never on capture names.
/// A suffix constraint addresses a slot relative to the end of the array.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ArrayShape {
    count: usize,
    exact: bool,
    constraints: Vec<(Slot, Pattern)>,
}

impl ArrayShape {
    pub(super) fn constrained(&self) -> bool { !self.constraints.is_empty() }

    pub(super) fn depends_on(&self, local: SourceSpan) -> bool {
        self.constraints
            .iter()
            .any(|(_, value)| *value == Pattern::Frame(local))
    }

    pub(super) fn all_present(&self) -> bool { !self.exact && self.count == 0 }

    /// For an exact later length a suffix has a known absolute position.
    /// With two open lengths, only constraints from the same end imply one another.
    pub(super) fn covers(&self, later: &Self) -> bool {
        if self.count > later.count || (self.exact && (!later.exact || self.count != later.count)) {
            return false;
        }
        self.constraints.iter().all(|&(slot, ref expected)| {
            let index = match slot {
                Slot::FromEnd(n) if later.exact => Slot::FromStart(later.count - n),
                other => other,
            };
            later
                .constraints
                .iter()
                .any(|(at, value)| *at == index && value == expected)
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    FromStart(usize),
    FromEnd(usize),
}

/// Exact single-value arms are common for one-choice menus. Start sharing
/// only when there are two or more such tests for this saved subject.
#[derive(Default)]
pub(super) struct SharedChoice {
    saved: Option<(ExprId, ExprId)>,
}

impl SharedChoice {
    pub(super) fn for_match(arms: &[ast::MatchArm]) -> Option<Self> {
        // A guard can reject the arm after an earlier alternative bypassed
        // the slot store. The next arm must then check and read its own slot.
        if arms.iter().any(|arm| arm.guard.is_some()) {
            return None;
        }
        arms.iter().flat_map(|arm| &arm.patterns)
            .filter(|pattern| matches!(pattern, ast::MatchPattern::Array(array) if choice(array).is_some()))
            .nth(1)
            .map(|_| Self::default())
    }
}

fn choice(pattern: &ast::ArrayPattern) -> Option<&ast::Expr> {
    match pattern.slots.as_slice() {
        [ast::ArraySlot::Value(expr)] if pattern.rest.is_none() => Some(expr),
        _ => None,
    }
}

pub(super) struct ArrayTest<'a> {
    pub(super) test: ExprId,
    pub(super) bindings: Bindings<'a>,
    pub(super) shape: Option<ArrayShape>,
}

impl Binder<'_> {
    /// An earlier capture initializes on the true edge of its own test, before
    /// the next initializer can read or mutate the source. Only the last set of
    /// captures can wait until entry to the success block.
    pub(super) fn clause_tests<'a>(
        &mut self,
        clauses: &'a [ast::ConditionClause],
        success: TextRange,
    ) -> (Condition, Success<'a>) {
        let (first, rest) = clauses
            .split_first()
            .expect("a condition has a first clause");
        let (mut result, mut captures) = self.clause_test(first);
        if rest.is_empty() || self.exits(result.value) {
            return (result, Success::Bind(captures));
        }
        let mut tests = vec![result.value];
        let mut following = TextRange {
            start: first.value.range.end,
            end: rest.last().unwrap_or(first).value.range.end,
        };
        let mut exit = None;
        let mut seen = BTreeMap::new();
        for clause in rest {
            if self.stopped() {
                break;
            }
            self.flow = result.yes;
            let pending = self.bind_prefix(&captures, following, success, &mut seen);
            following.start = clause.value.range.end;
            let (next, bindings) = self.clause_test(clause);
            captures = bindings;
            result.yes = next.yes;
            let mut test = next.value;
            if !pending.is_empty() {
                test = self.push(
                    self.nodes[test].span,
                    self.ty(test),
                    E::Block {
                        statements: pending,
                        tail: Some(test),
                    },
                    None,
                );
            }
            if self.exits(test) {
                exit = Some(test);
                break;
            }
            tests.push(test);
            // The shared failure arm can rely only on facts proved at every
            // possible mismatch. Later initializers may have been skipped.
            result.no.intersect(&next.no);
            for (name, _) in &captures {
                if let Some(&earlier) = seen.get(name.text.as_str()) {
                    self.facts.conflict(
                        self.at(name.range),
                        "reed.duplicate-pattern-binding",
                        "conditional bindings need distinct names",
                        Some(earlier),
                    );
                }
            }
        }
        result.value = self.pattern_tests(Op::And, &tests);
        (result, exit.map_or(Success::Bind(captures), Success::Exit))
    }

    /// Earlier names have two visible regions. In a let statement the shared
    /// failure block lies between them and must not offer these completions.
    fn bind_prefix<'a>(
        &mut self,
        captures: &[(&'a ast::Name, ExprId)],
        following: TextRange,
        success: TextRange,
        seen: &mut BTreeMap<&'a str, SourceSpan>,
    ) -> Block {
        let mut pending = Block::new();
        let start = self.scoped_locals.len();
        for &(name, value) in captures {
            seen.insert(&name.text, self.at(name.range));
            self.bind_value(name, value, following.start, &mut pending);
        }
        let split = self.scoped_locals.len();
        self.scoped_locals.extend_from_within(start..);
        for local in &mut self.scoped_locals[start..split] {
            local.scope = following;
        }
        for local in &mut self.scoped_locals[split..] {
            local.scope = success;
        }
        pending
    }

    fn clause_test<'a>(&mut self, clause: &'a ast::ConditionClause) -> (Condition, Bindings<'a>) {
        let Some(pattern) = &clause.pattern else {
            return (self.condition(&clause.value), Vec::new());
        };
        let (value, bindings) = match pattern {
            ast::Pattern::Name { name, ty } => {
                let declared = ty
                    .as_ref()
                    .map(|t| check_type(self.world, self.scope, self.file, t, &mut self.facts));
                let value = self.expr_expected(&clause.value, declared.as_ref());
                if self.exits(value) {
                    (value, Vec::new())
                } else if let Some((store, test, present)) = self.snapshot(value) {
                    if let Some(ty) = declared {
                        self.coerce(present, base(&ty));
                    }
                    (self.saved_test(store, test), vec![(name, present)])
                } else {
                    (value, vec![(name, self.missing(self.at(name.range)))])
                }
            },
            ast::Pattern::Array(pattern) => {
                let value = self.expr(&clause.value);
                self.array_pattern(pattern, value)
            },
        };
        (
            Condition {
                value,
                yes: self.flow.clone(),
                no: self.flow.clone(),
            },
            bindings,
        )
    }

    pub(super) fn guard(
        &mut self,
        statement: &ast::Stmt,
        clauses: &[ast::ConditionClause],
        otherwise: &ast::Block,
        statements: &mut Block,
    ) -> bool {
        let at = self.at(statement.range);
        let outer = (clauses.len() > 1 && clauses.iter().any(|clause| clause.pattern.is_some()))
            .then(|| self.locals.clone());
        let continuation = TextRange {
            start: at.range.end,
            end: self.block_end,
        };
        let (test, passed) = self.clause_tests(clauses, continuation);
        let success = outer.map(|locals| std::mem::replace(&mut self.locals, locals));
        self.flow = test.no;
        let failure = self.block(otherwise);
        self.flow = test.yes;
        if let Some(locals) = success {
            self.locals = locals;
        }
        if !self.exits(failure) {
            let (code, message) = if matches!(statement.kind, ast::StmtKind::Guard { .. }) {
                (
                    "reed.guard-exit",
                    "the else block of guard must exit on every path",
                )
            } else {
                (
                    "reed.let-else-exit",
                    "the else block of let must exit on every path",
                )
            };
            self.facts.error(self.at(otherwise.range), code, message);
        }
        if self.exits(test.value) {
            statements.push(self.nodes.push_stmt(Statement::Expression(test.value)));
            return true;
        }
        let then_branch = match passed {
            Success::Bind(captures) => {
                let mut body = Block::new();
                for (name, value) in captures {
                    self.bind_value(name, value, at.range.end, &mut body);
                }
                self.push(
                    at,
                    Type::Void,
                    E::Block {
                        statements: body,
                        tail: None,
                    },
                    None,
                )
            },
            Success::Exit(exit) => exit,
        };
        let guard = self.push(
            at,
            self.ty(then_branch),
            E::If {
                condition: test.value,
                then_branch,
                else_if: Vec::new(),
                else_branch: Some(failure),
            },
            None,
        );
        statements.push(self.nodes.push_stmt(Statement::Expression(guard)));
        self.exits(guard)
    }

    fn array_pattern<'a>(
        &mut self,
        pattern: &'a ast::ArrayPattern,
        value: ExprId,
    ) -> (ExprId, Bindings<'a>) {
        if self.exits(value) {
            return (value, Vec::new());
        }
        // Use the same frame local as a scalar guard for a nullable source.
        let purpose = if matches!(self.nodes[value].ty, Type::Nullable(_)) {
            "guard"
        } else {
            "items"
        };
        let (store, saved) = self.save(value, purpose);
        let checked = self.array_test(pattern, saved, None);
        (self.saved_test(store, checked.test), checked.bindings)
    }

    pub(super) fn array_test<'a>(
        &mut self,
        pattern: &'a ast::ArrayPattern,
        saved: ExprId,
        shared: Option<&mut SharedChoice>,
    ) -> ArrayTest<'a> {
        let ty = self.ty(saved);
        if !matches!(base(&ty), Type::Array(_)) {
            if ty != Type::Error {
                self.facts.error(
                    self.at(pattern.range),
                    "reed.array-required",
                    format!("an array pattern requires an array, found {}", display(&ty)),
                );
            }
            let bindings = pattern
                .slots
                .iter()
                .filter_map(|slot| match slot {
                    ast::ArraySlot::Binding(name) => {
                        Some((name, self.missing(self.at(name.range))))
                    },
                    _ => None,
                })
                .collect();
            return ArrayTest {
                test: self.missing(self.at(pattern.range)),
                bindings,
                shape: None,
            };
        }
        let at = self.at(pattern.range);
        let mut shape = ArrayShape {
            count: pattern.slots.len(),
            exact: pattern.rest.is_none(),
            constraints: Vec::new(),
        };
        let shared = shared.zip(choice(pattern));
        if let Some((choice, expr)) = &shared
            && let Some((bounds, slot)) = choice.saved
        {
            let equal = self.slot_test(expr, slot, Slot::FromStart(0), &mut shape);
            let test = self.bool_binary(at, Op::And, bounds, equal);
            return ArrayTest {
                test,
                bindings: Vec::new(),
                shape: Some(shape),
            };
        }
        let mut tests = Vec::new();
        let array = if matches!(ty, Type::Nullable(_)) {
            let (present, array) = self.present_test(saved);
            tests.push(present);
            array
        } else {
            saved
        };
        if shape.all_present() {
            let test = tests
                .pop()
                .unwrap_or_else(|| self.literal(at, "true".into()));
            return ArrayTest {
                test,
                bindings: Vec::new(),
                shape: Some(shape),
            };
        }
        let (bounds, length) = self.array_bounds(pattern, array);
        tests.push(bounds);
        if let Some((shared, expr)) = shared {
            // The first reached choice initializes both locals. A false bounds
            // test skips the slot store and every later read of that slot.
            let check = self.pattern_tests(Op::And, &tests);
            let (check_store, bounds) = self.save(check, "one");
            let read = self.read_slot(self.at(expr.range), array, Slot::FromStart(0), length);
            let (slot_store, slot) = self.save(read, "choice");
            shared.saved = Some((bounds, slot));
            let equal = self.slot_test(expr, slot, Slot::FromStart(0), &mut shape);
            let left = self.saved_test(check_store, bounds);
            let right = self.saved_test(slot_store, equal);
            let test = self.bool_binary(at, Op::And, left, right);
            return ArrayTest {
                test,
                bindings: Vec::new(),
                shape: Some(shape),
            };
        }
        let bindings = self.array_slots(pattern, array, length, &mut shape, &mut tests);
        ArrayTest {
            test: self.pattern_tests(Op::And, &tests),
            bindings,
            shape: Some(shape),
        }
    }

    /// A suffix read needs the same length as the bounds test. Skipped slots
    /// count toward the required length but never need an index.
    fn array_bounds(&mut self, pattern: &ast::ArrayPattern, array: ExprId) -> (ExprId, ExprId) {
        let at = self.at(pattern.range);
        let count = pattern.slots.len();
        let prefix = pattern.rest.unwrap_or(count);
        let length = self.array_length(at, array);
        let needs_length = pattern.slots[prefix..]
            .iter()
            .any(|slot| !matches!(slot, ast::ArraySlot::Ignore(_)));
        let (store, length) = if needs_length {
            let (store, read) = self.save(length, "length");
            (Some(store), read)
        } else {
            (None, length)
        };
        let limit = self.literal(at, count.to_string().into());
        let compare = if pattern.rest.is_some() {
            Op::GreaterEqual
        } else {
            Op::Equal
        };
        let test = self.bool_binary(at, compare, length, limit);
        let bounds = store.map_or(test, |store| self.saved_test(store, test));
        (bounds, length)
    }

    fn array_slots<'a>(
        &mut self,
        pattern: &'a ast::ArrayPattern,
        array: ExprId,
        length: ExprId,
        shape: &mut ArrayShape,
        tests: &mut Vec<ExprId>,
    ) -> Bindings<'a> {
        let count = pattern.slots.len();
        let prefix = pattern.rest.unwrap_or(count);
        let last_test = pattern
            .slots
            .iter()
            .rposition(|slot| matches!(slot, ast::ArraySlot::Value(_)));
        let mut seen = BTreeMap::new();
        let mut bindings = Vec::new();
        let mut pending = Vec::new();
        for (i, slot) in pattern.slots.iter().enumerate() {
            if self.stopped() {
                break;
            }
            let index = if i < prefix {
                Slot::FromStart(i)
            } else {
                Slot::FromEnd(count - i)
            };
            match slot {
                ast::ArraySlot::Ignore(_) => {},
                ast::ArraySlot::Binding(name) => {
                    let at = self.at(name.range);
                    if let Some(earlier) = seen.insert(&name.text, at) {
                        self.facts.conflict(
                            at,
                            "reed.duplicate-pattern-binding",
                            "array bindings need distinct names",
                            Some(earlier),
                        );
                    }
                    let value = self.read_slot(at, array, index, length);
                    // Earlier bindings must be read before the next constraint.
                    // Later ones can initialize directly inside the success block.
                    let read = if last_test.is_some_and(|last| i < last) {
                        let (store, saved) = self.save(value, "capture");
                        pending.push(store);
                        saved
                    } else {
                        value
                    };
                    bindings.push((name, read));
                },
                ast::ArraySlot::Value(expr) => {
                    let at = self.at(expr.range);
                    let value = self.read_slot(at, array, index, length);
                    let equal = self.slot_test(expr, value, index, shape);
                    if pending.is_empty() {
                        tests.push(equal);
                    } else {
                        tests.push(self.push(
                            at,
                            Type::Bool,
                            E::Block {
                                statements: std::mem::take(&mut pending),
                                tail: Some(equal),
                            },
                            None,
                        ));
                    }
                },
            }
        }
        bindings
    }

    fn slot_test(
        &mut self,
        expr: &ast::Expr,
        slot: ExprId,
        index: Slot,
        shape: &mut ArrayShape,
    ) -> ExprId {
        let at = self.at(expr.range);
        let ty = self.ty(slot);
        // A bare identifier was parsed as a capture. A parenthesized name
        // refers to the frame before this pattern introduces any new names.
        if let ast::ExprKind::Name(name) = &expr.kind
            && let Some(local) = self.locals.get(&name.text)
            && local.constant.is_none()
        {
            shape
                .constraints
                .push((index, Pattern::Frame(local.declaration.span)));
            let expected = self.expr(expr);
            self.coerce(expected, &ty);
            return self.bool_binary(at, Op::Equal, slot, expected);
        }
        let before = self.facts.diagnostics.len();
        let Some(folded) = self.local_constant(expr) else {
            if before == self.facts.diagnostics.len() {
                self.facts.error(
                    at,
                    "reed.constant-required",
                    "an array pattern tests a constant or a parenthesized local value",
                );
            }
            return self.missing(at);
        };
        let Some(value) = constants::convert(self.world, folded, &ty, at, &mut self.facts) else {
            return self.missing(at);
        };
        if let Some(constant) = value.value() {
            shape
                .constraints
                .push((index, Pattern::Literal(pattern_value(constant, &ty))));
        }
        let expected = self.push(at, ty, E::Literal(value), None);
        self.bool_binary(at, Op::Equal, slot, expected)
    }

    fn read_slot(&mut self, at: SourceSpan, array: ExprId, index: Slot, length: ExprId) -> ExprId {
        let index = match index {
            Slot::FromStart(i) => self.literal(at, i.to_string().into()),
            Slot::FromEnd(distance) => {
                let offset = self.literal(at, distance.to_string().into());
                self.push(
                    at,
                    Type::Int,
                    E::Binary {
                        operator: Op::Subtract.at(at),
                        left: length,
                        right: offset,
                    },
                    None,
                )
            },
        };
        self.array_slot(at, array, index)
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
        let declaration = self.declare_capture(name, self.ty(value), start);
        body.push(self.nodes.push_stmt(Statement::Variable {
            declaration,
            value: Some(value),
        }));
    }

    pub(super) fn declare_capture(
        &mut self,
        name: &ast::Name,
        ty: Type,
        start: usize,
    ) -> DeclarationFact {
        let declaration = DeclarationFact {
            symbol: Symbol::Local {
                owner: Box::new(self.member.symbol.clone()),
                name: name.text.clone(),
                identity: name.range.start,
            },
            ty,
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
        declaration
    }
}
