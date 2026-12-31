//! Array patterns test a saved reference before reading its length or slots.
//! The same short-circuit tests serve guards, conditional bindings and match arms.
use folio_hir::{ConstantValue, StmtId, UnaryOperator};

use super::{
    BTreeMap, Binder, Block, DeclarationFact, E, ExprId, Local, NameRef, Op, Place, SourceSpan,
    Statement, Symbol, Type, ast, base, constants, control::Condition, display,
    matching::pattern_value, nullable,
};

pub(super) type Bindings<'a> = Vec<(&'a ast::Name, ExprId)>;

/// Coverage depends on the length and constrained slots, never on capture names.
/// A suffix constraint addresses a slot relative to the end of the array.
#[derive(PartialEq, Eq)]
pub(super) struct ArrayShape {
    count: usize,
    exact: bool,
    constraints: Vec<(Slot, ConstantValue)>,
}

impl ArrayShape {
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

/// Exact single-constant arms are common for one-choice menus. Start sharing
/// only when there are two or more such tests for this saved subject.
#[derive(Default)]
pub(super) struct SharedChoice {
    saved: Option<(ExprId, ExprId)>,
}

impl SharedChoice {
    pub(super) fn for_match(arms: &[ast::MatchArm]) -> Option<Self> {
        arms.iter().flat_map(|arm| &arm.patterns)
            .filter(|pattern| matches!(pattern, ast::MatchPattern::Array(array) if choice(array).is_some()))
            .nth(1)
            .map(|_| Self::default())
    }
}

fn choice(pattern: &ast::ArrayPattern) -> Option<&ast::Expr> {
    match pattern.slots.as_slice() {
        [ast::ArraySlot::Constant(expr)] if pattern.rest.is_none() => Some(expr),
        _ => None,
    }
}

pub(super) struct ArrayTest<'a> {
    pub(super) test: ExprId,
    pub(super) bindings: Bindings<'a>,
    pub(super) shape: Option<ArrayShape>,
}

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
            let test = self.pattern_binary(at, Op::And, bounds, equal);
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
            let test = self.pattern_binary(at, Op::And, left, right);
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
        let test = self.pattern_binary(at, compare, length, limit);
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
            .rposition(|slot| matches!(slot, ast::ArraySlot::Constant(_)));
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
                ast::ArraySlot::Constant(expr) => {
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
        let before = self.facts.diagnostics.len();
        let Some(folded) = self.local_constant(expr) else {
            if before == self.facts.diagnostics.len() {
                self.facts.error(
                    at,
                    "reed.constant-required",
                    "an array pattern tests a compile-time constant",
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
                .push((index, pattern_value(constant, &ty)));
        }
        let expected = self.push(at, ty, E::Literal(value), None);
        self.pattern_binary(at, Op::Equal, slot, expected)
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
