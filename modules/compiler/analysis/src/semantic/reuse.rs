//! Reuse only completed, successful files from one preceding analysis generation.
use std::borrow::Cow;

use super::{
    Analysis, AnalysisCancelled, AnalysisView, AnalyzedFile, Arc, BTreeMap, BTreeSet, Declaration,
    FileAnalysis, FileId, Severity, Symbol, Type, WorkingAnalysis, World,
    cancellation::Cancellation, key,
};

impl AnalysisView {
    fn completed(&self) -> Option<&Analysis> { self.previous.as_ref()?.get() }

    /// A file revision includes the dialect and text. Project policy changes discard the baseline.
    fn unchanged(&self, file: FileId) -> Option<&AnalyzedFile> {
        let old = self.completed()?.file(file)?;
        (self.revision(file) == Some(old.revision)
            && old
                .diagnostics
                .iter()
                .all(|issue| issue.severity != Severity::Error))
        .then_some(old)
    }
}

/// Re-enter the old header in the new global selection. A duplicate introduced
/// by an earlier source still goes through the ordinary conflict diagnostics.
pub(super) fn attach(
    view: &AnalysisView,
    file: FileId,
    result: &mut FileAnalysis,
    world: &mut World,
    roots: &mut BTreeMap<FileId, String>,
) -> bool {
    let Some(old) = view.unchanged(file) else {
        return false;
    };
    let previous = view.completed().expect("unchanged file has an analysis");
    let Some(name) = previous.roots.get(&file) else {
        return false;
    };
    let std::collections::btree_map::Entry::Vacant(entry) = world.scripts.entry(name.clone())
    else {
        return false;
    };
    entry.insert(Arc::clone(&previous.world.scripts[name]));
    roots.insert(file, name.clone());
    result.prior = Some(Arc::clone(&old.script));
    true
}

/// Only invalidated callers need fresh body storage. Restore just their own
/// declarations, preserving documentation and state locations on rebinding.
pub(super) fn pending_files<'a>(
    roots: &'a BTreeMap<FileId, String>,
    reusable: &BTreeMap<FileId, AnalyzedFile>,
    analysis: &mut WorkingAnalysis,
    cancelled: &dyn Fn() -> bool,
) -> Result<Cow<'a, BTreeMap<FileId, String>>, AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    let mut pending = BTreeMap::new();
    for (&file, name) in roots {
        checks.check()?;
        if reusable.contains_key(&file) {
            continue;
        }
        if !reusable.is_empty() {
            pending.insert(file, name.clone());
        }
        let result = analysis.files.get_mut(&file).expect("selected source file");
        let Some(prior) = result.prior.take() else {
            continue;
        };
        let script = &mut result.script;
        script.name.clone_from(&prior.name);
        script.parent.clone_from(&prior.parent);
        script.flags.clone_from(&prior.flags);
        script.documentation.clone_from(&prior.documentation);
        script.member_documentation = Arc::clone(&prior.member_documentation);
        script.members = Arc::clone(&prior.members);
        script.states.clone_from(&prior.states);
        for item in &prior.declarations {
            checks.check()?;
            if matches!(
                item.symbol,
                Symbol::Member { .. }
                    | Symbol::StateMember { .. }
                    | Symbol::PropertyAccessor { .. }
            ) {
                script.declarations.push(item.clone());
            }
        }
    }
    Ok(if reusable.is_empty() {
        Cow::Borrowed(roots)
    } else {
        Cow::Owned(pending)
    })
}

/// Reuse depends on successful name resolution, including implicit receivers and imported globals.
/// A new script name may shadow an import. Changed inheritance can alter type relations and casts.
pub(super) fn reusable_files(
    view: &AnalysisView,
    analysis: &WorkingAnalysis,
    world: &mut World,
    roots: &BTreeMap<FileId, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<BTreeMap<FileId, AnalyzedFile>, AnalysisCancelled> {
    let mut reusable = BTreeMap::new();
    let Some(previous) = view.completed() else {
        return Ok(reusable);
    };
    if roots != &previous.roots {
        return Ok(reusable);
    }
    let mut changed = BTreeSet::new();
    for (&file, name) in roots {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        let prior = &previous.world.scripts[name];
        let current = world
            .scripts
            .get_mut(name)
            .expect("selected source has a signature");
        if Arc::ptr_eq(prior, current) {
            continue;
        }
        if prior.parent != current.parent || prior.dialect != current.dialect {
            return Ok(reusable);
        }
        let old = &previous.files[&file].script;
        let new = &analysis.files[&file].script;
        // Include locations, defaults, flags and property forms. Stale definitions are observable in the IDE.
        if prior == current
            && old.members == new.members
            && old.states == new.states
            && old.flags == new.flags
        {
            *current = Arc::clone(prior);
        } else {
            changed.insert(name.as_str());
        }
    }
    for (&file, name) in roots {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        if analysis.files[&file].prior.is_none() {
            continue;
        }
        let old = &previous.files[&file];
        if !changed.is_empty()
            && depends_on_change(view, world, file, name, old, &changed, cancelled)?
        {
            continue;
        }
        reusable.insert(file, old.clone());
    }
    tracing::debug!(
        reused = reusable.len(),
        signatures_changed = changed.len(),
        "selected unchanged source bodies"
    );
    Ok(reusable)
}

fn depends_on_change(
    view: &AnalysisView,
    world: &World,
    file: FileId,
    current: &str,
    old: &AnalyzedFile,
    changed: &BTreeSet<&str>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    let mut visited = BTreeSet::new();
    let mut changed_lineage = |name: &str| -> Result<bool, AnalysisCancelled> {
        checks.check()?;
        let mut name = key(name);
        while visited.insert(name.clone()) {
            checks.check()?;
            if changed.contains(name.as_str()) {
                return Ok(true);
            }
            let Some(parent) = world
                .scripts
                .get(&name)
                .and_then(|script| script.parent.as_deref())
            else {
                break;
            };
            name = key(parent);
        }
        Ok(false)
    };
    if changed_lineage(current)? {
        return Ok(true);
    }
    if let Some(input) = view.files.get(&file) {
        for item in input.located.iter() {
            if let Declaration::Import { name } = &item.declaration
                && changed_lineage(name)?
            {
                return Ok(true);
            }
        }
    }
    for (index, (_, expr)) in old.script.expressions().enumerate() {
        if index.is_multiple_of(128) && cancelled() {
            return Err(AnalysisCancelled);
        }
        if let Type::Script(name) = &expr.ty
            && changed_lineage(name)?
        {
            return Ok(true);
        }
        if let Some(
            Symbol::Member { script, .. }
            | Symbol::StateMember { script, .. }
            | Symbol::Script(script),
        ) = expr.binding.as_ref().map(|binding| &binding.symbol)
            && changed_lineage(script)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}
