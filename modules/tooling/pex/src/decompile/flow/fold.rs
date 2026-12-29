//! Fold only exact uses of frame temporaries. Never propagate field reads
//! through a call, move a computation into a conditional path, or duplicate it.
use std::{collections::HashMap, mem};

use super::{Action, BlockId, Edge, Expr, Frame, Graph, Statement, Topology};

impl Graph {
    pub(super) fn fold_temporaries(&mut self, frame: &Frame<'_>, topology: &Topology) {
        // An upward-exposed read can observe the last definition in a predecessor.
        // Preserve that final definition in *every* block until the control-flow
        // pass can account for the read. Earlier definitions are still foldable.
        let mut crossing = vec![false; frame.slots.len()];
        let mut defined = vec![usize::MAX; frame.slots.len()];
        for &block in &topology.order {
            for stmt in &self.blocks[block].statements {
                stmt.action.visit_inputs(&mut |id| {
                    if defined[id] != block {
                        crossing[id] = true;
                    }
                });
                if let Some(slot) = stmt.action.destination() {
                    defined[slot] = block;
                }
            }
        }
        let mut reads = HashMap::new();
        let mut candidates = Vec::new();
        for &block in &topology.order {
            let statements = &mut self.blocks[block].statements;
            if statements.is_empty() {
                continue;
            }
            reads.clear();
            candidates.clear();
            // CK often reuses the same temporary on both sides of an instruction.
            // Process the write before the reads in the backward scan.
            for statement in statements.iter().rev() {
                let uses = statement
                    .action
                    .destination()
                    .filter(|&slot| frame.slots[slot].temporary)
                    .map(|slot| {
                        reads
                            .insert(slot, 0u8)
                            .unwrap_or(if crossing[slot] { 2 } else { 0 })
                    });
                candidates.push(uses);
                statement.action.visit_inputs(&mut |slot| {
                    let count = reads
                        .entry(slot)
                        .or_insert(if crossing[slot] { 2 } else { 0 });
                    *count = count.saturating_add(1);
                });
            }
            let mut result = Vec::<(Statement, bool)>::new();
            for (mut stmt, &uses) in mem::take(statements)
                .into_iter()
                .zip(candidates.iter().rev())
            {
                // A call used only for its effects is a statement in PSC.
                // Drop the destination only after proving it has no reader.
                if uses == Some(0) {
                    stmt.action = match stmt.action {
                        Action::Assign(_, call @ Expr::Call(..)) => Action::Evaluate(call),
                        action => action,
                    };
                }
                while result.last().is_some_and(|(_, eligible)| *eligible) {
                    let (previous, _) = result.pop().expect("an eligible producer is present");
                    let Action::Assign(Expr::Slot(slot), value) = previous.action else {
                        unreachable!("only frame assignments are eligible");
                    };
                    let mut origins = previous.pcs;
                    if let Err(value) = stmt.action.fold(slot, value) {
                        let action = Action::Assign(Expr::Slot(slot), value);
                        result.push((
                            Statement {
                                action,
                                pcs: origins,
                            },
                            true,
                        ));
                        break;
                    }
                    origins.append(&mut stmt.pcs);
                    stmt.pcs = origins;
                }
                result.push((stmt, uses == Some(1)));
            }
            *statements = result.into_iter().map(|(statement, _)| statement).collect();
        }
    }

    /// A short-circuit right side has no other incoming path. It either
    /// updates the same boolean slot or branches directly to the common arm.
    pub(super) fn fold_conditions(&mut self, frame: &Frame<'_>, topology: &Topology) -> bool {
        let mut changed = false;
        for &id in topology.order.iter().rev() {
            let Edge::Test { yes, no } = self.blocks[id].edge else {
                continue;
            };
            if yes == no {
                continue;
            }
            for (rhs, shared, operator) in [(yes, no, "&&"), (no, yes, "||")] {
                if rhs == self.entry || rhs == id || topology.incoming[rhs].len() != 1 {
                    continue;
                }
                if self.merge_condition(frame, id, rhs, shared, operator) {
                    changed = true;
                    break;
                }
            }
        }
        changed
    }

    fn merge_condition(
        &mut self,
        frame: &Frame<'_>,
        id: BlockId,
        rhs: BlockId,
        shared: BlockId,
        operator: &'static str,
    ) -> bool {
        let Some(Statement {
            action: Action::Test(left),
            ..
        }) = self.blocks[id].statements.last()
        else {
            return false;
        };
        let [right] = self.blocks[rhs].statements.as_slice() else {
            return false;
        };
        let and = operator == "&&";
        let (edge, negate, depth) = match (&right.action, self.blocks[rhs].edge) {
            (Action::Assign(Expr::Slot(dest), value), Edge::Next(target))
                if target == shared
                    && Some(*dest) == left.slot()
                    && frame.slots[*dest].temporary
                    && frame.slots[*dest].ty.eq_ignore_ascii_case("Bool") =>
            {
                (Edge::Next(shared), false, value.height())
            },
            (Action::Test(test), Edge::Test { yes, no }) if (yes == shared) != (no == shared) => {
                let other = if yes == shared { no } else { yes };
                let edge = if and {
                    Edge::Test {
                        yes: other,
                        no: shared,
                    }
                } else {
                    Edge::Test {
                        yes: shared,
                        no: other,
                    }
                };
                (edge, (yes == shared) == and, test.height())
            },
            _ => return false,
        };
        if left.height().max(depth) >= 46 {
            return false;
        }
        let Statement {
            action: Action::Test(left),
            mut pcs,
        } = self.blocks[id].statements.pop().expect("checked test")
        else {
            unreachable!()
        };
        let mut right = self.blocks[rhs]
            .statements
            .pop()
            .expect("checked right side");
        pcs.append(&mut right.pcs);
        let action = match right.action {
            Action::Assign(dest, expr) => Action::Assign(dest, Expr::binary(operator, left, expr)),
            Action::Test(test) => {
                let expr = if negate {
                    Expr::Unary("!", Box::new(test))
                } else {
                    test
                };
                Action::Test(Expr::binary(operator, left, expr))
            },
            _ => unreachable!(),
        };
        self.blocks[id].statements.push(Statement { action, pcs });
        self.blocks[id].edge = edge;
        true
    }
}
