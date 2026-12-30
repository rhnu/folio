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
}

pub(super) struct CachedBody {
    text: Arc<str>,
    extent: TextRange,
    scope: usize,
    member: MemberId,
    dependencies: BTreeSet<String>,
    value: Arc<Checked>,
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
    pub next: HashMap<SourceSpan, CachedBody>,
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
            for name in analysis
                .index
                .scripts
                .keys()
                .chain(previous.index.scripts.keys())
            {
                checkpoint(cancelled)?;
                if old.scripts.get(name) != world.scripts.get(name) {
                    changed.insert(name.clone());
                }
            }
            for name in world.reed.units.keys().chain(old.reed.units.keys()) {
                checkpoint(cancelled)?;
                let old = old.reed.units.get(name);
                let now = world.reed.units.get(name);
                if !matches!((old,now),(Some(a),Some(b)) if a.span==b.span && a.module==b.module && a.names==b.names)
                {
                    changed.insert(key(name));
                }
            }
        }
        Ok(Self {
            previous,
            changed,
            next: HashMap::new(),
            hits: 0,
        })
    }

    fn prior(
        &self,
        world: &World,
        job: Job<'_>,
        at: SourceSpan,
        text: &str,
    ) -> Option<&'a CachedBody> {
        let previous = self.previous?;
        let catalog = &previous.world.reed;
        let old = catalog.bodies.get(&at)?;
        let scope = catalog.scopes.get(old.scope)?;
        let now = &world.reed.scopes[job.part.scope];
        let extent = job.syntax.range();
        if scope.owner != now.owner
            || scope.imports != now.imports
            || extent != old.extent
            || old.text.get(extent.start..extent.end)? != text.get(extent.start..extent.end)?
            || !self.changed.is_disjoint(&old.dependencies)
        {
            return None;
        }
        Some(old)
    }

    /// All inferred functions within one owner can depend on each other.
    /// Reuse them together, before checking bodies against their results.
    pub(super) fn inferred(
        &self,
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
        Ok(())
    }

    pub(super) fn lookup(
        &mut self,
        world: &World,
        job: Job<'_>,
        member: &MemberFact,
        text: &str,
    ) -> Option<Arc<Checked>> {
        let old = self.prior(world, job, member.span, text)?;
        let previous = self.previous?;
        let owner = previous.world.reed.units.get(job.part.name())?;
        let script = &previous.units.get(&owner.id)?.script;
        if script.members.get(old.member.0)? != member {
            return None;
        }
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
        let mut names = BTreeSet::from([job.part.name().to_owned()]);
        // An inherited import records the declaring ancestor in its occurrence.
        // A change anywhere from the lookup root to that ancestor can redirect it.
        for import in world.reed.scopes[job.part.scope].imports.values() {
            let (Import::Owner(owner) | Import::Member(owner, _)) = import;
            names.insert(owner.clone());
        }
        for occurrence in value.facts.occurrences.values().flatten() {
            match &occurrence.symbol {
                Symbol::Member { script, .. }
                | Symbol::Enum { script, .. }
                | Symbol::Variant { script, .. }
                | Symbol::Form { script, .. }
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
            // A generated SDK call has no user-written qualifier occurrence.
            if let folio_hir::ExpressionKind::Call {
                target: Some(target),
                ..
            } = &fact.kind
                && let folio_hir::Dispatch::Global { script } = &target.dispatch
            {
                names.insert(script.clone());
            }
            include_type(fact.result_type(), &mut names);
        }
        let mut dependencies = BTreeSet::new();
        for name in names {
            dependencies.insert(key(&name));
            for parent in super::super::world::lineage(world, &name) {
                dependencies.insert(key(&parent.name));
            }
        }
        self.next.insert(
            member.span,
            CachedBody {
                text,
                extent: job.syntax.range(),
                scope: job.part.scope,
                member: job.id,
                dependencies,
                value,
            },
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

fn include_type(ty: &Type, names: &mut BTreeSet<String>) {
    match ty {
        Type::Script(name) | Type::Enum { owner: name, .. } => {
            names.insert(name.clone());
        },
        Type::Array(inner) | Type::Nullable(inner) => include_type(inner, names),
        _ => {},
    }
}
