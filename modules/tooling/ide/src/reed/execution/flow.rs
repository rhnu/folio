//! Track the kinds of shared storage reachable after a suspension. A local
//! copy of a value is independent of subsequent reads of the original field.
use folio_analysis::AnalysisCancelled;
use folio_hir::{MemberNamespace, Symbol};
use folio_mir::{Body, Dispatch, Op, Operand, Place, Rvalue, Storage, Terminator};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Shared {
    field: bool,
    property: bool,
    other: bool,
}

impl Shared {
    pub(super) fn describe(self) -> Option<String> {
        let mut kinds = Vec::new();
        if self.field {
            kinds.push("instance fields");
        }
        if self.property {
            kinds.push("properties on this instance");
        }
        if self.other {
            kinds.push("properties on other objects");
        }
        if kinds.is_empty() {
            return None;
        }
        Some(format!(
            "Execution can resume with changed {}. Locals keep their captured values. Recheck shared state before relying on it.",
            kinds.join(" and ")
        ))
    }

    pub(super) fn merge(&mut self, other: Self) -> bool {
        let old = *self;
        self.field |= other.field;
        self.property |= other.property;
        self.other |= other.other;
        *self != old
    }

    fn storage(&mut self, slot: &Storage) {
        if let Storage::Field(symbol) = slot {
            if matches!(
                symbol.as_ref(),
                Symbol::Member {
                    namespace: MemberNamespace::Property,
                    ..
                }
            ) {
                self.property = true;
            } else {
                self.field = true;
            }
        }
    }

    fn operand(&mut self, operand: &Operand) {
        if let Operand::Storage(slot) = operand {
            self.storage(slot);
        }
    }

    fn place(&mut self, place: &Place) {
        match place {
            Place::Storage(slot) => self.storage(slot),
            Place::Property { receiver, .. } => {
                if matches!(receiver, Operand::SelfRef) {
                    self.property = true;
                } else {
                    self.other = true;
                    self.operand(receiver);
                }
            },
            Place::Element { array, index } => {
                self.operand(array);
                self.operand(index);
            },
        }
    }

    pub(super) fn visit(&mut self, op: &Op) {
        match op {
            Op::Store { place, value } => {
                self.place(place);
                self.operand(value);
            },
            Op::Compute { value, .. } => match value {
                Rvalue::Load(place) => self.place(place),
                Rvalue::Unary { operand, .. }
                | Rvalue::Cast { value: operand, .. }
                | Rvalue::ArrayLength(operand)
                | Rvalue::NewArray {
                    length: operand, ..
                } => self.operand(operand),
                Rvalue::Binary { left, right, .. } => {
                    self.operand(left);
                    self.operand(right);
                },
                Rvalue::Call {
                    dispatch,
                    arguments,
                    ..
                } => {
                    match dispatch {
                        Dispatch::Method { receiver } => self.operand(receiver),
                        Dispatch::ArrayFind { array, .. } => self.operand(array),
                        Dispatch::Global { .. } | Dispatch::Parent => {},
                    }
                    for arg in arguments {
                        self.operand(arg);
                    }
                },
            },
            Op::Declare(_) | Op::Rewrite(_) => {},
        }
    }
}

/// Propagate access categories backwards through branches and loop edges.
/// Each category can enter a block at most once. Keep the terminator in the
/// suffix so returning a field directly after a wait is visible too.
pub(super) fn suffixes(
    body: &Body,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Shared>, AnalysisCancelled> {
    let mut incoming = vec![Vec::new(); body.blocks.len()];
    let mut tails = vec![Shared::default(); body.blocks.len()];
    let mut pending = Vec::new();
    for (index, block) in body.blocks.iter().enumerate() {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        match &block.terminator {
            Terminator::Goto(next) => incoming[next.0].push(index),
            Terminator::Branch {
                condition,
                when_true,
                when_false,
            } => {
                tails[index].operand(condition);
                incoming[when_true.0].push(index);
                incoming[when_false.0].push(index);
            },
            Terminator::Return(value) => tails[index].operand(value),
            Terminator::Unreachable => {},
        }
        let mut accesses = tails[index];
        for instruction in &block.instructions {
            accesses.visit(&instruction.op);
        }
        if accesses != Shared::default() {
            pending.push((index, accesses));
        }
    }
    while let Some((block, accesses)) = pending.pop() {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        for &parent in &incoming[block] {
            if tails[parent].merge(accesses) {
                pending.push((parent, accesses));
            }
        }
    }
    Ok(tails)
}
