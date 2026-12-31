//! Reuse only completed, successful files from one preceding analysis generation.
use std::borrow::Cow;

use super::{
    Analysis, AnalysisCancelled, AnalysisView, AnalyzedUnit, Arc, BTreeMap, BTreeSet, Declaration,
    OwnerId, Severity, Symbol, Type, UnitAnalysis, WorkingAnalysis, World,
    cancellation::Cancellation, key,
};

impl AnalysisView {
    pub(super) fn completed(&self) -> Option<&Analysis> { self.previous.as_ref()?.get() }

    /// An owner revision includes the dialect and text. Project policy changes discard the baseline.
    fn unchanged(&self, owner: OwnerId) -> Option<&AnalyzedUnit> {
        let old = self.completed()?.units.get(&owner)?;
        (self.revision(owner.file) == Some(old.revision)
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
    owner: OwnerId,
    result: &mut UnitAnalysis,
    world: &mut World,
    roots: &mut BTreeMap<OwnerId, String>,
) -> bool {
    let Some(old) = view.unchanged(owner) else {
        return false;
    };
    let previous = view.completed().expect("unchanged owner has an analysis");
    let Some(name) = previous.roots.get(&owner) else {
        return false;
    };
    let std::collections::btree_map::Entry::Vacant(entry) =
        world.scripts.sources.entry(name.clone())
    else {
        return false;
    };
    entry.insert(Arc::clone(&previous.world.scripts.sources[name]));
    roots.insert(owner, name.clone());
    result.prior = Some(Arc::clone(&old.script));
    true
}

/// Only invalidated callers need fresh body storage. Restore just their own
/// declarations, preserving documentation and state locations on rebinding.
pub(super) fn pending_units<'a>(
    roots: &'a BTreeMap<OwnerId, String>,
    reusable: &BTreeMap<OwnerId, AnalyzedUnit>,
    analysis: &mut WorkingAnalysis,
    cancelled: &dyn Fn() -> bool,
) -> Result<Cow<'a, BTreeMap<OwnerId, String>>, AnalysisCancelled> {
    let mut checks = Cancellation::new(cancelled);
    let mut pending = BTreeMap::new();
    for (&owner, name) in roots {
        checks.check()?;
        if reusable.contains_key(&owner) {
            continue;
        }
        if !reusable.is_empty() {
            pending.insert(owner, name.clone());
        }
        let result = analysis
            .units
            .get_mut(&owner)
            .expect("selected source owner");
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
                    | Symbol::State { .. }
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
pub(super) fn reusable_units(
    view: &AnalysisView,
    analysis: &WorkingAnalysis,
    world: &mut World,
    roots: &BTreeMap<OwnerId, String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<BTreeMap<OwnerId, AnalyzedUnit>, AnalysisCancelled> {
    let mut reusable = BTreeMap::new();
    let Some(previous) = view.completed() else {
        return Ok(reusable);
    };
    if roots != &previous.roots {
        return Ok(reusable);
    }
    let mut changed = BTreeSet::new();
    for (&owner, name) in roots {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        let prior = &previous.world.scripts.sources[name];
        let current = world
            .scripts
            .sources
            .get_mut(name)
            .expect("selected source has a signature");
        if Arc::ptr_eq(prior, current) {
            continue;
        }
        if prior.parent != current.parent || prior.dialect != current.dialect {
            return Ok(reusable);
        }
        let old = &previous.units[&owner].script;
        let new = &analysis.units[&owner].script;
        // Include locations, defaults, flags and property forms. Stale definitions are observable in the IDE.
        if prior == current
            && old
                .members
                .iter()
                .enumerate()
                .filter(|(id, _)| !old.module_helpers.contains(&folio_hir::MemberId(*id)))
                .map(|(_, member)| member)
                .eq(new.members.iter())
            && old.states == new.states
            && old.flags == new.flags
        {
            *current = Arc::clone(prior);
        } else {
            changed.insert(name.clone());
        }
    }
    for (&owner, name) in roots {
        if cancelled() {
            return Err(AnalysisCancelled);
        }
        if analysis.units[&owner].prior.is_none() {
            continue;
        }
        let old = &previous.units[&owner];
        if !changed.is_empty()
            && depends_on_change(view, world, owner, name, old, &changed, cancelled)?
        {
            continue;
        }
        reusable.insert(owner, old.clone());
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
    owner: OwnerId,
    current: &str,
    old: &AnalyzedUnit,
    changed: &BTreeSet<String>,
    cancelled: &dyn Fn() -> bool,
) -> Result<bool, AnalysisCancelled> {
    // The caller has already ruled out root, parent, dialect and SDK changes.
    // A previous walk of this exact body therefore covers the same lookup paths.
    if let Some(dependencies) = old.dependencies.get() {
        return Ok(!dependencies.is_disjoint(changed));
    }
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
    if let Some(input) = view.files.get(&owner.file) {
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
            | Symbol::SelfReceiver { script }
            | Symbol::Script(script),
        ) = expr.binding.as_ref().map(|binding| &binding.symbol)
            && changed_lineage(script)?
        {
            return Ok(true);
        }
    }
    // Only completed walks through unaffected bodies can be shared. Another
    // view may have published the same set while this one was being checked.
    old.dependencies.get_or_init(|| Arc::new(visited));
    Ok(false)
}
