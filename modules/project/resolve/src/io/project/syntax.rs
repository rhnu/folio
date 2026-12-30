//! Trees needed to select primary scripts are also the analysis inputs.
//! Editing a buffer copies only the small set of live overrides.
use folio_dialect::ParsedSource;
use folio_profiles::{PapyrusDialect, SourceLanguage};
use folio_project_model::SourceFile;

use super::{Arc, BTreeMap, LoadedSourceInput, Path, PathBuf};

#[derive(Clone, Default)]
pub(in crate::io) struct ParsedRoots {
    disk: Arc<BTreeMap<PathBuf, ParsedSource>>,
    live: Arc<BTreeMap<PathBuf, ParsedSource>>,
}

impl ParsedRoots {
    pub(super) fn get(&self, path: &Path) -> Option<&ParsedSource> {
        self.live.get(path).or_else(|| self.disk.get(path))
    }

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
            .disk
            .get(path)
            .is_none_or(|old| old.text() != &input.text)
        {
            Arc::make_mut(&mut self.disk)
                .insert(path.clone(), ParsedSource::new(Arc::clone(&input.text)));
        }
        input.folio_providers(self.disk[path].tree())
    }

    pub(super) fn close(&mut self, path: &Path) {
        if self.live.contains_key(path) {
            Arc::make_mut(&mut self.live).remove(path);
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
        if let Some(current) = self.live.get(path)
            && same_text(current.text(), text)
        {
            return input.folio_providers(current.tree());
        }
        if self
            .disk
            .get(path)
            .is_some_and(|disk| same_text(disk.text(), text))
        {
            self.close(path);
            return input.folio_providers(self.disk[path].tree());
        }
        Arc::make_mut(&mut self.live).insert(path.clone(), ParsedSource::new(Arc::clone(text)));
        input.folio_providers(self.live[path].tree())
    }
}

pub(super) fn same_text(a: &Arc<str>, b: &Arc<str>) -> bool { Arc::ptr_eq(a, b) || a == b }
