//! Reuse checked code before module materialization. A module edit therefore
//! changes the generated callers without making every caller resolve names again.
use std::collections::{BTreeSet, HashMap};

use super::{
    Analysis, AnalysisCancelled, AnalysisView, Arc, Body, DeclarationFact, Facts, Implementation,
    Import, Job, MemberFact, MemberId, SourceSpan, Symbol, TextRange, Type, WorkingAnalysis, World,
    checkpoint, key,
};

/// Semantic output before any helper is rebound to a runtime script.
pub(super) struct Checked {
    pub body: Body,
    pub facts: Facts,
    pub declarations: Vec<DeclarationFact>,
    pub locals: Arc<[super::ScopedLocal]>,
}

pub(super) struct CachedBody {
    text: Arc<str>,
    extent: TextRange,
    scope: SourceSpan,
    member: MemberId,
    dependencies: Arc<BTreeSet<String>>,
    value: Arc<Checked>,
}

impl CachedBody {
    fn new(
        job: Job<'_>,
        text: Arc<str>,
        dependencies: Arc<BTreeSet<String>>,
        value: Arc<Checked>,
    ) -> Self {
        Self {
            text,
            extent: job.syntax.range(),
            scope: job.part.span(),
            member: job.id,
            dependencies,
            value,
        }
    }
}

impl Implementation<'_> {
    pub(super) fn range(self) -> TextRange {
        match self {
            Self::Block(block) => block.range,
            Self::Expression(expr) => expr.range,
        }
    }
}

pub(super) struct Reuse<'a> {
    previous: Option<&'a Analysis>,
    changed: BTreeSet<String>,
    scopes: HashMap<(SourceSpan, SourceSpan), bool>,
    next: HashMap<SourceSpan, CachedBody>,
    hits: usize,
}

impl<'a> Reuse<'a> {
    pub(super) fn new(
        view: &'a AnalysisView,
        analysis: &WorkingAnalysis,
        world: &World,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, AnalysisCancelled> {
        let previous = view.completed();
        let mut changed = BTreeSet::new();
        if let Some(previous) = previous
            && !world.reed.units.is_empty()
        {
            let old = &previous.world;
            // A source can start or stop shadowing a dependency. The external
            // selection itself invalidates the entire baseline in AnalysisHost.
            for name in analysis.index.scripts.keys() {
                checkpoint(cancelled)?;
                if old.scripts.get(name) != world.scripts.get(name) {
                    changed.insert(name.clone());
                }
            }
            for name in previous.index.scripts.keys() {
                checkpoint(cancelled)?;
                if !analysis.index.scripts.contains_key(name) {
                    changed.insert(name.clone());
                }
            }
            for (name, now) in &world.reed.units {
                checkpoint(cancelled)?;
                if !old.reed.units.get(name).is_some_and(|prior| {
                    prior.span == now.span && prior.module == now.module && prior.names == now.names
                }) {
                    changed.insert(key(name));
                }
            }
            for name in old.reed.units.keys() {
                checkpoint(cancelled)?;
                if !world.reed.units.contains_key(name) {
                    changed.insert(key(name));
                }
            }
        }
        Ok(Self {
            previous,
            changed,
            scopes: HashMap::new(),
            next: HashMap::new(),
            hits: 0,
        })
    }

    fn prior(
        &mut self,
        world: &World,
        job: Job<'_>,
        at: SourceSpan,
        text: &str,
    ) -> Option<&'a CachedBody> {
        let previous = self.previous?;
        let catalog = &previous.world.reed;
        let old = catalog.bodies.get(&at)?;
        let extent = job.syntax.range();
        if extent != old.extent
            || (!std::ptr::eq(old.text.as_ref(), text)
                && old.text.get(extent.start..extent.end)? != text.get(extent.start..extent.end)?)
            || !self.changed.is_disjoint(&old.dependencies)
        {
            return None;
        }
        // Every function in the fragment shares its owner and imports. Pair
        // the two spans because an edit can move a body between fragments.
        let same_scope = self
            .scopes
            .entry((old.scope, job.part.span()))
            .or_insert_with(|| {
                let before = &catalog.scopes[&old.scope];
                let now = job.part.scope(world);
                if before.owner != now.owner || before.imports != now.imports {
                    return false;
                }
                if self.changed.is_empty() {
                    return true;
                }
                // An inherited import records the declaring ancestor at the use.
                // An intermediate script can redirect the lookup on the next edit.
                let imports = before.imports.ordinary.values().map(|import| {
                    let (Import::Owner(owner) | Import::Member(owner, _)) = import;
                    owner.as_str()
                });
                let extensions = before
                    .imports
                    .extensions
                    .values()
                    .flatten()
                    .map(|(owner, _)| owner.as_str());
                let roots = std::iter::once(before.owner.as_str())
                    .chain(imports)
                    .chain(extensions);
                dependencies(&previous.world, roots).is_disjoint(&self.changed)
            });
        same_scope.then_some(old)
    }

    /// All inferred functions within one owner can depend on each other.
    /// Reuse them together, before checking bodies against their results.
    pub(super) fn inferred(
        &mut self,
        world: &World,
        job: Job<'_>,
        at: SourceSpan,
        text: &str,
    ) -> Option<&'a Type> {
        self.prior(world, job, at, text)?;
        let unit = self.previous?.world.reed.units.get(job.part.name())?;
        unit.inferred.get(&at)
    }

    pub(super) fn include_inferred(
        &mut self,
        world: &World,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), AnalysisCancelled> {
        let known = self.changed.len();
        if let Some(previous) = self.previous {
            for (name, unit) in &world.reed.units {
                checkpoint(cancelled)?;
                if let Some(old) = previous.world.reed.units.get(name)
                    && old.inferred != unit.inferred
                {
                    self.changed.insert(key(name));
                }
            }
        }
        // Inference can invalidate scopes checked earlier in this pass.
        if self.changed.len() != known {
            self.scopes.clear();
        }
        Ok(())
    }

    pub(super) fn lookup(
        &mut self,
        world: &World,
        job: Job<'_>,
        member: &MemberFact,
        text: &Arc<str>,
    ) -> Option<Arc<Checked>> {
        let old = self.prior(world, job, member.span, text)?;
        let previous = self.previous?;
        let owner = previous.world.reed.units.get(job.part.name())?;
        let script = &previous.units.get(&owner.id)?.script;
        // An abbreviated event reuses the runtime parameter names from its
        // contract. Renaming a same-width local alias can leave the complete
        // MemberFact and body text unchanged while redirecting a local use.
        if script.members.get(old.member.0)? != member
            || (matches!(
                member.kind,
                super::HirMemberKind::Function { event: true, .. }
            ) && !Arc::ptr_eq(&old.text, text)
                && member.parameters.iter().any(|parameter| {
                    let range = parameter.span.range;
                    old.text.get(range.start..range.end) != text.get(range.start..range.end)
                }))
        {
            return None;
        }
        // Every recorded owner and ancestor is unchanged. Reuse the checked
        // dependency set while retaining only this revision's file and scope.
        self.next.insert(
            member.span,
            CachedBody::new(
                job,
                Arc::clone(text),
                Arc::clone(&old.dependencies),
                Arc::clone(&old.value),
            ),
        );
        self.hits += 1;
        Some(Arc::clone(&old.value))
    }

    pub(super) fn retain(
        &mut self,
        world: &World,
        job: Job<'_>,
        member: &MemberFact,
        text: Arc<str>,
        value: Arc<Checked>,
    ) {
        if !value.facts.diagnostics.is_empty() || member.ty == Type::Error {
            return;
        }
        let mut names = BTreeSet::new();
        for occurrence in value.facts.occurrences.values().flatten() {
            match &occurrence.symbol {
                Symbol::Member { script, .. }
                | Symbol::Enum { script, .. }
                | Symbol::Variant { script, .. }
                | Symbol::Form { script, .. }
                | Symbol::ModEvent { script, .. }
                | Symbol::State { script, .. }
                | Symbol::StateMember { script, .. }
                | Symbol::SelfReceiver { script }
                | Symbol::ParentReceiver { script } => {
                    names.insert(script.clone());
                },
                _ => {},
            }
            include_type(&occurrence.ty, &mut names);
        }
        include_type(&member.ty, &mut names);
        for fact in value.body.nodes.expressions() {
            // A declaration can own the only diagnostic for a failed operation,
            // e.g. a form read without Game.GetFormFromFile. Such an expression
            // has no bound target from which to recover its dependencies.
            if fact.ty == Type::Error {
                return;
            }
            // A generated SDK call has no user-written qualifier occurrence.
            if let folio_hir::ExpressionKind::Call {
                target: Some(target),
                ..
            } = &fact.kind
                && let folio_hir::Dispatch::Global { script } = &target.dispatch
            {
                names.insert(script.clone());
            }
            include_type(&fact.ty, &mut names);
            if let Some(ty) = &fact.conversion {
                include_type(ty, &mut names);
            }
        }
        let dependencies = dependencies(world, names.iter().map(String::as_str));
        self.next.insert(
            member.span,
            CachedBody::new(job, text, Arc::new(dependencies), value),
        );
    }

    pub(super) fn finish(self, world: &mut World) {
        tracing::debug!(
            reused = self.hits,
            cached = self.next.len(),
            "resolved Reed body queries"
        );
        world.reed.bodies = self.next;
    }
}

fn dependencies<'a>(world: &World, names: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let mut dependencies = BTreeSet::new();
    for name in names {
        if !dependencies.insert(key(name)) {
            continue;
        }
        // A missing parent can appear later and shadow an import. Include
        // its name even when the current lineage cannot visit the parent.
        for script in super::super::world::lineage(world, name) {
            if let Some(parent) = &script.parent
                && !dependencies.insert(key(parent))
            {
                break;
            }
        }
    }
    dependencies
}

fn include_type(ty: &Type, names: &mut BTreeSet<String>) {
    match ty {
        Type::Script(name) | Type::Enum { owner: name, .. } => {
            names.insert(name.clone());
        },
        Type::Array(inner) | Type::Nullable(inner) => include_type(inner, names),
        _ => {},
    }
}
