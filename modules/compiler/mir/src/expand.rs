//! Expand statically bound calls after argument evaluation and before allocating
//! physical slots. Mandatory expansion runs first so optional helpers are priced
//! using their actual transitive bodies.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use folio_hir::{InlinePolicy, MemberId, MemberKind, Script, Symbol};

use crate::{Body, Dispatch, Error, InlineDecision, Op, Operand, Rvalue, issue};

mod splice;

/// Count graph items copied by an expansion, including fresh locals. Optional
/// expansion is for small computations whose copies stay small in aggregate.
/// The hard limit bounds growth of chains and diamonds, not input graph size.
const SMALL_BODY: usize = 64;
const MAX_GROWTH: usize = 65_535;

struct Calls<'a> {
    script: &'a str,
    methods: HashMap<String, MemberId>,
    globals: HashMap<String, MemberId>,
}

impl<'a> Calls<'a> {
    fn new(source: &'a Script) -> Result<Self, Error> {
        let mut calls = Self {
            script: source.name.as_ref().map_or("", |name| name.text.as_str()),
            methods: HashMap::new(),
            globals: HashMap::new(),
        };
        for &id in source.inline.keys().chain(&source.module_helpers) {
            let Some(member) = source.members.get(id.0) else {
                return Err(Error::Rejected(vec![folio_diagnostics::Diagnostic::new(
                    "lowering.inline-target",
                    folio_diagnostics::Severity::Error,
                    "inline call target is missing",
                )]));
            };
            let (
                Symbol::Member { name, .. },
                MemberKind::Function {
                    global,
                    native: false,
                    event: false,
                },
            ) = (&member.symbol, &member.kind)
            else {
                return Err(Error::Rejected(vec![issue(
                    "lowering.inline-target",
                    "only ordinary functions with bodies may be expanded",
                    member.span,
                )]));
            };
            let table = if *global {
                &mut calls.globals
            } else {
                &mut calls.methods
            };
            table.insert(name.to_ascii_lowercase(), id);
        }
        for member in source.members.iter() {
            if let Symbol::StateMember { name, .. } = &member.symbol
                && calls.methods.contains_key(&name.to_ascii_lowercase())
            {
                return Err(Error::Rejected(vec![issue(
                    "lowering.inline-dispatch",
                    "a state-specific implementation requires dynamic dispatch",
                    member.span,
                )]));
            }
        }
        Ok(calls)
    }

    /// The semantic call already carries its defining global script or its
    /// receiver. Parent, other instances and state dispatch stay dynamic.
    fn local(&self, op: &Op) -> Option<MemberId> {
        let Op::Compute {
            value: Rvalue::Call { name, dispatch, .. },
            ..
        } = op
        else {
            return None;
        };
        let table = match dispatch {
            Dispatch::Global { script } if self.script.eq_ignore_ascii_case(script) => {
                &self.globals
            },
            Dispatch::Method {
                receiver: Operand::SelfRef,
            } => &self.methods,
            _ => return None,
        };
        table.get(&name.to_ascii_lowercase()).copied()
    }
}

pub(super) fn inline(
    source: &Script,
    bodies: &mut BTreeMap<MemberId, Body>,
    cancelled: &dyn Fn() -> bool,
) -> Result<BTreeMap<MemberId, InlineDecision>, Error> {
    let mut decisions = BTreeMap::new();
    if source.inline.is_empty() && source.module_helpers.is_empty() {
        return Ok(decisions);
    }
    let calls = Calls::new(source)?;
    let mut budget = MAX_GROWTH;
    for policy in [InlinePolicy::Always, InlinePolicy::Prefer] {
        if source.inline.values().any(|&p| p == policy) {
            expand_policy(
                source,
                bodies,
                &calls,
                policy,
                &mut budget,
                &mut decisions,
                cancelled,
            )?;
        }
    }
    // A residual helper can call another helper. Start at real script members
    // so orphaned helper cycles are not kept alive by their own edges.
    let mut used = BTreeSet::new();
    let mut pending = bodies
        .keys()
        .copied()
        .filter(|id| !source.module_helpers.contains(id))
        .collect::<Vec<_>>();
    while let Some(id) = pending.pop() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if !used.insert(id) {
            continue;
        }
        let body = &bodies[&id];
        for (block, live) in body.blocks.iter().zip(body.reachable()) {
            if live {
                pending.extend(
                    block
                        .instructions
                        .iter()
                        .filter_map(|item| calls.local(&item.op)),
                );
            }
        }
    }
    bodies.retain(|id, _| used.contains(id));
    Ok(decisions)
}

fn weight(body: &Body, parameters: usize) -> usize {
    // One new continuation and one entry edge, plus parameter captures,
    // return assignments, local initialization and the copied graph.
    2 + parameters * 2
        + body.locals.len()
        + body
            .locals
            .iter()
            .filter(|local| local.needs_default)
            .count()
        + body
            .blocks
            .iter()
            .map(|block| block.instructions.len() + 2)
            .sum::<usize>()
}

/// Process leaves first without recursing on the host stack. A cycle of
/// mandatory calls cannot terminate expansion. Optional cycles remain calls.
fn expand_policy(
    source: &Script,
    bodies: &mut BTreeMap<MemberId, Body>,
    calls: &Calls<'_>,
    policy: InlinePolicy,
    budget: &mut usize,
    decisions: &mut BTreeMap<MemberId, InlineDecision>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Error> {
    let mut users = BTreeMap::<MemberId, Vec<MemberId>>::new();
    let mut remaining = BTreeMap::new();
    for (&id, body) in bodies.iter() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let mut count = 0;
        for item in body.blocks.iter().flat_map(|block| &block.instructions) {
            if let Some(callee) = calls.local(&item.op)
                && source.inline.get(&callee) == Some(&policy)
            {
                users.entry(callee).or_default().push(id);
                count += 1;
            }
        }
        remaining.insert(id, count);
    }
    let mut ready = remaining
        .iter()
        .filter_map(|(&id, &n)| (n == 0).then_some(id))
        .collect::<VecDeque<_>>();
    let mut selected = BTreeSet::new();
    while let Some(id) = ready.pop_front() {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        remaining.remove(&id);
        let mut body = bodies.remove(&id).expect("queued definition has a graph");
        splice::expand(&mut body, source, bodies, calls, &selected, cancelled)?;
        if let Some(callers) = users.get(&id) {
            let cost =
                weight(&body, source.members[id.0].parameters.len()).saturating_mul(callers.len());
            let decision = if policy == InlinePolicy::Prefer && cost > SMALL_BODY {
                InlineDecision::AboveThreshold {
                    cost,
                    limit: SMALL_BODY,
                }
            } else if let Some(next) = budget.checked_sub(cost) {
                *budget = next;
                selected.insert(id);
                match policy {
                    InlinePolicy::Always => InlineDecision::Required,
                    InlinePolicy::Prefer => InlineDecision::Automatic,
                }
            } else if policy == InlinePolicy::Always {
                return Err(Error::Rejected(vec![issue(
                    "lowering.inline-limit",
                    format!("mandatory expansion exceeds {MAX_GROWTH} graph items in one script"),
                    source.members[id.0].span,
                )]));
            } else {
                InlineDecision::GrowthLimit
            };
            decisions.insert(id, decision);
            release(callers, &mut remaining, &mut ready);
        }
        bodies.insert(id, body);
    }
    if !remaining.is_empty() && policy == InlinePolicy::Always {
        // Locate a cycle itself, rather than accusing a root that calls it.
        let mut current = *remaining.keys().next().expect("nonempty pending set");
        let mut path = BTreeSet::new();
        while path.insert(current) {
            current = bodies[&current]
                .blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .filter_map(|i| calls.local(&i.op))
                .find(|id| remaining.contains_key(id) && source.inline.get(id) == Some(&policy))
                .expect("every pending definition depends on another pending definition");
        }
        return Err(Error::Rejected(vec![issue(
            "lowering.recursive-inline",
            "recursive calls cannot all be expanded",
            source.members[current.0].span,
        )]));
    }
    // Unresolved optional cycles may still use unrelated small leaves.
    for &id in remaining.keys() {
        if users.contains_key(&id) {
            decisions.insert(id, InlineDecision::RecursiveDependency);
        }
        let mut body = bodies.remove(&id).expect("pending definition has a graph");
        splice::expand(&mut body, source, bodies, calls, &selected, cancelled)?;
        bodies.insert(id, body);
    }
    Ok(())
}

fn release(
    callers: &[MemberId],
    remaining: &mut BTreeMap<MemberId, usize>,
    ready: &mut VecDeque<MemberId>,
) {
    for caller in callers {
        let count = remaining
            .get_mut(caller)
            .expect("caller waits for this callee");
        *count -= 1;
        if *count == 0 {
            ready.push_back(*caller);
        }
    }
}
