//! Disposable editor indices bound to one immutable semantic project snapshot.
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, OnceLock},
};

use folio_analysis::{AnalysisCancelled, AnalysisView, SingleFlight};
use folio_hir::{Symbol, SymbolKey};
use folio_papyrus::PapyrusDialect;
use folio_source::{FileId, SourceSpan};

use crate::{DeclarationDocument, Outline, PositionIndex, navigation::SymbolOccurrence};

mod hierarchy;
mod references;
pub(crate) use hierarchy::HierarchyIndex;
use references::{FileOccurrences, ReferenceIndex};

type DeclarationIndex = HashMap<SymbolKey, Vec<SourceSpan>>;
type Declarations = Arc<SingleFlight<DeclarationIndex>>;
type Occurrences = BTreeMap<FileId, Arc<FileOccurrences>>;
type DocumentKey = (String, PapyrusDialect);
type DocumentSlot = Arc<OnceLock<Arc<DeclarationDocument>>>;
type PscDocuments = Mutex<HashMap<DocumentKey, (Arc<str>, DocumentSlot)>>;
type ApiDocuments = Mutex<HashMap<DocumentKey, DocumentSlot>>;

#[derive(Default)]
struct SyntaxCache {
    outline: OnceLock<Arc<Outline>>,
}

struct QueryCache {
    syntax: BTreeMap<FileId, Arc<SyntaxCache>>,
    api: Arc<ApiDocuments>,
    psc: Arc<PscDocuments>,
    occurrences: Occurrences,
    declarations: Declarations,
    references: SingleFlight<ReferenceIndex>,
    hierarchy: SingleFlight<HierarchyIndex>,
    execution: crate::reed::execution::Execution,
}

/// Shares lazy query indices across requests over precisely the same analysis inputs.
/// A request cancellation predicate belongs to its clone, never to the shared cache.
#[derive(Clone)]
pub struct IdeSnapshot {
    pub(crate) analysis: AnalysisView,
    pub(crate) has_source_issues: bool,
    cache: Arc<QueryCache>,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl IdeSnapshot {
    /// Source selection issues block destructive edits even if the script bodies are valid.
    pub fn new(analysis: AnalysisView, has_source_issues: bool) -> Self {
        Self::with_previous(analysis, has_source_issues, None)
    }

    pub fn analysis(&self) -> &AnalysisView { &self.analysis }

    /// Share only indices whose immutable inputs survived the update. File IDs
    /// and revision numbers alone can repeat across different projects.
    pub fn with_previous(
        analysis: AnalysisView,
        has_source_issues: bool,
        previous: Option<&Self>,
    ) -> Self {
        let syntax = analysis
            .file_ids()
            .map(|file| {
                let cache = previous.and_then(|old| {
                    let shared = match analysis.language(file)? {
                        folio_hir::SourceLanguage::Papyrus(_) => {
                            Arc::ptr_eq(&old.analysis.parse(file)?, &analysis.parse(file)?)
                        },
                        folio_hir::SourceLanguage::Reed => Arc::ptr_eq(
                            &old.analysis.reed_parse(file)?,
                            &analysis.reed_parse(file)?,
                        ),
                    };
                    shared.then(|| Arc::clone(&old.cache.syntax[&file]))
                });
                (file, cache.unwrap_or_default())
            })
            .collect();
        let same_api = previous.filter(|old| {
            std::ptr::eq(
                old.analysis.external_declarations(),
                analysis.external_declarations(),
            )
        });
        let (mut occurrences, declarations) =
            previous.map_or_default(|old| old.shared_bindings(&analysis, same_api.is_some()));
        for file in analysis.file_ids() {
            occurrences.entry(file).or_default();
        }
        Self {
            analysis,
            has_source_issues,
            cache: Arc::new(QueryCache {
                syntax,
                api: same_api.map_or_default(|old| Arc::clone(&old.cache.api)),
                psc: same_api.map_or_default(|old| Arc::clone(&old.cache.psc)),
                occurrences,
                declarations,
                references: SingleFlight::default(),
                hierarchy: SingleFlight::default(),
                execution: crate::reed::execution::Execution::default(),
            }),
            cancelled: Arc::new(|| false),
        }
    }

    /// Consider only previously queried files. Reed supplies physical bindings
    /// for every owner in a file. Papyrus also consults the project declaration
    /// index for types and named arguments, so hold those entries until it matches.
    fn shared_bindings(&self, next: &AnalysisView, same_api: bool) -> (Occurrences, Declarations) {
        let mut retained = Occurrences::new();
        let mut papyrus = Vec::new();
        for (&file, cache) in &self.cache.occurrences {
            if cache.items.get().is_none() {
                continue;
            }
            if let Some(before) = self.analysis.cached_reed_occurrences(file) {
                if next.cached_reed_occurrences(file) == Some(before) {
                    retained.insert(file, Arc::clone(cache));
                }
            } else if same_api
                && let Some(before) = self.analysis.cached_hir(file)
                && let Some(after) = next.cached_hir(file)
                && Arc::ptr_eq(before, after)
            {
                papyrus.push((file, cache));
            }
        }
        if same_api
            && (!papyrus.is_empty() || self.cache.declarations.get().is_some())
            && self.same_definitions(next, &retained)
        {
            retained.extend(
                papyrus
                    .into_iter()
                    .map(|(file, cache)| (file, Arc::clone(cache))),
            );
            (retained, Arc::clone(&self.cache.declarations))
        } else {
            (retained, Arc::default())
        }
    }

    fn same_definitions(&self, next: &AnalysisView, shared_reed: &Occurrences) -> bool {
        self.analysis.file_ids().eq(next.file_ids())
            && next.file_ids().all(|file| {
                // A module and a script can share their name and byte range,
                // but they do not share the same declaration identity.
                if self.analysis.language(file) != next.language(file) {
                    return false;
                }
                if matches!(next.language(file), Some(folio_hir::SourceLanguage::Reed)) {
                    // The same syntax can inherit a different runtime symbol.
                    // Compare resolved declarations unless all bindings matched.
                    return shared_reed.contains_key(&file)
                        || self
                            .analysis
                            .cached_reed_occurrences(file)
                            .zip(next.cached_reed_occurrences(file))
                            .is_some_and(|(before, after)| {
                                let declared =
                                    |item: &&folio_analysis::ReedOccurrence| item.declaration;
                                before
                                    .iter()
                                    .filter(declared)
                                    .eq(after.iter().filter(declared))
                            });
                }
                self.analysis
                    .cached_hir(file)
                    .zip(next.cached_hir(file))
                    .is_some_and(|(before, after)| {
                        Arc::ptr_eq(before, after)
                            || (before.name == after.name
                                && before.declarations == after.declarations)
                    })
            })
    }

    /// Adds cooperative cancellation while keeping every completed immutable index shared.
    #[must_use]
    pub fn with_cancellation(&self, cancelled: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            cancelled,
            ..self.clone()
        }
    }

    pub fn is_cancelled(&self) -> bool { (self.cancelled)() }

    /// Check speculative edits with the same cancellation scope as the request.
    pub(crate) fn preview(&self, replacements: BTreeMap<FileId, Arc<str>>) -> Option<Self> {
        let analysis = self
            .analysis
            .preview(replacements, || self.is_cancelled())?;
        analysis.try_warm_semantics(|| self.is_cancelled()).ok()?;
        Some(
            Self::with_previous(analysis, self.has_source_issues, Some(self))
                .with_cancellation(Arc::clone(&self.cancelled)),
        )
    }

    pub fn positions(&self, file: FileId) -> Option<PositionIndex<'_>> {
        Some(PositionIndex {
            text: self.analysis.text(file)?,
            lines: self.analysis.line_index(file)?,
        })
    }

    /// The caller has checked that the outline describes this exact text and dialect.
    pub fn seed_outline(&self, file: FileId, outline: Arc<Outline>) {
        if let Some(cache) = self.cache.syntax.get(&file) {
            drop(cache.outline.set(outline));
        }
    }

    pub fn outline(&self, file: FileId) -> Option<Arc<Outline>> { self.outline_ref(file).cloned() }

    pub(crate) fn outline_ref(&self, file: FileId) -> Option<&Arc<Outline>> {
        let cell = &self.cache.syntax.get(&file)?.outline;
        if self.is_cancelled() {
            return None;
        }
        if let Some(outline) = cell.get() {
            return Some(outline);
        }
        let symbols = if let Some(parse) = self.analysis.reed_parse(file) {
            crate::reed::outline(&parse)
        } else {
            crate::symbols::outline(&self.analysis.parse(file)?.syntax())
        };
        Some(cell.get_or_init(|| Arc::new(Outline::new(symbols))))
    }

    /// Render recovered API facts once per selected script and dialect. Project
    /// provenance belongs to the client presentation and can change independently.
    ///
    /// # Panics
    /// Panics if another thread panicked while accessing this snapshot's API cache.
    pub fn declaration_document(
        &self,
        name: &str,
        dialect: PapyrusDialect,
    ) -> Option<Arc<DeclarationDocument>> {
        let script = self.analysis.external_script(name)?;
        let slot = Arc::clone(
            self.cache
                .api
                .lock()
                .expect("API cache lock")
                .entry((script.name.clone(), dialect))
                .or_default(),
        );
        Some(Arc::clone(slot.get_or_init(|| {
            Arc::new(crate::presentation::render_document(script, dialect))
        })))
    }

    /// Index each selected dependency lazily. Navigation needs the exact source
    /// buffer, since comments can move a declaration without changing its API.
    ///
    /// # Panics
    /// Panics if another thread panicked while accessing this snapshot's PSC cache.
    pub fn psc_document(
        &self,
        owner: &str,
        text: Arc<str>,
        dialect: PapyrusDialect,
    ) -> Arc<DeclarationDocument> {
        let key = (owner.to_ascii_lowercase(), dialect);
        // Replace the slot on edit. Concurrent readers of the same revision
        // share its parse without holding the map lock during indexing.
        let slot = {
            let mut cache = self.cache.psc.lock().expect("PSC cache lock");
            let entry = cache
                .entry(key)
                .or_insert_with(|| (Arc::clone(&text), DocumentSlot::default()));
            if !Arc::ptr_eq(&entry.0, &text) && entry.0 != text {
                *entry = (Arc::clone(&text), DocumentSlot::default());
            }
            Arc::clone(&entry.1)
        };
        Arc::clone(
            slot.get_or_init(|| Arc::new(crate::external::psc_document(owner, text, dialect))),
        )
    }

    fn declarations(&self) -> Option<&DeclarationIndex> {
        cached(self, &self.cache.declarations, || {
            let mut index = DeclarationIndex::default();
            for file in self.analysis.file_ids() {
                if self.is_cancelled() {
                    return None;
                }
                if self.analysis.language(file) == Some(folio_hir::SourceLanguage::Reed) {
                    for item in self
                        .analysis
                        .reed_occurrences(file)
                        .iter()
                        .filter(|item| item.declaration)
                    {
                        index
                            .entry(SymbolKey::new(&item.symbol))
                            .or_default()
                            .push(item.span);
                    }
                    continue;
                }
                let Some(script) = self.analysis.hir(file) else {
                    continue;
                };
                if let Some(name) = &script.name {
                    index
                        .entry(SymbolKey::new(&Symbol::Script(name.text.clone())))
                        .or_default()
                        .push(name.span);
                }
                for item in &script.declarations {
                    index
                        .entry(SymbolKey::new(&item.symbol))
                        .or_default()
                        .push(item.span);
                }
            }
            for spans in index.values_mut() {
                spans.sort_by_key(|span| (span.file, span.range.start));
                spans.dedup();
            }
            tracing::debug!(symbols = index.len(), "editor declaration index ready");
            Some(index)
        })
    }

    pub(crate) fn definitions(&self, symbol: &Symbol) -> Option<&[SourceSpan]> {
        let index = self.declarations()?;
        Some(
            index
                .get(&SymbolKey::new(symbol))
                .map_or(&[], Vec::as_slice),
        )
    }

    pub(crate) fn script_definition(&self, name: &str) -> Option<SourceSpan> {
        self.definitions(&Symbol::Script(name.into()))?
            .first()
            .copied()
    }

    pub(crate) fn occurrences(&self, file: FileId) -> Option<&[SymbolOccurrence]> {
        let cell = self.cache.occurrences.get(&file)?;
        cached(self, &cell.items, || {
            crate::navigation::collect_occurrences(self, file)
        })
        .map(Vec::as_slice)
    }

    pub(crate) fn hierarchy(&self) -> Option<&HierarchyIndex> {
        cached(self, &self.cache.hierarchy, || HierarchyIndex::build(self))
    }

    pub(crate) fn execution(&self) -> &crate::reed::execution::Execution { &self.cache.execution }
}

/// One builder per index. References depend on occurrences, which may consult
/// declarations. The reverse dependencies would re-enter an unfinished query.
fn cached<'a, T>(
    view: &IdeSnapshot,
    cell: &'a SingleFlight<T>,
    build: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    cell.warm(&|| view.is_cancelled(), || build().ok_or(AnalysisCancelled))
        .ok()
}

#[cfg(test)]
mod tests;
