//! Reconstruct structured regions on the reachable graph, including early
//! returns. A return has no successor: it must not force a false join.
use std::mem;

use super::{Action, Block, BlockId, Body, Edge, Expr, Frame, Graph, Statement, Topology};

pub(super) enum Node {
    Statement(Statement),
    If {
        test: Statement,
        yes: Vec<Self>,
        no: Vec<Self>,
    },
    Loop {
        prefix: Vec<Self>,
        test: Option<Statement>,
        body: Vec<Self>,
    },
}

#[derive(Clone, Copy)]
enum Loop {
    Forever,
    Conditional {
        condition: BlockId,
        body: BlockId,
        exit: BlockId,
        invert: bool,
    },
}

struct Regions {
    joins: Vec<Option<BlockId>>,
    loops: Vec<Option<Loop>>,
}

impl Regions {
    fn discover(graph: &Graph, topology: &Topology) -> Result<Self, String> {
        let count = graph.blocks.len();
        let mut rank = vec![usize::MAX; count];
        let mut parent = vec![graph.entry; count];
        let mut joins = vec![None; count];
        let mut loops = vec![None; count];

        // Removing edges to active ancestors gives a DAG. Its dominator
        // tree can be built online. Two incoming paths rejoin immediately
        // below their nearest common dominator, regardless of byte order.
        for (index, &id) in topology.order.iter().enumerate() {
            rank[id] = index;
            if id == graph.entry {
                continue;
            }
            let mut predecessors = topology.incoming[id]
                .iter()
                .copied()
                .filter(|&p| rank[p] < index);
            let Some(mut common) = predecessors.next() else {
                return Err(format!(
                    "no forward predecessor at instruction {}",
                    graph.blocks[id].start
                ));
            };
            let mut merge = false;
            for other in predecessors {
                merge = true;
                common = common_dominator(common, other, &parent, &rank);
            }
            parent[id] = common;
            if merge && joins[common].replace(id).is_some() {
                return Err(format!(
                    "overlapping control-flow joins at instruction {}",
                    graph.blocks[common].start
                ));
            }
        }

        for &header in &topology.order {
            let latches = &topology.latches[header];
            if latches.is_empty() {
                continue;
            }
            // A final if/else can have one back edge per arm after jump
            // forwarding. Its common dominator lies on every path to a latch.
            let mut latch = latches[0];
            for &other in &latches[1..] {
                latch = common_dominator(latch, other, &parent, &rank);
            }
            // A genuine loop header dominates its latch. A conditional on
            // this path with exactly one arm reaching the latch is a loop
            // test. Prefer the one nearest the header over early returns.
            let mut selected = Loop::Forever;
            let mut child = header;
            let mut current = latch;
            loop {
                if let Edge::Test { yes, no } = graph.blocks[current].edge
                    && yes != no
                    && joins[current].is_none()
                    && (yes == child || no == child)
                {
                    let invert = no == child;
                    selected = Loop::Conditional {
                        condition: current,
                        body: child,
                        exit: if invert { yes } else { no },
                        invert,
                    };
                }
                if current == header {
                    break;
                }
                if current == graph.entry || rank[current] < rank[header] {
                    return Err(format!(
                        "loop has more than one entry at instruction {}",
                        graph.blocks[header].start
                    ));
                }
                child = current;
                current = parent[current];
            }
            loops[header] = Some(selected);
        }
        Ok(Self { joins, loops })
    }
}

fn common_dominator(
    mut left: BlockId,
    mut right: BlockId,
    parent: &[BlockId],
    rank: &[usize],
) -> BlockId {
    while left != right {
        if rank[left] > rank[right] {
            left = parent[left];
        } else {
            right = parent[right];
        }
    }
    left
}

pub(super) fn recover(
    graph: &mut Graph,
    topology: &Topology,
    returns_value: bool,
) -> Result<Vec<Node>, String> {
    let regions = Regions::discover(graph, topology)?;
    let entry = graph.entry;
    let mut visitor = Visitor {
        regions,
        visited: vec![false; graph.blocks.len()],
        graph,
        returns_value,
    };
    let result = visitor.path(entry, None, 0, false)?;
    if let Some(&missed) = topology.order.iter().find(|&&id| !visitor.visited[id]) {
        return Err(format!(
            "unstructured path at instruction {}",
            visitor.graph.blocks[missed].start
        ));
    }
    Ok(result)
}

struct Visitor<'a> {
    regions: Regions,
    visited: Vec<bool>,
    graph: &'a mut Graph,
    returns_value: bool,
}

fn negate(test: &mut Statement) {
    if let Action::Test(expr) = &mut test.action {
        let value = mem::replace(expr, Expr::Literal(String::new()));
        *expr = match value {
            Expr::Unary("!", inner) => *inner,
            value => Expr::Unary("!", Box::new(value)),
        };
    }
}

fn consume(block: &mut Block, nodes: &mut Vec<Node>) -> Result<Option<Statement>, String> {
    let test = if matches!(block.edge, Edge::Test { .. }) {
        match block.statements.pop() {
            Some(test) if matches!(test.action, Action::Test(_)) => Some(test),
            _ => return Err(format!("missing test at instruction {}", block.start)),
        }
    } else {
        None
    };
    nodes.extend(block.statements.drain(..).map(Node::Statement));
    Ok(test)
}

impl Visitor<'_> {
    fn take(&mut self, id: BlockId) -> Result<Block, String> {
        let block = &mut self.graph.blocks[id];
        if mem::replace(&mut self.visited[id], true) {
            return Err(format!(
                "control flow re-enters instruction {}",
                block.start
            ));
        }
        let start = block.start;
        Ok(mem::replace(
            block,
            Block {
                start,
                ..Block::default()
            },
        ))
    }

    fn loop_region(
        &mut self,
        at: BlockId,
        shape: Loop,
        depth: usize,
    ) -> Result<(Node, Option<BlockId>), String> {
        match shape {
            Loop::Forever => {
                let body = self.path(at, Some(at), depth, true)?;
                let node = Node::Loop {
                    prefix: Vec::new(),
                    test: None,
                    body,
                };
                Ok((node, None))
            },
            Loop::Conditional {
                condition,
                body,
                exit,
                invert,
            } => {
                let mut prefix = self.path(at, Some(condition), depth, false)?;
                let mut block = self.take(condition)?;
                let mut test = consume(&mut block, &mut prefix)?
                    .ok_or_else(|| format!("missing loop test at instruction {}", block.start))?;
                if invert {
                    negate(&mut test);
                }
                let body = self.path(body, Some(at), depth, false)?;
                let node = Node::Loop {
                    prefix,
                    test: Some(test),
                    body,
                };
                Ok((node, Some(exit)))
            },
        }
    }

    fn path(
        &mut self,
        mut at: BlockId,
        stop: Option<BlockId>,
        depth: usize,
        mut enter: bool,
    ) -> Result<Vec<Node>, String> {
        // Reject non-source-like control flow before recursing past the
        // parser's own structural capacity, including loop guard expansion.
        if depth >= 64 {
            return Err(format!(
                "control flow nested too deeply at instruction {}",
                self.graph.blocks[at].start
            ));
        }
        let mut nodes = Vec::new();
        while enter || Some(at) != stop {
            enter = false;
            if let Some(shape) = self.regions.loops[at].take() {
                let (node, exit) = self.loop_region(at, shape, depth + 1)?;
                nodes.push(node);
                let Some(next) = exit else { break };
                at = next;
                continue;
            }
            let mut block = self.take(at)?;
            let condition = consume(&mut block, &mut nodes)?;
            match block.edge {
                Edge::Return => break,
                Edge::End => {
                    if stop.is_some() {
                        if self.returns_value {
                            return Err(format!(
                                "cannot express implicit typed return at instruction {}",
                                block.start
                            ));
                        }
                        // The branch exits the function instead of joining
                        // the enclosing conditional or starting another pass.
                        nodes.push(Node::Statement(Statement {
                            action: Action::Return(None),
                            pcs: Vec::new(),
                        }));
                    }
                    break;
                },
                Edge::Next(next) => at = next,
                Edge::Test { mut yes, mut no } => {
                    let Some(mut test) = condition else {
                        return Err(format!("missing condition at instruction {}", block.start));
                    };
                    if yes == no {
                        // Preserve even a condition whose value is discarded:
                        // computing it can call a function or an accessor.
                        nodes.push(Node::If {
                            test,
                            yes: Vec::new(),
                            no: Vec::new(),
                        });
                        at = yes;
                        continue;
                    }
                    let join = self.regions.joins[at];
                    let after = join.or(stop);
                    let is_return = |id: BlockId| {
                        Some(id) != after && matches!(self.graph.blocks[id].edge, Edge::Return)
                    };
                    if Some(yes) == after || (join.is_none() && !is_return(yes) && is_return(no)) {
                        negate(&mut test);
                        mem::swap(&mut yes, &mut no);
                    }
                    let guard = join.is_none() && is_return(yes) && !is_return(no);
                    let yes = self.path(yes, after, depth + 1, false)?;
                    if guard {
                        nodes.push(Node::If {
                            test,
                            yes,
                            no: Vec::new(),
                        });
                        at = no;
                        continue;
                    }
                    let no = self.path(no, after, depth + 1, false)?;
                    nodes.push(Node::If { test, yes, no });
                    if let Some(next) = join {
                        at = next;
                    } else {
                        break;
                    }
                },
            }
        }
        Ok(nodes)
    }
}

impl Body {
    pub(super) fn render(&mut self, frame: &mut Frame<'_>, nodes: &[Node], indent: usize) {
        for node in nodes {
            match node {
                Node::Statement(stmt) => {
                    self.line(indent, stmt.action.text(frame), stmt.pcs.clone());
                },
                Node::If { test, yes, no } => self.render_if(frame, test, yes, no, indent),
                Node::Loop { prefix, test, body } => {
                    if !prefix.is_empty()
                        && let Some(test) = test
                    {
                        // The condition has statements which cannot safely be
                        // inlined. A guard evaluates them once on every test,
                        // including the final false one. Skyrim has no break.
                        let guard = frame.reserve("folioLoop");
                        self.line(indent, format!("Bool {guard} = True"), Vec::new());
                        self.line(indent, format!("While {guard}"), Vec::new());
                        self.render(frame, prefix, indent + 1);
                        self.line(
                            indent + 1,
                            format!("{guard} = {}", test.action.text(frame)),
                            test.pcs.clone(),
                        );
                        self.line(indent + 1, format!("If {guard}"), Vec::new());
                        self.render(frame, body, indent + 2);
                        self.line(indent + 1, "EndIf".into(), Vec::new());
                    } else {
                        let (condition, pcs) = test.as_ref().map_or_else(
                            || ("True".into(), Vec::new()),
                            |stmt| (stmt.action.text(frame), stmt.pcs.clone()),
                        );
                        self.line(indent, format!("While {condition}"), pcs);
                        self.render(frame, body, indent + 1);
                    }
                    self.line(indent, "EndWhile".into(), Vec::new());
                },
            }
        }
    }

    fn render_if(
        &mut self,
        frame: &mut Frame<'_>,
        test: &Statement,
        yes: &[Node],
        no: &[Node],
        indent: usize,
    ) {
        self.line(
            indent,
            format!("If {}", test.action.text(frame)),
            test.pcs.clone(),
        );
        self.render(frame, yes, indent + 1);
        let mut rest = no;
        while let [Node::If { test, yes, no }] = rest {
            self.line(
                indent,
                format!("ElseIf {}", test.action.text(frame)),
                test.pcs.clone(),
            );
            self.render(frame, yes, indent + 1);
            rest = no;
        }
        if !rest.is_empty() {
            self.line(indent, "Else".into(), Vec::new());
            self.render(frame, rest, indent + 1);
        }
        self.line(indent, "EndIf".into(), Vec::new());
    }
}
