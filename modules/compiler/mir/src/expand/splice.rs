//! Replace a call with the callee's graph. Its parameters and frame become
//! new caller locals, and every return transfers to a common continuation.
use super::Calls;
use crate::{
    BasicBlock, BlockId, Body, Dispatch, Error, Expansion, ExpansionId, Instruction, Local,
    LocalId, Op, Operand, Place, Rvalue, Storage, Terminator, issue,
};
use folio_hir::{MemberId, Script, Type};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn expand(
    caller: &mut Body,
    source: &Script,
    bodies: &BTreeMap<MemberId, Body>,
    calls: &Calls<'_>,
    selected: &BTreeSet<MemberId>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Error> {
    if selected.is_empty() {
        return Ok(());
    }
    // New blocks are pre-expanded templates, never candidates in this pass.
    for index in 0..caller.blocks.len() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let block = &mut caller.blocks[index];
        if !block.instructions.iter().any(|item| {
            calls
                .local(&item.op)
                .is_some_and(|id| selected.contains(&id))
        }) {
            continue;
        }
        let items = std::mem::take(&mut block.instructions);
        let end = std::mem::replace(&mut block.terminator, Terminator::Unreachable);
        let end_at = block.source;
        let end_origin = block.expansion;
        let mut current = BlockId(index);
        for item in items {
            let Some(id) = calls.local(&item.op).filter(|id| selected.contains(id)) else {
                caller.blocks[current.0].instructions.push(item);
                continue;
            };
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let body = &bodies[&id];
            let Op::Compute {
                dest,
                value: Rvalue::Call { arguments, .. },
            } = item.op
            else {
                unreachable!("only call operations can have a selected callee")
            };
            let member = &source.members[id.0];
            if arguments.len() != member.parameters.len() {
                return Err(Error::Rejected(vec![issue(
                    "lowering.inline-arity",
                    "argument count does not match the inline declaration",
                    item.source,
                )]));
            }
            let expansion = ExpansionId(caller.expansions.len());
            caller.expansions.push(Expansion {
                member: id,
                call_site: item.source,
                parent: item.expansion,
            });
            let frame = Frame {
                params: caller.locals.len(),
                locals: caller.locals.len() + arguments.len(),
                start: caller.blocks.len(),
                expansion,
            };
            let mut prefix = Vec::new();
            for (arg, param) in arguments.into_iter().zip(&member.parameters) {
                // Caller computation is complete. Copy even mutable parameters
                // so assignments in a callee cannot escape through an argument.
                let slot = LocalId(caller.locals.len());
                caller.locals.push(Local {
                    name: None,
                    ty: param.ty.clone(),
                    span: param.span,
                    needs_default: false,
                });
                prefix.push(store(slot, arg, item.source, Some(expansion)));
            }
            for local in &body.locals {
                if local.needs_default {
                    prefix.push(store(
                        LocalId(caller.locals.len()),
                        Operand::Default(local.ty.clone()),
                        local.span,
                        Some(expansion),
                    ));
                }
                // Already given an explicit per-invocation default above.
                caller.locals.push(Local {
                    needs_default: false,
                    ..local.clone()
                });
            }
            caller
                .expansions
                .extend(body.expansions.iter().map(|origin| Expansion {
                    parent: Some(frame.origin(origin.parent)),
                    ..origin.clone()
                }));
            let block = &mut caller.blocks[current.0];
            block.instructions.extend(prefix);
            block.terminator = Terminator::Goto(BlockId(frame.start));
            block.source = item.source;
            block.expansion = item.expansion;
            let join = BlockId(frame.start + body.blocks.len());
            for template in &body.blocks {
                let mut block = template.clone();
                for instruction in &mut block.instructions {
                    frame.operation(&mut instruction.op);
                    instruction.expansion = Some(frame.origin(instruction.expansion));
                }
                block.expansion = Some(frame.origin(block.expansion));
                match &mut block.terminator {
                    Terminator::Return(value) => {
                        if member.ty != Type::Void {
                            frame.operand(value);
                            block.instructions.push(store(
                                dest,
                                std::mem::replace(value, Operand::Unit),
                                block.source,
                                block.expansion,
                            ));
                        }
                        block.terminator = Terminator::Goto(join);
                    }
                    Terminator::Branch {
                        condition,
                        when_true,
                        when_false,
                    } => {
                        frame.operand(condition);
                        when_true.0 += frame.start;
                        when_false.0 += frame.start;
                    }
                    Terminator::Goto(target) => target.0 += frame.start,
                    Terminator::Unreachable => {}
                }
                caller.blocks.push(block);
            }
            caller.blocks.push(BasicBlock {
                instructions: Vec::new(),
                terminator: Terminator::Unreachable,
                source: item.source,
                expansion: item.expansion,
            });
            current = join;
        }
        let block = &mut caller.blocks[current.0];
        block.terminator = end;
        block.source = end_at;
        block.expansion = end_origin;
    }
    Ok(())
}

fn store(
    slot: LocalId,
    value: Operand,
    source: folio_source::SourceSpan,
    expansion: Option<ExpansionId>,
) -> Instruction {
    Instruction {
        op: Op::Store {
            place: Place::Storage(Storage::Local(slot)),
            value,
        },
        source,
        expansion,
    }
}

struct Frame {
    params: usize,
    locals: usize,
    start: usize,
    expansion: ExpansionId,
}

impl Frame {
    fn origin(&self, id: Option<ExpansionId>) -> ExpansionId {
        id.map_or(self.expansion, |id| {
            ExpansionId(self.expansion.0 + 1 + id.0)
        })
    }

    fn storage(&self, slot: &mut Storage) {
        match slot {
            Storage::Parameter(index) => *slot = Storage::Local(LocalId(self.params + *index)),
            Storage::Local(id) => id.0 += self.locals,
            Storage::Field(_) => {}
        }
    }

    fn operand(&self, value: &mut Operand) {
        if let Operand::Storage(storage) = value {
            self.storage(storage);
        }
    }

    fn place(&self, place: &mut Place) {
        match place {
            Place::Storage(storage) => self.storage(storage),
            Place::Property { receiver, .. } => self.operand(receiver),
            Place::Element { array, index } => {
                self.operand(array);
                self.operand(index);
            }
        }
    }

    fn operation(&self, op: &mut Op) {
        match op {
            Op::Declare(slot) => slot.0 += self.locals,
            Op::Store { place, value } => {
                self.place(place);
                self.operand(value);
            }
            Op::Compute { dest, value } => {
                dest.0 += self.locals;
                match value {
                    Rvalue::Unary { operand, .. }
                    | Rvalue::Cast { value: operand, .. }
                    | Rvalue::NewArray { length: operand, .. }
                    | Rvalue::ArrayLength(operand) => self.operand(operand),
                    Rvalue::Load(place) => self.place(place),
                    Rvalue::Binary { left, right, .. } => {
                        self.operand(left);
                        self.operand(right);
                    }
                    Rvalue::Call {
                        dispatch,
                        arguments,
                        ..
                    } => {
                        match dispatch {
                            Dispatch::Method { receiver } => self.operand(receiver),
                            Dispatch::ArrayFind { array, .. } => self.operand(array),
                            Dispatch::Parent | Dispatch::Global { .. } => {}
                        }
                        for argument in arguments {
                            self.operand(argument);
                        }
                    }
                }
            }
            Op::Rewrite(_) => {}
        }
    }
}
