//! Per-snapshot execution notes for Reed hover. The compiler remains the only
//! authority on expansion. Retain compact observations, never the MIR itself.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use folio_analysis::{AnalysisCancelled, SingleFlight};
use folio_hir::{ExpressionKind, MemberId, MemberNamespace, Script, Symbol};
use folio_mir::{Dispatch, InlineDecision, Op, Rvalue};
use folio_reed::{SyntaxKind as K, SyntaxToken};
use folio_source::SourceSpan;

use crate::{IdeSnapshot, SymbolOccurrence};

mod flow;
mod waits;
use flow::Shared;
use waits::Waits;

type ReportSlot = Arc<SingleFlight<Report>>;

#[derive(Default)]
pub(crate) struct Execution {
    waits: SingleFlight<Waits>,
    scripts: Mutex<HashMap<SourceSpan, ReportSlot>>,
}

impl Execution {
    pub(crate) fn describe(
        &self,
        view: &IdeSnapshot,
        item: &SymbolOccurrence,
        token: &SyntaxToken,
        details: &mut Vec<String>,
    ) {
        match &item.symbol {
            Symbol::Form { .. } => {
                form_reads(view, item, token, details);
                return;
            },
            Symbol::Member {
                namespace: MemberNamespace::Callable,
                ..
            }
            | Symbol::StateMember { .. } => {},
            _ => return,
        }
        let cancelled = || view.is_cancelled();
        let Ok(waits) = self.waits.warm(&cancelled, || Waits::build(view)) else {
            return;
        };
        let clocks = waits.sites.get(&item.span);
        if let Some(clocks) = clocks {
            details.extend(clocks.iter().map(|clock| clock.description().to_owned()));
        }
        let Some(script) = view
            .analysis
            .script_at(item.span.file, item.span.range.start)
        else {
            return;
        };
        if clocks.is_none() && script.inline.is_empty() {
            return;
        }
        let Some(name) = &script.name else { return };
        // Module definitions have no consumer-independent expansion result.
        if view.has_source_issues
            || view.analysis.has_errors()
            || !view
                .analysis
                .script(&name.text)
                .is_some_and(|unit| Arc::ptr_eq(&unit, &script))
        {
            return;
        }
        let slot = {
            let mut scripts = self
                .scripts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(scripts.entry(name.span).or_default())
        };
        let Ok(report) = slot.warm(&cancelled, || Report::build(&script, waits, &cancelled)) else {
            return;
        };
        if let Some(notes) = report.calls.get(&item.span) {
            notes.describe(report, details);
        }
    }
}

/// Count physical reads within the same callable. A use in a different
/// function, an import or a shadowing binding cannot share this local.
fn form_reads(
    view: &IdeSnapshot,
    item: &SymbolOccurrence,
    token: &SyntaxToken,
    details: &mut Vec<String>,
) {
    let Some(parent) = token.parent() else { return };
    let Some(owner) = parent.ancestors().find(|n| {
        matches!(
            n.kind(),
            K::FunctionDecl | K::EventDecl | K::Accessor | K::PropertyDecl
        )
    }) else {
        return;
    };
    let start = usize::from(owner.text_range().start());
    let end = usize::from(owner.text_range().end());
    let occurrences = view.analysis.reed_occurrences(item.span.file);
    let begin = occurrences.partition_point(|o| o.span.range.start < start);
    let reads = occurrences[begin..]
        .iter()
        .take_while(|o| o.span.range.start < end)
        .filter(|o| !o.declaration && o.symbol == item.symbol)
        .count();
    if reads > 1 {
        details.push(format!("{reads} read sites in this body. Each read calls Game.GetFormFromFile. Use a let binding to share one lookup when you want the same result."));
    } else if parent.ancestors().any(|node| {
        // A for source runs once. Its block and a while condition can repeat.
        node.kind() == K::WhileStmt
            || (node.kind() == K::Block && node.parent().is_some_and(|p| p.kind() == K::ForStmt))
    }) {
        details.push("Each evaluation calls Game.GetFormFromFile. Bind it outside the loop if the same result should be reused.".into());
    }
}

#[derive(Default)]
struct Report {
    calls: HashMap<SourceSpan, Notes>,
    // A retained helper has the same reachable sites for all of its callers.
    helpers: HashMap<MemberId, BTreeMap<String, usize>>,
}

#[derive(Default)]
struct Notes {
    decision: Option<InlineDecision>,
    helper: Option<MemberId>,
    globals: BTreeMap<String, usize>,
    shared: Shared,
}

impl Notes {
    fn describe(&self, report: &Report, details: &mut Vec<String>) {
        if let Some(decision) = self.decision {
            details.push(match decision {
                InlineDecision::Required => "Expanded at this call site as required by the inline declaration.".into(),
                InlineDecision::Automatic => "Automatically expanded at this call site.".into(),
                InlineDecision::AboveThreshold { cost, limit } => format!(
                    "Shared helper in this script. Expansion across all calls costs {cost} graph items, above the limit of {limit}."
                ),
                InlineDecision::GrowthLimit => "Shared helper in this script. Expansion would exceed the script growth limit.".into(),
                InlineDecision::RecursiveDependency => "Shared helper in this script because the call graph includes recursion.".into(),
            });
        }
        let (body, globals) = match self.helper {
            Some(id) => ("shared helper", report.helpers.get(&id)),
            None => ("expansion", Some(&self.globals)),
        };
        if let Some(globals) = globals.filter(|calls| !calls.is_empty()) {
            let sites = globals
                .iter()
                .map(|(name, count)| format!("{name} × {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            details.push(format!(
                "The {body} includes {sites}. Actual calls depend on control flow."
            ));
            if globals
                .get("Game.GetFormFromFile")
                .is_some_and(|count| *count > 1)
            {
                details.push(
                    "Reed emits separate Game.GetFormFromFile calls for these lookups.".into(),
                );
            }
        }
        if let Some(note) = self.shared.describe() {
            details.push(note);
        }
    }
}

impl Report {
    fn build(
        script: &Script,
        waits: &Waits,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, AnalysisCancelled> {
        let program = match folio_mir::build(script, cancelled) {
            Ok(program) => program,
            Err(folio_mir::Error::Cancelled) => return Err(AnalysisCancelled),
            Err(folio_mir::Error::Rejected(_)) => return Ok(Self::default()),
        };
        let mut report = Self::default();
        let mut calls = HashMap::<SourceSpan, Notes>::new();
        let helpers = script
            .module_helpers
            .iter()
            .filter_map(|id| {
                let Symbol::Member { name, .. } = &script.members[id.0].symbol else {
                    return None;
                };
                Some((name.as_str(), (*id, *program.inlining.get(id)?)))
            })
            .collect::<HashMap<_, _>>();
        for (&member, body) in &program.bodies {
            if cancelled() {
                return Err(AnalysisCancelled);
            }
            // Nested expansions belong to the outer call in this consumer.
            // Parents precede their children in the MIR expansion table.
            let mut roots = Vec::with_capacity(body.expansions.len());
            for (index, expansion) in body.expansions.iter().enumerate() {
                roots.push(expansion.parent.map_or(index, |parent| roots[parent.0]));
            }
            let mut globals = vec![BTreeMap::new(); body.expansions.len()];
            let helper = script.module_helpers.contains(&member);
            let has_wait = waits.sites.contains_key(&script.members[member.0].span);
            let tails = has_wait
                .then(|| flow::suffixes(body, cancelled))
                .transpose()?;
            for (index, live) in body.reachable().into_iter().enumerate() {
                if !live {
                    continue;
                }
                let mut after = tails.as_ref().map_or_default(|items| items[index]);
                for step in body.blocks[index].instructions.iter().rev() {
                    if cancelled() {
                        return Err(AnalysisCancelled);
                    }
                    if let Op::Compute {
                        value: Rvalue::Call { name, dispatch, .. },
                        ..
                    } = &step.op
                    {
                        let root = step.expansion.map(|id| roots[id.0]);
                        if has_wait && waits.sites.contains_key(&step.source) {
                            let site = root.map_or(step.source, |i| body.expansions[i].call_site);
                            calls.entry(site).or_default().shared.merge(after);
                        }
                        if let Dispatch::Global { script: target } = dispatch {
                            if script
                                .name
                                .as_ref()
                                .is_some_and(|owner| target == &owner.text)
                            {
                                if let Some(&(id, decision)) = helpers.get(name.as_str()) {
                                    let notes = calls.entry(step.source).or_default();
                                    notes.decision = Some(decision);
                                    notes.helper = Some(id);
                                }
                            } else {
                                if helper {
                                    let sites = report.helpers.entry(member).or_default();
                                    *sites.entry(format!("{target}.{name}")).or_default() += 1;
                                }
                                if let Some(i) = root {
                                    *globals[i].entry(format!("{target}.{name}")).or_default() += 1;
                                }
                            }
                        }
                    }
                    if has_wait {
                        after.visit(&step.op);
                    }
                }
            }
            for (expansion, sites) in body.expansions.iter().zip(globals) {
                if expansion.parent.is_none() {
                    let notes = calls.entry(expansion.call_site).or_default();
                    notes.decision = program.inlining.get(&expansion.member).copied();
                    notes.globals = sites;
                }
            }
        }
        // Call spans include arguments. Only the bound callee token should
        // display these notes, never another use of its name or an import.
        for (body, expr) in script.expressions() {
            if let ExpressionKind::Call { callee, .. } = expr.kind
                && let Some(binding) = &body[callee].binding
                && let Some(notes) = calls.remove(&expr.span)
            {
                report.calls.insert(binding.name.span, notes);
            }
        }
        Ok(report)
    }
}
