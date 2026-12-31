//! Group uses once per immutable file. A new project view reuses the same
//! groups as its occurrence cache and combines counts before `CodeLens` queries.
use super::{
    Arc, FileId, HashMap, IdeSnapshot, SingleFlight, SourceSpan, Symbol, SymbolKey,
    SymbolOccurrence, cached,
};

type FileGroups = Vec<(Arc<ReferenceKey>, Arc<FileSites>)>;

#[derive(Default)]
pub(super) struct FileOccurrences {
    pub(super) items: SingleFlight<Vec<SymbolOccurrence>>,
    groups: SingleFlight<FileGroups>,
}

/// Parameter labels in other files refer to the same physical declaration.
/// An external parameter has no local span, so use its full callable identity.
#[derive(Eq, Hash, PartialEq)]
enum ReferenceKey {
    Parameter(SourceSpan),
    Symbol(SymbolKey),
}

impl ReferenceKey {
    fn new(symbol: &Symbol, definition: Option<SourceSpan>) -> Self {
        if let Symbol::Parameter { .. } = symbol
            && let Some(at) = definition
        {
            return Self::Parameter(at);
        }
        Self::Symbol(SymbolKey::new(symbol))
    }
}

#[derive(Default)]
struct FileSites {
    uses: usize,
    sites: Vec<(SourceSpan, bool)>,
}

#[derive(Default)]
struct ReferenceList {
    count: usize,
    files: Vec<Arc<FileSites>>,
}

pub(super) struct ReferenceIndex(HashMap<Arc<ReferenceKey>, ReferenceList>);

impl FileOccurrences {
    fn groups(&self, view: &IdeSnapshot, file: FileId) -> Option<&FileGroups> {
        cached(view, &self.groups, || {
            let mut groups = HashMap::<ReferenceKey, FileSites>::new();
            for (i, item) in view.occurrences(file)?.iter().enumerate() {
                if i.is_multiple_of(128) && view.is_cancelled() {
                    return None;
                }
                if matches!(item.symbol, Symbol::Local { .. }) {
                    continue;
                }
                let key = ReferenceKey::new(&item.symbol, item.definition);
                let group = groups.entry(key).or_default();
                let declaration = item.definition == Some(item.span);
                group.uses += usize::from(!declaration);
                group.sites.push((item.span, declaration));
            }
            Some(
                groups
                    .into_iter()
                    .map(|(key, sites)| (Arc::new(key), Arc::new(sites)))
                    .collect(),
            )
        })
    }
}

impl IdeSnapshot {
    fn reference_list(&self, key: &ReferenceKey) -> Option<&ReferenceList> {
        let index = cached(self, &self.cache.references, || {
            let mut index = HashMap::<_, ReferenceList>::new();
            for (&file, cache) in &self.cache.occurrences {
                for (i, (key, sites)) in cache.groups(self, file)?.iter().enumerate() {
                    if i.is_multiple_of(128) && self.is_cancelled() {
                        return None;
                    }
                    let group = index.entry(Arc::clone(key)).or_default();
                    group.count += sites.uses;
                    group.files.push(Arc::clone(sites));
                }
            }
            tracing::debug!(symbols = index.len(), "editor reference index ready");
            Some(ReferenceIndex(index))
        })?;
        index.0.get(key)
    }

    // Locals never escape their physical file. Keep them out of the project
    // index and use the source occurrences for an explicit local query.
    fn local_references<'a>(
        &'a self,
        symbol: &'a Symbol,
        at: SourceSpan,
        include: bool,
    ) -> impl Iterator<Item = SourceSpan> + 'a {
        self.occurrences(at.file)
            .unwrap_or_default()
            .iter()
            .filter(move |item| {
                item.definition == Some(at)
                    && (include || item.span != at)
                    && crate::navigation::same(&item.symbol, symbol)
            })
            .map(|item| item.span)
    }

    pub(crate) fn reference_spans(
        &self,
        symbol: &Symbol,
        definition: Option<SourceSpan>,
        include: bool,
    ) -> Vec<SourceSpan> {
        if !crate::navigation::identifiable(self, symbol, definition) {
            return Vec::new();
        }
        if let Symbol::Local { .. } = symbol {
            return definition
                .map_or_default(|at| self.local_references(symbol, at, include).collect());
        }
        let key = ReferenceKey::new(symbol, definition);
        let Some(list) = self.reference_list(&key) else {
            return Vec::new();
        };
        // Files and occurrences are both indexed in source order.
        let mut result = Vec::with_capacity(list.count + usize::from(include));
        for file in &list.files {
            if self.is_cancelled() {
                return Vec::new();
            }
            result.extend(
                file.sites
                    .iter()
                    .filter_map(|&(span, declaration)| (include || !declaration).then_some(span)),
            );
        }
        result.dedup();
        result
    }

    /// Project member counts do not enumerate either the files or the locations.
    pub fn reference_count(&self, symbol: &Symbol) -> usize {
        let definition = match symbol {
            Symbol::Local { .. } => {
                return crate::definition_of(self, symbol)
                    .map_or(0, |at| self.local_references(symbol, at, false).count());
            },
            Symbol::Parameter { .. } => crate::definition_of(self, symbol),
            _ => None,
        };
        if !crate::navigation::identifiable(self, symbol, definition) {
            return 0;
        }
        let key = ReferenceKey::new(symbol, definition);
        self.reference_list(&key).map_or(0, |list| list.count)
    }
}
