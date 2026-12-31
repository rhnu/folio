//! Cancellable semantic and target checks shared by CLI, build and editor queries.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::Arc,
};

use folio_diagnostics::{Diagnostic, Severity};
use folio_skyrim_ir::ValidatedScript;
use folio_source::{FileId, SourceSpan};

use crate::{
    ProjectAnalysisView, ProjectSnapshot,
    execute::BuildError,
    plan::{ProjectPlan, project_plan},
};

/// Collect all diagnostics without encoding PEX or retaining lowered scripts.
///
/// # Errors
/// Returns an error for cancellation, invalid project plans and missing source identities.
pub fn check_target(
    snapshot: &ProjectSnapshot,
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<Diagnostic>, BuildError> {
    analyze(snapshot, None, cancelled, |_, _, _| {}).map(|(_, diagnostics)| diagnostics)
}

/// Builds retain validated Skyrim IR through the visitor. A check drops each script before the next.
/// Never lower a partial HIR. An unrelated source error need not hide target problems elsewhere.
pub(crate) fn analyze(
    snapshot: &ProjectSnapshot,
    prepared: Option<ProjectPlan>,
    cancelled: &dyn Fn() -> bool,
    mut lowered: impl FnMut(&str, FileId, ValidatedScript),
) -> Result<(ProjectPlan, Vec<Diagnostic>), BuildError> {
    run(snapshot, prepared, cancelled, &mut lowered, None)
}

/// Per-editor target diagnostics for unchanged, successfully bound scripts.
/// The build visitor always needs fresh Skyrim IR and does not use this cache.
#[derive(Default)]
pub struct TargetCheckCache {
    policy: Option<folio_project_model::CompilationContext>,
    scripts: BTreeMap<String, (Arc<folio_hir::Script>, Vec<Diagnostic>)>,
}

impl TargetCheckCache {
    /// Check a new snapshot, retaining only complete per-script outcomes.
    ///
    /// # Errors
    /// Returns cancellation or the same project validation errors as [`check_target`].
    pub fn check(
        &mut self,
        snapshot: &ProjectSnapshot,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Diagnostic>, BuildError> {
        let policy = snapshot.project().context();
        if self.policy.as_ref() != Some(policy) {
            self.scripts.clear();
            self.policy = Some(policy.clone());
        }
        run(snapshot, None, cancelled, &mut |_, _, _| {}, Some(self)).map(|(_, issues)| issues)
    }
}

/// Separate declarations within a Reed file may have unrelated diagnostics.
/// For unresolved syntax, fall back to every script using that file.
#[derive(Default)]
struct InvalidInputs {
    files: BTreeSet<FileId>,
    owners: HashSet<SourceSpan>,
}

impl InvalidInputs {
    fn collect(view: &ProjectAnalysisView, diagnostics: &[Diagnostic]) -> Option<Self> {
        let mut invalid = Self::default();
        for issue in diagnostics
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
        {
            // A project-wide error compromises every root's bindings.
            let location = issue.primary?;
            let Some(syntax) = view.analysis.reed_parse(location.file) else {
                invalid.files.insert(location.file);
                continue;
            };
            if let Some(owner) = view.analysis.script_at(location.file, location.range.start)
                && let Some(name) = &owner.name
            {
                invalid.owners.insert(name.span);
            } else if !syntax.fragments.iter().any(|part| {
                part.range.start <= location.range.start && location.range.end <= part.range.end
            }) {
                // Outside a recognizable fragment the damaged syntax can
                // affect the whole file. Rejected fragments have no members
                // in any script. Their errors still prevent publication.
                invalid.files.insert(location.file);
            }
        }
        Some(invalid)
    }

    fn blocks(&self, view: &ProjectAnalysisView, script: &folio_hir::Script) -> bool {
        if self.files.is_empty() && self.owners.is_empty() {
            return false;
        }
        if let Some(name) = &script.name
            && (self.owners.contains(&name.span)
                || (!self.files.is_empty()
                    && view
                        .analysis
                        .script_files(&name.text)
                        .iter()
                        .any(|file| self.files.contains(file))))
        {
            return true;
        }
        // A helper belongs to its defining module even after it has been
        // attached to the caller's HIR for inline expansion.
        script.module_helpers.iter().any(|id| {
            let origin = script.members[id.0].span;
            self.files.contains(&origin.file)
                || view
                    .analysis
                    .script_at(origin.file, origin.range.start)
                    .is_some_and(|unit| {
                        unit.name
                            .as_ref()
                            .is_some_and(|name| self.owners.contains(&name.span))
                    })
        })
    }
}

fn run(
    snapshot: &ProjectSnapshot,
    prepared: Option<ProjectPlan>,
    cancelled: &dyn Fn() -> bool,
    lowered: &mut impl FnMut(&str, FileId, ValidatedScript),
    mut cache: Option<&mut TargetCheckCache>,
) -> Result<(ProjectPlan, Vec<Diagnostic>), BuildError> {
    let project = snapshot.project();
    let context = project.context();
    let view = snapshot.view();
    tracing::debug!(
        target = context.target.id(),
        dialect = context.dialect().as_str(),
        fill_missing_arguments = context.fill_missing_arguments,
        reed_skse = context.reed_skse,
        debug_info = context.debug_info,
        "selected compilation policies"
    );
    if cancelled() {
        return Err(BuildError::Cancelled);
    }
    view.analysis
        .try_warm_semantics(cancelled)
        .map_err(|_cancelled| BuildError::Cancelled)?;
    let plan = match prepared {
        Some(plan) => plan,
        None => project_plan(project).map_err(BuildError::Plan)?,
    };
    if let Some(cache) = cache.as_mut() {
        let active = plan
            .units
            .iter()
            .flat_map(|unit| &unit.scripts)
            .map(|script| script.script.as_str())
            .collect::<BTreeSet<_>>();
        cache
            .scripts
            .retain(|name, _| active.contains(name.as_str()));
    }
    let mut diagnostics = view.diagnostics();
    let Some(invalid) = InvalidInputs::collect(view, &diagnostics) else {
        return Ok((plan, diagnostics));
    };
    let files = view
        .sources
        .iter()
        .map(|(file, source)| (source.display_path.as_str(), *file))
        .collect::<BTreeMap<_, _>>();
    for script in plan.units.iter().flat_map(|unit| &unit.scripts) {
        if cancelled() {
            return Err(BuildError::Cancelled);
        }
        let file = *files
            .get(script.source_path.as_str())
            .ok_or_else(|| BuildError::MissingSemantic(script.script.clone()))?;
        if invalid.files.contains(&file) {
            continue;
        }
        let hir = view
            .analysis
            .script(&script.script)
            .filter(|hir| hir.name.as_ref().is_some_and(|name| name.span.file == file))
            .ok_or_else(|| BuildError::MissingSemantic(script.script.clone()))?;
        if invalid.blocks(view, &hir) {
            continue;
        }
        if let Some((old, issues)) = cache.as_ref().and_then(|c| c.scripts.get(&script.script))
            && Arc::ptr_eq(old, &hir)
        {
            diagnostics.extend(issues.iter().cloned());
            continue;
        }
        let start = diagnostics.len();
        match folio_lowering::try_lower_script(&hir, context.target, &context.user_flags, cancelled)
        {
            Ok(ir) => lowered(&script.script, file, ir),
            Err(folio_lowering::LoweringError::Rejected(mut issues)) => {
                diagnostics.append(&mut issues);
            },
            Err(folio_lowering::LoweringError::Cancelled) => return Err(BuildError::Cancelled),
        }
        if let Some(c) = cache.as_mut() {
            c.scripts
                .insert(script.script.clone(), (hir, diagnostics[start..].to_vec()));
        }
    }
    if cancelled() {
        return Err(BuildError::Cancelled);
    }
    crate::sort_diagnostics(&mut diagnostics);
    Ok((plan, diagnostics))
}

#[cfg(test)]
mod tests;
