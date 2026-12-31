//! Check embedded bodies against the selected project before checking callers.
//! The normal binder supplies both SDK errors and exact inter-helper references.
use std::collections::{HashMap, VecDeque};

use super::{
    AnalysisCancelled, AnalysisView, Facts, Program, Reuse, SourceSpan, WorkingAnalysis, World,
    ast, attach_body, check_body, checkpoint,
};

impl Program<'_> {
    pub(in super::super) fn bind_library(
        &mut self,
        view: &AnalysisView,
        analysis: &mut WorkingAnalysis,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let helpers = Self {
            parts: Vec::new(),
            jobs: self.jobs.extract_if(.., |job| job.part.embedded).collect(),
        };
        if helpers.jobs.iter().any(|job| job.infer) {
            let mut reuse = Reuse::new(view, analysis, world, cancelled)?;
            helpers.infer(view, analysis, world, facts, &mut reuse, cancelled)?;
        }
        for job in helpers.jobs {
            checkpoint(cancelled)?;
            let script = &mut analysis
                .units
                .get_mut(&job.part.owner)
                .expect("registered module")
                .script;
            let member = &script.members[job.id.0];
            let checked = check_body(view, world, member, job, cancelled)?;
            attach_body(job, script, world, facts, &checked);
        }
        if !facts.diagnostics.iter().any(|issue| {
            issue
                .primary
                .is_some_and(|at| view.reed_module(at.file).is_some())
        }) {
            return Ok(());
        }
        self.defer_library_failures(view, world, facts, cancelled)
    }

    fn defer_library_failures(
        &self,
        view: &AnalysisView,
        world: &mut World,
        facts: &mut Facts,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        // Keep errors on user files and structural errors in the library. API
        // failures belong to the member that uses the unavailable declaration.
        let mut failures = HashMap::new();
        let mut queue = VecDeque::new();
        let mut callers = HashMap::<SourceSpan, Vec<SourceSpan>>::new();
        let mut names = HashMap::new();
        for &part in self.parts.iter().filter(|part| part.embedded) {
            checkpoint(cancelled)?;
            let functions = part
                .fragment
                .members
                .iter()
                .filter(|member| matches!(member.kind, ast::MemberKind::Function(_)));
            let enclosing = |at: SourceSpan| {
                functions.clone().find(|member| {
                    member.range.start <= at.range.start && at.range.end <= member.range.end
                })
            };
            for member in functions.clone() {
                names.insert(
                    part.at(&member.name),
                    (part.fragment.name.text.as_str(), member.name.text.as_str()),
                );
            }
            facts.diagnostics.retain(|issue| {
                let Some(at) = issue.primary.filter(|at| at.file == part.file) else {
                    return true;
                };
                if issue.code == "reed.unknown-import" {
                    // References in the body are checked even if the import failed.
                    return false;
                }
                let Some(member) = enclosing(at) else {
                    return true;
                };
                if issue.code == "reed.syntax" {
                    return true;
                }
                let definition = part.at(&member.name);
                failures.entry(definition).or_insert_with(|| {
                    queue.push_back(definition);
                    issue.message.clone()
                });
                false
            });
            if let Some(uses) = facts.occurrences.get(&part.file) {
                for item in uses {
                    if !item.declaration
                        && let Some(target) = item.definition
                        && view.reed_module(target.file).is_some()
                        && let Some(member) = enclosing(item.span)
                    {
                        callers
                            .entry(target)
                            .or_default()
                            .push(part.at(&member.name));
                    }
                }
            }
        }
        // Each unavailable definition is visited once, even for recursive calls.
        while let Some(definition) = queue.pop_front() {
            checkpoint(cancelled)?;
            let (owner, name) = names[&definition];
            let reason = &failures[&definition];
            let cause = format!("{owner}.{name} → {reason}");
            let names = &mut world
                .reed
                .units
                .get_mut(owner)
                .expect("registered library")
                .names;
            names.members.remove(name);
            names.unavailable.insert(
                name.to_owned(),
                format!("{owner}.{name} is unavailable with the selected SDK. {reason}"),
            );
            for caller in callers.remove(&definition).unwrap_or_default() {
                failures.entry(caller).or_insert_with(|| {
                    queue.push_back(caller);
                    cause.clone()
                });
            }
        }
        Ok(())
    }
}
