//! Trees needed to select primary scripts are also the analysis inputs.
//! Editing a buffer copies only the small set of live overrides.
use folio_dialect::ParsedSource;
use folio_profiles::{PapyrusDialect, SourceLanguage};
use folio_project_model::SourceFile;

use super::{Arc, BTreeMap, LoadedSourceInput, Path, PathBuf, ResolvedProject};

#[derive(Clone, Default)]
pub(in crate::io) struct ParsedRoots {
    disk: Arc<BTreeMap<PathBuf, ParsedSource>>,
    live: Arc<BTreeMap<PathBuf, ParsedSource>>,
}

impl ParsedRoots {
    pub(super) fn get(&self, path: &Path) -> Option<&ParsedSource> {
        self.live.get(path).or_else(|| self.disk.get(path))
    }

    pub(in crate::io) fn edit<'a>(&self, previous: Option<&'a ResolvedProject>) -> RootParser<'a> {
        RootParser {
            roots: self.clone(),
            previous: previous.map(|project| &project.syntax),
        }
    }
}

/// Only matching trees can cross disk revisions. Dropping the parser releases
/// the borrow of the prior revision, including files no longer in the project.
#[derive(Default)]
pub(in crate::io) struct RootParser<'a> {
    roots: ParsedRoots,
    previous: Option<&'a ParsedRoots>,
}

impl RootParser<'_> {
    pub(in crate::io) fn finish(self) -> ParsedRoots { self.roots }

    pub(in crate::io) fn disk_file(
        &mut self,
        input: &LoadedSourceInput,
        dialect: PapyrusDialect,
    ) -> SourceFile {
        if input.language(dialect) != SourceLanguage::Folio {
            return input.source_file(dialect);
        }
        let path = &input.canonical_path;
        if self
            .roots
            .disk
            .get(path)
            .is_none_or(|old| !same_text(old.text(), &input.text))
        {
            let parsed = self.parse(path, &input.text);
            Arc::make_mut(&mut self.roots.disk).insert(path.clone(), parsed);
        }
        input.folio_providers(self.roots.disk[path].tree())
    }

    pub(super) fn close(&mut self, path: &Path) {
        if self.roots.live.contains_key(path) {
            Arc::make_mut(&mut self.roots.live).remove(path);
        }
    }

    pub(super) fn providers(
        &mut self,
        input: &LoadedSourceInput,
        text: &Arc<str>,
        dialect: PapyrusDialect,
    ) -> SourceFile {
        if input.language(dialect) != SourceLanguage::Folio {
            return input.source_file(dialect);
        }
        let path = &input.canonical_path;
        if let Some(current) = self.roots.live.get(path)
            && same_text(current.text(), text)
        {
            return input.folio_providers(current.tree());
        }
        if self
            .roots
            .disk
            .get(path)
            .is_some_and(|disk| same_text(disk.text(), text))
        {
            self.close(path);
            return input.folio_providers(self.roots.disk[path].tree());
        }
        let parsed = self.parse(path, text);
        Arc::make_mut(&mut self.roots.live).insert(path.clone(), parsed);
        input.folio_providers(self.roots.live[path].tree())
    }

    /// A reload may promote a saved overlay to disk or need the disk text behind it.
    fn parse(&self, path: &Path, text: &Arc<str>) -> ParsedSource {
        if let Some(previous) = self.previous {
            for roots in [&previous.live, &previous.disk] {
                if let Some(source) = roots.get(path)
                    && same_text(source.text(), text)
                {
                    return source.clone();
                }
            }
        }
        ParsedSource::new(Arc::clone(text))
    }
}

pub(super) fn same_text(a: &Arc<str>, b: &Arc<str>) -> bool { Arc::ptr_eq(a, b) || a == b }
