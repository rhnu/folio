//! Immutable provider selections and source buffers for one project revision.
use std::borrow::Cow;

use folio_declaration_tools::{GenerationOptions, SourceInput, generate};
use folio_format_declarations::semantic_digest;
use folio_profiles::SourceLanguage;
use folio_project_model::{CompilationContext, Metadata, ScriptProvider, ScriptSelection};

use super::{
    Arc, BTreeMap, BTreeSet, DependencyKind, InputSnapshot, LoadError, LoadedProject,
    LoadedSourceInput, Path, PathBuf, SourceId, decode_source, dependencies::declared_scripts,
    graph, relative_portable,
};

mod inputs;
mod refresh;
mod syntax;
use inputs::EditorInputs;
pub(super) use syntax::{ParsedRoots, RootParser};

/// The project, declaration environment and source buffers which produced these selections.
/// A body edit can share both the disk load and the provider selection.
#[derive(Clone)]
pub struct ResolvedProject {
    disk: Arc<Selection>,
    current: Arc<Selection>,
    overlays: Arc<BTreeMap<PathBuf, Arc<str>>>,
    syntax: ParsedRoots,
    editor: Arc<EditorInputs>,
}

/// Issued only for a verified disk load that never escaped as a mutable `LoadedProject`.
struct Capture {
    start: PathBuf,
    explicit: Option<PathBuf>,
}

struct Selection {
    capture: Option<Capture>,
    loaded: LoadedProject,
    providers: Arc<Providers>,
    roots: Arc<BTreeMap<PathBuf, usize>>,
}

/// Keep only positions and counts alongside the resolver's sorted, unique script keys.
/// Both source refreshes and live edits can retain the entire selection.
struct Providers {
    metadata: Metadata,
    root_scripts: Vec<usize>,
    dependency_counts: Vec<usize>,
}

impl Selection {
    fn new(loaded: LoadedProject) -> Result<Self, LoadError> {
        let mut roots = BTreeMap::new();
        for (index, input) in loaded.source_inputs.iter().enumerate() {
            if roots.insert(input.canonical_path.clone(), index).is_some() {
                return Err(LoadError::InvalidPath {
                    path: input.canonical_path.clone(),
                    reason: "the same source was included more than once by the project or its Reed dependencies",
                });
            }
        }
        let metadata = graph::resolve(&loaded.root, &loaded.dependencies)
            .map_err(|cause| LoadError::Resolve(Box::new(cause)))?;
        let mut root_scripts = Vec::new();
        let mut dependency_counts = vec![0; loaded.dependencies.len()];
        for (position, selection) in metadata.scripts.iter().enumerate() {
            match selection.selected.package.source {
                SourceId::Project => root_scripts.push(position),
                SourceId::Dependency { index, .. } => dependency_counts[index] += 1,
            }
        }
        Ok(Self {
            capture: None,
            roots: Arc::new(roots),
            loaded,
            providers: Arc::new(Providers {
                metadata,
                root_scripts,
                dependency_counts,
            }),
        })
    }
}

impl LoadedProject {
    /// Select complete scripts after all root and API inputs have been collected.
    ///
    /// # Errors
    /// Reports inconsistent inputs, script conflicts and incompatible declarations.
    pub fn resolve(self) -> Result<ResolvedProject, LoadError> {
        self.resolve_with_buffers(BTreeMap::new())
    }

    pub(super) fn resolve_with_buffers(
        self,
        buffers: BTreeMap<PathBuf, Arc<str>>,
    ) -> Result<ResolvedProject, LoadError> {
        let dialect = self.root.manifest.compilation.dialect();
        let mut syntax = RootParser::default();
        for input in &self.source_inputs {
            if input.language(dialect) == SourceLanguage::Reed {
                syntax.disk_file(input, dialect);
            }
        }
        self.resolve_editor(buffers, syntax)
    }

    pub(super) fn resolve_editor(
        mut self,
        buffers: BTreeMap<PathBuf, Arc<str>>,
        mut syntax: RootParser<'_>,
    ) -> Result<ResolvedProject, LoadError> {
        if !buffers.is_empty() {
            let dialect = self.root.manifest.compilation.dialect();
            for (index, input) in self.source_inputs.iter().enumerate() {
                if let Some(text) = buffers.get(&input.canonical_path)
                    && input.language(dialect) == SourceLanguage::Reed
                {
                    let entry = self
                        .root
                        .source_files
                        .get_mut(index)
                        .filter(|entry| entry.path == input.display_path)
                        .ok_or_else(|| LoadError::InputChanged(input.canonical_path.clone()))?;
                    *entry = syntax.providers(input, text, dialect);
                }
            }
            update_module_digests(&mut self, &buffers);
        }
        self.select(buffers, None, syntax.finish())
    }

    pub(super) fn resolve_capture(
        self,
        start: &Path,
        explicit: Option<&Path>,
        syntax: ParsedRoots,
    ) -> Result<ResolvedProject, LoadError> {
        self.select(
            BTreeMap::new(),
            Some(Capture {
                start: start.to_owned(),
                explicit: explicit.map(Path::to_owned),
            }),
            syntax,
        )
    }

    fn select(
        self,
        buffers: BTreeMap<PathBuf, Arc<str>>,
        capture: Option<Capture>,
        syntax: ParsedRoots,
    ) -> Result<ResolvedProject, LoadError> {
        let mut selection = Selection::new(self)?;
        selection.capture = capture;
        let disk = Arc::new(selection);
        let initial = Arc::new(buffers);
        let dependencies = disk.loaded.dependencies.len();
        Ok(ResolvedProject {
            current: Arc::clone(&disk),
            disk,
            overlays: Arc::clone(&initial),
            syntax,
            editor: Arc::new(EditorInputs::new(initial, dependencies)),
        })
    }
}

impl ResolvedProject {
    #[must_use]
    pub fn shares_disk_with(&self, other: &Self) -> bool { Arc::ptr_eq(&self.disk, &other.disk) }

    /// Only an immutable loader capture with no overlays can reuse a previous
    /// build's validation before projecting the source and declaration inputs.
    #[must_use]
    pub fn is_disk_capture(&self) -> bool {
        self.current.capture.is_some() && self.overlays.is_empty()
    }

    /// Reuse only an API identity computed from this immutable load. An editor
    /// cache or a caller-supplied bundle can carry independently modified data.
    #[must_use]
    pub fn captured_api_digest(&self, index: usize) -> Option<&str> {
        self.current.capture.as_ref()?;
        match &self.loaded().dependencies.get(index)?.source_id {
            SourceId::Dependency { digest, .. } => Some(digest),
            SourceId::Project => None,
        }
    }

    /// Return the original selection when every physical input still matches.
    /// Buffers and publicly constructed selections need an independent disk
    /// selection for the caller to compare against its planned output.
    ///
    /// # Errors
    /// Reports changed inputs, redirects, invalid output paths and I/O failures.
    pub fn confirmed_disk(&self) -> Result<Cow<'_, Self>, LoadError> {
        let loaded = self.loaded();
        let manifest = Path::new(&loaded.root_key);
        let Some(base) = manifest.parent() else {
            return Err(LoadError::InvalidPath {
                path: manifest.to_owned(),
                reason: "manifest has no parent directory",
            });
        };
        let Some(origin) = self
            .current
            .capture
            .as_ref()
            .filter(|_| self.overlays.is_empty())
        else {
            let disk = super::load_and_resolve_with_home(base, None, &loaded.folio_home)?;
            return Ok(Cow::Owned(disk));
        };
        if super::discover(&origin.start, origin.explicit.as_deref())? != manifest {
            return Err(LoadError::InputChanged(manifest.to_owned()));
        }
        // Recheck mutable path constraints which byte equality alone cannot prove.
        let settings = &loaded.root.manifest;
        super::validate_workspace_directory(base, &settings.source_path.value, true)?;
        super::validate_workspace_directory(base, &settings.output_path.value, false)?;
        for snapshot in &loaded.input_snapshots {
            if let InputSnapshot::Probe { path, .. } = snapshot {
                loaded.folio_home.contained(path)?;
            }
        }
        super::verify_snapshots(&loaded.input_snapshots)?;
        Ok(Cow::Borrowed(self))
    }

    /// Disk sources exclude unsaved files introduced solely by a live buffer.
    #[must_use]
    pub fn disk_sources(&self) -> &[LoadedSourceInput] { &self.disk.loaded.source_inputs }

    #[must_use]
    pub fn disk_source(&self, path: &Path) -> Option<&LoadedSourceInput> {
        Some(&self.disk_sources()[*self.disk.roots.get(path)?])
    }

    /// Current root text, including buffers that introduced a new source.
    #[must_use]
    pub fn root_text(&self, path: &Path) -> Option<&Arc<str>> {
        let index = *self.current.roots.get(path)?;
        Some(self.source_text(&self.loaded().source_inputs[index]))
    }

    /// Returns the immutable syntax used to select this revision's Reed scripts.
    #[must_use]
    pub fn reed_source(&self, path: &Path) -> Option<&folio_reed::ParsedSource> {
        self.syntax.get(path)
    }

    fn ordinary_root(&self, path: &Path) -> bool {
        self.disk.roots.contains_key(path)
            && !self
                .disk
                .loaded
                .dependencies
                .iter()
                .any(|dependency| path.starts_with(&dependency.canonical_path))
    }

    /// A body edit can keep the current selection, including a previous
    /// primary rename. Source ranges also belong to provider metadata.
    fn update_root(
        &self,
        path: &Path,
        text: Option<&Arc<str>>,
        syntax: &mut RootParser<'_>,
    ) -> bool {
        let Some(text) = text.or_else(|| self.disk_source(path).map(|source| &source.text)) else {
            syntax.close(path);
            return false;
        };
        let Some(&index) = self.current.roots.get(path) else {
            return false;
        };
        let input = &self.loaded().source_inputs[index];
        let dialect = self.context().dialect();
        if input.language(dialect) == SourceLanguage::Reed
            && !syntax::same_text(self.source_text(input), text)
            && self.loaded().root.source_files.get(index)
                != Some(&syntax.providers(input, text, dialect))
        {
            return false;
        }
        !self
            .disk
            .loaded
            .dependencies
            .iter()
            .any(|dep| path.starts_with(&dep.canonical_path))
    }

    #[must_use]
    pub fn loaded(&self) -> &LoadedProject { &self.current.loaded }

    #[must_use]
    pub fn metadata(&self) -> &Metadata { &self.current.providers.metadata }

    /// Root primaries in deterministic output order, independent of the size of the SDK.
    pub fn root_scripts(&self) -> impl ExactSizeIterator<Item = &ScriptSelection> {
        let providers = &self.current.providers;
        providers
            .root_scripts
            .iter()
            .map(|&position| &providers.metadata.scripts[position])
    }

    /// Count only scripts selected from this manifest occurrence, excluding shadowed APIs.
    #[must_use]
    pub fn dependency_script_count(&self, index: usize) -> usize {
        self.current
            .providers
            .dependency_counts
            .get(index)
            .copied()
            .unwrap_or(0)
    }

    /// Find a whole-script selection with the same case folding as the resolver.
    #[must_use]
    pub fn script_selection(&self, name: &str) -> Option<&ScriptSelection> {
        let scripts = &self.metadata().scripts;
        let key = name.to_ascii_lowercase();
        let position = scripts
            .binary_search_by(|entry| entry.script.cmp(&key))
            .ok()?;
        Some(&scripts[position])
    }

    #[must_use]
    pub fn context(&self) -> &CompilationContext { &self.loaded().root.manifest.compilation }

    /// Editor buffers have priority over disk text for this generation only.
    #[must_use]
    pub fn source_text<'a>(&'a self, source: &'a LoadedSourceInput) -> &'a Arc<str> {
        self.overlays
            .get(&source.canonical_path)
            .unwrap_or(&source.text)
    }

    /// Replace all open buffers without reading disk. Only changes to provider inputs
    /// require rebuilding the selection from the original disk revision.
    ///
    /// # Errors
    /// Reports invalid new roots, missing input snapshots and invalid unsaved dependency APIs.
    pub fn with_overlays(&self, buffers: BTreeMap<PathBuf, Arc<str>>) -> Result<Self, LoadError> {
        self.apply_buffers(buffers, None)
    }

    /// Reapply live text to a new disk revision. A prior selection is valid only
    /// on the same disk revision, but matching syntax is independent of selection.
    ///
    /// # Errors
    /// Returns the same input and selection errors as [`Self::with_overlays`].
    pub fn rebase_overlays(
        &self,
        buffers: BTreeMap<PathBuf, Arc<str>>,
        previous: &Self,
    ) -> Result<Self, LoadError> {
        if previous.shares_disk_with(self) {
            previous.with_overlays(buffers)
        } else {
            self.apply_buffers(buffers, Some(previous))
        }
    }

    fn apply_buffers(
        &self,
        buffers: BTreeMap<PathBuf, Arc<str>>,
        previous: Option<&Self>,
    ) -> Result<Self, LoadError> {
        // Unrelated edits must not regenerate the same live PSC dependencies.
        let mut syntax = self.syntax.edit(previous);
        let mut unchanged = true;
        for (path, text) in &buffers {
            if self
                .overlays
                .get(path)
                .is_none_or(|old| !syntax::same_text(old, text))
            {
                unchanged &= self.update_root(path, Some(text), &mut syntax);
            }
        }
        for path in self
            .overlays
            .keys()
            .filter(|path| !buffers.contains_key(*path))
        {
            unchanged &= self.update_root(path, None, &mut syntax);
        }
        if unchanged {
            return Ok(Self {
                overlays: Arc::new(buffers),
                syntax: syntax.finish(),
                ..self.clone()
            });
        }
        let mut loaded = Cow::Borrowed(&self.disk.loaded);
        if !buffers.is_empty() || !self.editor.initial.is_empty() {
            apply_root_overlays(
                &mut loaded,
                &self.disk.roots,
                &buffers,
                &self.editor.initial,
                &mut syntax,
            )?;
            apply_dependency_overlays(&mut loaded, &buffers, &self.editor)?;
            if loaded.source_inputs.iter().any(|input| {
                input.package_key != loaded.root_key
                    && buffers.get(&input.canonical_path)
                        != self.editor.initial.get(&input.canonical_path)
            }) {
                update_module_digests(loaded.to_mut(), &buffers);
            }
        }
        let current = match loaded {
            Cow::Borrowed(_) => Arc::clone(&self.disk),
            Cow::Owned(loaded) => Arc::new(Selection::new(loaded)?),
        };
        Ok(Self {
            disk: Arc::clone(&self.disk),
            current,
            overlays: Arc::new(buffers),
            syntax: syntax.finish(),
            editor: Arc::clone(&self.editor),
        })
    }

    /// Resolve direct PSC dependencies only. Historical paths in declaration files have no
    /// relationship to the source tree on this machine.
    #[must_use]
    pub fn declaration_path(&self, provider: &ScriptProvider) -> Option<PathBuf> {
        let SourceId::Dependency {
            index,
            kind: DependencyKind::Psc,
            ..
        } = provider.package.source
        else {
            return None;
        };
        let dependency = self.loaded().dependencies.get(index)?;
        let path = provider.declaration.as_ref()?.source_path.as_ref()?;
        Some(dependency.canonical_path.join(path))
    }

    /// Look up a selected dependency source in the same revision used for type checking.
    ///
    /// # Errors
    /// Reports a missing or undecodable direct PSC snapshot.
    pub fn declaration_source(
        &self,
        owner: &str,
    ) -> Result<Option<(PathBuf, Arc<str>)>, LoadError> {
        let Some((path, index)) = self.dependency_location(owner) else {
            return Ok(None);
        };
        let text = match self.overlays.get(&path) {
            Some(text) => Arc::clone(text),
            None => self
                .editor
                .dependency_text(&self.disk.loaded, index, &path)?,
        };
        Ok(Some((path, text)))
    }

    fn dependency_location(&self, owner: &str) -> Option<(PathBuf, usize)> {
        let provider = &self.script_selection(owner)?.selected;
        let SourceId::Dependency { index, .. } = provider.package.source else {
            return None;
        };
        Some((self.declaration_path(provider)?, index))
    }

    /// Check both the disk snapshot and the live declaration when closing a PSC buffer.
    /// A saved overlay can match the file while the retained disk revision is still older.
    #[must_use]
    pub fn dependency_matches_disk(&self, owner: &str) -> bool {
        let Some((path, index)) = self.dependency_location(owner) else {
            return false;
        };
        let loaded = &self.disk.loaded;
        let snapshot = self.editor.file(loaded, &path);
        snapshot.is_some_and(|(_, s)| super::verify_snapshots(std::slice::from_ref(s)).is_ok())
            && self.overlays.get(&path).is_none_or(|text| {
                self.editor
                    .dependency_text(loaded, index, &path)
                    .is_ok_and(|disk| disk == *text)
            })
    }
}

fn apply_root_overlays(
    loaded: &mut Cow<'_, LoadedProject>,
    roots: &BTreeMap<PathBuf, usize>,
    buffers: &BTreeMap<PathBuf, Arc<str>>,
    initial: &BTreeMap<PathBuf, Arc<str>>,
    syntax: &mut RootParser<'_>,
) -> Result<(), LoadError> {
    let Some(base) = Path::new(&loaded.root_key).parent() else {
        return Err(LoadError::InvalidPath {
            path: PathBuf::from(&loaded.root_key),
            reason: "manifest has no parent directory",
        });
    };
    let base = base.to_owned();
    let manifest = &loaded.root.manifest;
    let declared = base.join(&manifest.source_path.value);
    let directory = loaded
        .input_snapshots
        .iter()
        .find_map(|snapshot| match snapshot {
            InputSnapshot::Resolution {
                path,
                canonical_path,
            } if path == &declared => Some(canonical_path.clone()),
            _ => None,
        })
        .unwrap_or(declared);
    let dialect = manifest.compilation.dialect();
    let closed = initial.keys().filter(|path| !buffers.contains_key(*path));
    for path in buffers.keys().chain(closed) {
        if let Some(&index) = roots.get(path) {
            let input = &loaded.source_inputs[index];
            if input.language(dialect) == SourceLanguage::Reed
                && buffers.get(path) != initial.get(path)
            {
                let text = buffers.get(path).unwrap_or(&input.text);
                let updated = syntax.providers(input, text, dialect);
                if loaded.root.source_files.get(index) != Some(&updated) {
                    let entry = loaded
                        .to_mut()
                        .root
                        .source_files
                        .get_mut(index)
                        .filter(|entry| entry.path == updated.path)
                        .ok_or_else(|| LoadError::InputChanged(path.clone()))?;
                    *entry = updated;
                }
            }
            continue;
        }
        let Some(text) = buffers.get(path) else {
            continue;
        };
        let manifest = &loaded.root.manifest;
        if !manifest.includes_source(path) {
            continue;
        }
        // A newly opened module may not exist on disk yet. Its owning
        // dependency must still reject scripts and impl fragments.
        let (package_key, display) = if SourceLanguage::for_path(path, dialect)
            == SourceLanguage::Reed
            && let Some(dep) = loaded.dependencies.iter().find(|dep| {
                dep.kind == DependencyKind::Reed && path.starts_with(&dep.canonical_path)
            }) {
            let relative = relative_portable(&dep.canonical_path, path)?;
            (
                dep.source_key.clone(),
                format!("{}/{relative}", dep.declared_path),
            )
        } else if path.starts_with(&directory) {
            let relative = relative_portable(&directory, path)?;
            (
                loaded.root_key.clone(),
                format!("{}/{relative}", manifest.source_path.value),
            )
        } else {
            continue;
        };
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| LoadError::InvalidPath {
                path: path.clone(),
                reason: "invalid script name",
            })?;
        tracing::debug!(path = %path.display(), "added unsaved project source");
        let loaded = loaded.to_mut();
        let input = LoadedSourceInput {
            package_key,
            canonical_path: path.clone(),
            display_path: display,
            script_candidate: name.to_owned(),
            text: Arc::clone(text),
        };
        loaded
            .root
            .source_files
            .push(syntax.providers(&input, text, dialect));
        loaded.source_inputs.push(input);
    }
    Ok(())
}

/// A module's identity follows live bodies as well as its declarations.
fn update_module_digests(loaded: &mut LoadedProject, buffers: &BTreeMap<PathBuf, Arc<str>>) {
    for dependency in &mut loaded.dependencies {
        if dependency.kind != DependencyKind::Reed {
            continue;
        }
        let files = loaded
            .source_inputs
            .iter()
            .filter(|input| input.package_key == dependency.source_key)
            .map(|input| {
                (
                    input.display_path.as_str(),
                    buffers
                        .get(&input.canonical_path)
                        .unwrap_or(&input.text)
                        .as_ref(),
                )
            });
        if let SourceId::Dependency { digest, .. } = &mut dependency.source_id {
            *digest = super::dependencies::module_digest(files);
        }
    }
}

/// Regenerate only changed PSC providers. A documentation-only edit still updates navigation.
fn apply_dependency_overlays(
    loaded: &mut Cow<'_, LoadedProject>,
    buffers: &BTreeMap<PathBuf, Arc<str>>,
    texts: &EditorInputs,
) -> Result<(), LoadError> {
    for index in 0..loaded.dependencies.len() {
        let dependency = &loaded.dependencies[index];
        if dependency.kind != DependencyKind::Psc {
            continue;
        }
        let original = loaded
            .declaration_bundles
            .get(&dependency.source_key)
            .ok_or_else(|| LoadError::InputChanged(dependency.canonical_path.clone()))?;
        let root = &dependency.canonical_path;
        let mut paths = buffers
            .keys()
            .chain(
                texts
                    .initial
                    .keys()
                    .filter(|path| !buffers.contains_key(*path)),
            )
            .filter_map(|path| Some((path, path.strip_prefix(root).ok()?)))
            .peekable();
        if paths.peek().is_none() {
            continue;
        }
        let positions = texts.script_positions(index, root, original)?;
        let mut replacements = Vec::new();
        for (path, relative) in paths {
            let Some(&position) = positions.get(relative) else {
                continue;
            };
            let replacement = match (buffers.get(path), texts.initial.get(path)) {
                (Some(text), Some(initial)) if !syntax::same_text(text, initial) => {
                    Arc::clone(text)
                },
                (Some(text), None)
                    if !syntax::same_text(text, &texts.dependency_text(loaded, index, path)?) =>
                {
                    Arc::clone(text)
                },
                (None, Some(_)) => texts.dependency_text(loaded, index, path)?,
                _ => continue,
            };
            let source = original.scripts[position]
                .source
                .as_ref()
                .expect("indexed PSC source");
            replacements.push((source.path.as_str(), replacement));
        }
        if replacements.is_empty() {
            continue;
        }
        let inputs = replacements
            .iter()
            .map(|(path, text)| SourceInput { path, text })
            .collect::<Vec<_>>();
        let edits = generate(
            GenerationOptions {
                source: &original.origin.source,
                dialect: loaded.root.manifest.compilation.dialect(),
            },
            &inputs,
        )
        .map_err(|cause| LoadError::PscDeclarations {
            path: dependency.canonical_path.clone(),
            cause,
        })?;
        // Extraction enforces the filename. Keep the original carrier order
        // even when edited scripts are returned in a different order.
        let mut bundle = Cow::Borrowed(original.as_ref());
        for script in edits.scripts {
            let source = script.source.as_ref().expect("generated PSC source");
            let position = positions[Path::new(&source.path)];
            if !original.scripts[position]
                .name
                .eq_ignore_ascii_case(&script.name)
            {
                return Err(LoadError::InputChanged(root.clone()));
            }
            if script != original.scripts[position] {
                bundle.to_mut().scripts[position] = script;
            }
        }
        let Cow::Owned(mut bundle) = bundle else {
            continue;
        };
        // The disk directory digest does not describe this transient mixture of disk and buffers.
        bundle.origin.input_digest = None;
        folio_format_declarations::validate(&bundle).map_err(|cause| LoadError::Declaration {
            path: dependency.canonical_path.clone(),
            cause,
        })?;
        let loaded = loaded.to_mut();
        let dependency = &mut loaded.dependencies[index];
        if let SourceId::Dependency { digest, .. } = &mut dependency.source_id {
            *digest = semantic_digest(&bundle);
        }
        dependency.scripts = declared_scripts(&bundle, &dependency.declared_path, None);
        tracing::debug!(dependency=%dependency.name,scripts=bundle.scripts.len(),"projected unsaved PSC dependency declarations");
        loaded
            .declaration_bundles
            .insert(dependency.source_key.clone(), Arc::new(bundle));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
