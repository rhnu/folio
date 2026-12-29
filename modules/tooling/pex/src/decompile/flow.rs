//! Build a graph before looking for source constructs. CK and Folio use
//! different physical block orders, including joins before their own arms.
use std::mem;

use folio_format_pex::{PexOpcode as Op, PexValue};

use super::{
    MemberOutput,
    expr::{Action, Expr, Statement},
    symbols::{Frame, is_void},
};

mod fold;
mod structure;

type BlockId = usize;

#[derive(Debug, Default, Clone, Copy)]
enum Edge {
    #[default]
    End,
    Return,
    Next(BlockId),
    Test {
        yes: BlockId,
        no: BlockId,
    },
}

impl Edge {
    fn successors(self) -> [Option<BlockId>; 2] {
        match self {
            Self::Test { yes, no } if yes != no => [Some(yes), Some(no)],
            Self::Test { yes, .. } | Self::Next(yes) => [Some(yes), None],
            Self::End | Self::Return => [None, None],
        }
    }

    fn redirect(&mut self, to: &[BlockId]) {
        match self {
            Self::Test { yes, no } => {
                *yes = to[*yes];
                *no = to[*no];
            },
            Self::Next(next) => *next = to[*next],
            Self::End | Self::Return => {},
        }
    }
}

#[derive(Debug, Default)]
struct Block {
    start: usize,
    statements: Vec<Statement>,
    edge: Edge,
}

#[derive(Debug)]
struct Graph {
    entry: BlockId,
    blocks: Vec<Block>,
}

struct Topology {
    /// Reverse postorder, from reachable blocks only.
    order: Vec<BlockId>,
    incoming: Vec<Vec<BlockId>>,
    /// Sources of edges to active ancestors during depth-first traversal.
    latches: Vec<Vec<BlockId>>,
}

impl Graph {
    fn build(frame: &Frame<'_>) -> Result<Self, String> {
        let code = &frame.function.instructions;
        // The address immediately following the last instruction is a valid
        // implicit return, including in a completely empty event.
        let mut split = vec![false; code.len() + 1];
        split[0] = true;
        split[code.len()] = true;
        let mut destinations = vec![0; code.len()];
        for (pc, instruction) in code.iter().enumerate() {
            let op = instruction.opcode;
            if instruction.arguments.len() != op.fixed_arg_count()
                || (!op.has_variadic_arguments() && !instruction.variadic_arguments.is_empty())
            {
                return Err(format!(
                    "instruction {pc}: invalid {} operand count",
                    op.name()
                ));
            }
            if op.is_branch() {
                let Some(&PexValue::Integer(offset)) = instruction.arguments.last() else {
                    return Err(format!("instruction {pc}: expected integer branch offset"));
                };
                let Some(target) = instruction
                    .branch_target(pc)
                    .filter(|&target| target <= code.len())
                else {
                    return Err(format!(
                        "instruction {pc}: branch offset {offset} leaves the function"
                    ));
                };
                split[target] = true;
                split[pc + 1] = true;
                destinations[pc] = target;
            } else if op == Op::Return {
                split[pc + 1] = true;
            }
        }
        let mut leaders = Vec::new();
        let mut ids = vec![0; split.len()];
        for (pc, &is_start) in split.iter().enumerate() {
            if is_start {
                ids[pc] = leaders.len();
                leaders.push(pc);
            }
        }
        let mut blocks = Vec::with_capacity(leaders.len());
        for pair in leaders.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let mut block = Block {
                start,
                statements: Vec::new(),
                edge: Edge::Next(ids[end]),
            };
            for pc in start..end {
                let instruction = &code[pc];
                if !matches!(instruction.opcode, Op::Nop | Op::Jmp) {
                    let action = frame.lift(instruction).map_err(|error| {
                        format!("instruction {pc} ({}): {error}", instruction.opcode.name())
                    })?;
                    block.statements.push(Statement::new(pc, action));
                }
                match instruction.opcode {
                    Op::Jmp => block.edge = Edge::Next(ids[destinations[pc]]),
                    Op::JmpF => {
                        block.edge = Edge::Test {
                            yes: ids[end],
                            no: ids[destinations[pc]],
                        }
                    },
                    Op::JmpT => {
                        block.edge = Edge::Test {
                            yes: ids[destinations[pc]],
                            no: ids[end],
                        }
                    },
                    Op::Return => block.edge = Edge::Return,
                    _ => {},
                }
            }
            blocks.push(block);
        }
        blocks.push(Block {
            start: code.len(),
            ..Block::default()
        });
        Ok(Self { entry: 0, blocks })
    }

    fn topology(&self) -> Topology {
        let count = self.blocks.len();
        let mut incoming = vec![Vec::new(); count];
        let mut latches = vec![Vec::new(); count];
        let mut order = Vec::with_capacity(count);
        let mut colors = vec![0u8; count];
        // Use an explicit stack so adversarial chains of jumps are bounded by
        // the instruction table instead of the process stack.
        let mut stack = vec![(None, self.entry)];
        while let Some((from, id)) = stack.pop() {
            if let Some(previous) = from {
                incoming[id].push(previous);
            }
            if colors[id] == 1 && from.is_none() {
                colors[id] = 2;
                order.push(id);
            } else if colors[id] == 1 {
                if let Some(previous) = from {
                    latches[id].push(previous);
                }
            } else if colors[id] == 0 {
                colors[id] = 1;
                stack.push((None, id));
                for next in self.blocks[id].edge.successors().into_iter().flatten() {
                    stack.push((Some(id), next));
                }
            }
        }
        order.reverse();
        Topology {
            order,
            incoming,
            latches,
        }
    }

    /// Remove jump-only indirections, including two-way branches whose second
    /// target is reached via a separately emitted JMP.
    fn skip_forwarders(&mut self) {
        let count = self.blocks.len();
        let mut targets = vec![usize::MAX; count];
        let mut path = Vec::new();
        for start in 0..count {
            let mut at = start;
            while targets[at] == usize::MAX {
                targets[at] = at;
                match &self.blocks[at] {
                    Block {
                        statements,
                        edge: Edge::Next(next),
                        ..
                    } if statements.is_empty() => {
                        path.push(at);
                        at = *next;
                    },
                    _ => break,
                }
            }
            let destination = targets[at];
            for node in path.drain(..) {
                targets[node] = destination;
            }
        }
        for block in &mut self.blocks {
            block.edge.redirect(&targets);
        }
        self.entry = targets[self.entry];
    }

    fn combine_linear(&mut self, topology: &Topology) {
        for &id in &topology.order {
            while let Edge::Next(next) = self.blocks[id].edge {
                if next == self.entry || next == id || topology.incoming[next].len() != 1 {
                    break;
                }
                let block = mem::take(&mut self.blocks[next]);
                self.blocks[id].statements.extend(block.statements);
                self.blocks[id].edge = block.edge;
            }
        }
    }

    fn simplify(&mut self, frame: &Frame<'_>) -> Topology {
        self.skip_forwarders();
        loop {
            self.combine_linear(&self.topology());
            let topology = self.topology();
            self.fold_temporaries(frame, &topology);
            if !self.fold_conditions(frame, &topology) {
                return topology;
            }
        }
    }
}

/// Generate into an isolated buffer. A control-flow failure never leaves a
/// half-written function declaration or a successful-looking empty body.
pub(super) struct Body {
    lines: Vec<Line>,
    uncovered: Vec<usize>,
    unreachable: Vec<usize>,
    typed_fallthrough: bool,
}

struct Line {
    indent: usize,
    text: String,
    pcs: Vec<usize>,
}

impl Body {
    pub(super) fn recover(frame: &mut Frame<'_>) -> Result<Self, String> {
        let mut graph = Graph::build(frame)?;
        let topology = graph.simplify(frame);
        let returns_value = !is_void(frame.context.text(frame.function.return_type_name)?);
        let mut used = vec![false; frame.slots.len()];
        let mut covered = vec![false; frame.function.instructions.len()];
        let mut typed_fallthrough = false;
        for &id in &topology.order {
            let block = &graph.blocks[id];
            if returns_value && matches!(block.edge, Edge::End) {
                // CK accepts paths that reach the end of a typed function.
                // Preserve the omission instead of fabricating a return value.
                typed_fallthrough = true;
            }
            for stmt in &block.statements {
                if let Some(slot) = stmt.action.destination() {
                    used[slot] = true;
                }
                stmt.action.visit_inputs(&mut |slot| used[slot] = true);
                for &pc in &stmt.pcs {
                    covered[pc] = true;
                }
            }
        }
        let mut body = Self {
            lines: Vec::new(),
            uncovered: Vec::new(),
            unreachable: Vec::new(),
            typed_fallthrough,
        };
        for (pc, instruction) in frame.function.instructions.iter().enumerate() {
            if !covered[pc] {
                if matches!(instruction.opcode, Op::Nop | Op::Jmp) {
                    body.uncovered.push(pc);
                } else {
                    body.unreachable.push(pc);
                }
            }
        }
        for (id, slot) in frame
            .slots
            .iter()
            .enumerate()
            .skip(frame.function.parameters.len())
        {
            if used[id] && !is_void(&slot.ty) {
                body.line(0, format!("{} {}", slot.ty, slot.name), Vec::new());
            }
        }
        let nodes = structure::recover(&mut graph, &topology, returns_value)?;
        body.render(frame, &nodes, 0);
        Ok(body)
    }

    fn line(&mut self, indent: usize, text: String, pcs: Vec<usize>) {
        self.lines.push(Line { indent, text, pcs });
    }

    pub(super) fn write(self, out: &mut MemberOutput<'_>, indent: usize) {
        if self.typed_fallthrough {
            out.output.warning(format!("{}: preserved fallthrough in a typed function. Some compilers require an explicit return.", out.member));
        }
        for line in self.lines {
            out.emit(indent + line.indent, &line.text, &line.pcs);
        }
        if !self.unreachable.is_empty() {
            let count = self.unreachable.len();
            out.output.warning(format!(
                "{}: {count} unreachable instructions retained as comments",
                out.member
            ));
            out.output.line(indent, "; Unreachable instructions");
            out.assembly(indent, self.unreachable);
        }
        if out.output.annotate && !self.uncovered.is_empty() {
            out.output
                .line(indent, "; Control-flow and padding instructions");
            out.assembly(indent, self.uncovered);
        }
    }
}
