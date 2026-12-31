//! Physical input positions shared by editor revisions. A targeted source
//! refresh replaces bytes in place and never changes dependency inputs.
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

use folio_format_declarations::DeclarationBundle;

use super::{Arc, BTreeMap, InputSnapshot, LoadError, LoadedProject, Path, PathBuf, decode_source};

type DecodedSource = Arc<OnceLock<Result<Arc<str>, String>>>;

pub(super) struct EditorInputs {
    /// Reed primaries and PSC buffers used for the initial selection.
    pub(super) initial: Arc<BTreeMap<PathBuf, Arc<str>>>,
    files: OnceLock<HashMap<PathBuf, usize>>,
    /// Relative path to declaration position, built only for edited PSC directories.
    scripts: Vec<OnceLock<Option<HashMap<PathBuf, usize>>>>,
    /// The same physical PSC can be included with different encodings.
    by_occurrence: Mutex<HashMap<(usize, usize), DecodedSource>>,
}

impl EditorInputs {
    pub(super) fn new(initial: Arc<BTreeMap<PathBuf, Arc<str>>>, dependencies: usize) -> Self {
        Self {
            initial,
            files: OnceLock::new(),
            scripts: (0..dependencies).map(|_| OnceLock::new()).collect(),
            by_occurrence: Mutex::default(),
        }
    }

    pub(super) fn file<'a>(
        &self,
        loaded: &'a LoadedProject,
        path: &Path,
    ) -> Option<(usize, &'a InputSnapshot)> {
        let files = self.files.get_or_init(|| {
            let mut files = HashMap::new();
            for (index, snapshot) in loaded.input_snapshots.iter().enumerate() {
                if let InputSnapshot::File { path, .. } = snapshot {
                    files.entry(path.clone()).or_insert(index);
                }
            }
            files
        });
        let &index = files.get(path)?;
        Some((index, &loaded.input_snapshots[index]))
    }

    /// A PSC overlay can only replace a script from this occurrence's original bundle.
    /// The same stem in a different subdirectory must never identify that script.
    pub(super) fn script_positions(
        &self,
        index: usize,
        root: &Path,
        original: &DeclarationBundle,
    ) -> Result<&HashMap<PathBuf, usize>, LoadError> {
        self.scripts[index]
            .get_or_init(|| {
                let mut positions = HashMap::with_capacity(original.scripts.len());
                for (position, script) in original.scripts.iter().enumerate() {
                    let source = script.source.as_ref()?;
                    if positions
                        .insert(PathBuf::from(&source.path), position)
                        .is_some()
                    {
                        return None;
                    }
                }
                Some(positions)
            })
            .as_ref()
            .ok_or_else(|| LoadError::InvalidPath {
                path: root.to_owned(),
                reason: "PSC dependency requires a unique source path for every script",
            })
    }

    /// Buffers never enter the disk cache. Decoding a new file must not hold
    /// the lookup lock while unrelated editor requests read other documents.
    pub(super) fn dependency_text(
        &self,
        loaded: &LoadedProject,
        index: usize,
        path: &Path,
    ) -> Result<Arc<str>, LoadError> {
        let Some((position, InputSnapshot::File { bytes, .. })) = self.file(loaded, path) else {
            return Err(LoadError::InputChanged(path.to_owned()));
        };
        let slot = {
            let mut cache = self.by_occurrence.lock().expect("PSC text cache poisoned");
            Arc::clone(cache.entry((index, position)).or_default())
        };
        let encoding = loaded.root.manifest.dependencies[index].encoding;
        slot.get_or_init(|| decode_source(bytes, encoding).map(Arc::from))
            .clone()
            .map_err(|reason| LoadError::SourceDeclarations {
                path: path.to_owned(),
                reason,
            })
    }
}
