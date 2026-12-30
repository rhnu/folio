//! Infer private expression results within one owner, including all its impls.
//! The final body pass checks arguments, conversions and exits against them.
use std::collections::{BTreeSet, HashMap, VecDeque};

use super::{
    AnalysisCancelled, AnalysisView, Binder, Facts, Job, Program, Reuse, Type, WorkingAnalysis,
    World, checkpoint,
};

impl Program<'_> {
    pub(super) fn infer(
        &self,
        view: &AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        facts: &mut Facts,
        reuse: &mut Reuse<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let mut groups = super::BTreeMap::<_, Vec<_>>::new();
        for &job in self.jobs.iter().filter(|job| job.infer) {
            groups.entry(job.part.owner).or_default().push(job);
        }
        if groups.is_empty() {
            return reuse.include_inferred(world, cancelled);
        }
        for (owner, jobs) in groups {
            checkpoint(cancelled)?;
            let script = &mut analysis
                .units
                .get_mut(&owner)
                .expect("registered owner")
                .script;
            let name = jobs[0].part.name();
            // Never seed a changed recursive group from an earlier solution.
            let cached = jobs
                .iter()
                .map(|&job| {
                    let at = script.members[job.id.0].span;
                    let ty = reuse.inferred(world, job, at, view.text(job.part.file)?)?;
                    Some((at, ty.clone()))
                })
                .collect::<Option<HashMap<_, _>>>();
            if let Some(types) = cached {
                world
                    .folio
                    .units
                    .get_mut(name)
                    .expect("registered unit")
                    .inferred = types;
            } else {
                solve(view, world, &script.members, &jobs, cancelled)?;
            }
            let results = &world.folio.units[name].inferred;
            for job in jobs {
                let member = &mut script.members_mut()[job.id.0];
                if let Some(ty) = results.get(&member.span) {
                    member.ty.clone_from(ty);
                } else {
                    facts.error(member.span, "folio.cannot-infer", "cannot infer the return type. Add an explicit type to break a cycle or resolve an untyped result");
                }
            }
            for declaration in &mut script.declarations {
                if let Some(ty) = results.get(&declaration.span) {
                    declaration.ty.clone_from(ty);
                }
            }
        }
        for occurrences in facts.occurrences.values_mut() {
            checkpoint(cancelled)?;
            for item in occurrences {
                if item.ty == Type::Error
                    && let Some(ty) = world.folio.inferred(&item.symbol, item.definition)
                {
                    item.ty.clone_from(ty);
                }
            }
        }
        reuse.include_inferred(world, cancelled)
    }
}

fn solve(
    view: &AnalysisView,
    world: &mut World,
    members: &[super::MemberFact],
    jobs: &[Job<'_>],
    cancelled: &dyn Fn() -> bool,
) -> Result<(), AnalysisCancelled> {
    let mut waiting: HashMap<_, BTreeSet<usize>> = jobs
        .iter()
        .map(|job| (members[job.id.0].span, BTreeSet::new()))
        .collect();
    let mut queued = vec![true; jobs.len()];
    let mut ready = (0..jobs.len()).collect::<VecDeque<_>>();
    while let Some(index) = ready.pop_front() {
        checkpoint(cancelled)?;
        let job = jobs[index];
        let member = &members[job.id.0];
        let mut binder = Binder::new(view, world, member, job, cancelled);
        let value = binder.implementation(job.syntax);
        if binder.interrupted {
            return Err(AnalysisCancelled);
        }
        let ty = binder.ty(value);
        if matches!(ty, Type::Error | Type::None | Type::Never) {
            queued[index] = false;
            // One result can reveal another call through a receiver, or
            // determine a result even while a recursive argument is unknown.
            for occurrence in binder.facts.occurrences.values().flatten() {
                if let Some(target) = occurrence.definition
                    && let Some(callers) = waiting.get_mut(&target)
                {
                    callers.insert(index);
                }
            }
            continue;
        }
        world
            .folio
            .units
            .get_mut(job.part.name())
            .expect("registered unit")
            .inferred
            .insert(member.span, ty);
        for caller in waiting.remove(&member.span).expect("pending member") {
            if !queued[caller] {
                queued[caller] = true;
                ready.push_back(caller);
            }
        }
    }
    Ok(())
}
