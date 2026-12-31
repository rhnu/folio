//! Filesystem adapters for one root and four parallel declaration inputs.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use folio_format_declarations::{DeclarationBundle, decode};
use folio_profiles::{PapyrusDialect, SourceLanguage};
use folio_project_model::{
    DependencyKind, LoadedDependency, LoadedRoot, SourceEncoding, SourceFile, SourceId,
    SourceScript,
};
use tracing::{info, instrument};

use crate::{graph, manifest};

mod dependencies;
mod editor_cache;
mod project;
mod repo;
mod scan;
mod watch;
pub use dependencies::{LoadCache, SharedDeclarations, generate_psc_directory};
use dependencies::{LoadedDependencies, PscBuffers, load_dependencies};
pub use project::ResolvedProject;
use project::{ParsedRoots, RootParser};
pub use repo::{FolioHome, RepoEntry, canonical_allow_missing, publish_declaration};
pub use scan::{
    InputSnapshot, SnapshotEntry, SnapshotEntryKind, decode_source, relative_portable,
    verify_snapshots,
};
use scan::{Snapshots, canonical_file, collect_sources, io, path_key, read_bytes};
pub use watch::WatchPlan;

pub const MANIFEST_FILE: &str = "folio.toml";

/// Declaration carriers are separate from source files, including local module inputs.
#[derive(Clone)]
pub struct LoadedProject {
    pub root_key: String,
    pub root: LoadedRoot,
    pub dependencies: Vec<LoadedDependency>,
    pub declaration_bundles: BTreeMap<String, Arc<DeclarationBundle>>,
    pub source_inputs: Vec<LoadedSourceInput>,
    pub input_snapshots: Vec<InputSnapshot>,
    pub watch_plan: WatchPlan,
    pub folio_home: FolioHome,
}

#[derive(Clone)]
pub struct LoadedSourceInput {
    pub package_key: String,
    pub canonical_path: PathBuf,
    pub display_path: String,
    pub script_candidate: String,
    pub text: Arc<str>,
}

impl LoadedSourceInput {
    #[must_use]
    pub fn language(&self, dialect: PapyrusDialect) -> SourceLanguage {
        SourceLanguage::for_path(&self.canonical_path, dialect)
    }

    /// Supply provider identities before selecting whole-script dependency APIs.
    /// Syntax diagnostics belong to analysis, where source locations have file IDs.
    #[must_use]
    pub fn source_file(&self, dialect: PapyrusDialect) -> SourceFile {
        match self.language(dialect) {
            SourceLanguage::Papyrus(_) => {
                SourceFile::papyrus(&self.display_path, &self.script_candidate)
            },
            SourceLanguage::Reed => self.reed_providers(&folio_reed::parse(&self.text)),
        }
    }

    fn reed_providers(&self, tree: &folio_reed::Parse) -> SourceFile {
        let scripts = tree
            .fragments
            .iter()
            .filter(|fragment| {
                fragment.kind == folio_reed::FragmentKind::Script && !fragment.name.text.is_empty()
            })
            .map(|fragment| SourceScript {
                name: fragment.name.text.clone(),
                name_range: Some(fragment.name.range.start..fragment.name.range.end),
            })
            .collect();
        SourceFile {
            path: self.display_path.clone(),
            scripts,
            reed: Some(folio_project_model::ReedSource {
                package_key: self.package_key.clone(),
                runtime_fragment: tree
                    .fragments
                    .iter()
                    .find(|f| f.kind != folio_reed::FragmentKind::Module)
                    .map(|f| f.name.range.start..f.name.range.end),
            }),
        }
    }
}

pub struct RootSources {
    pub package_name: String,
    pub dialect: PapyrusDialect,
    pub inputs: Vec<LoadedSourceInput>,
    /// Canonical paths whose decoded text excludes an initial UTF-8 BOM.
    pub with_bom: BTreeSet<PathBuf>,
    /// Additional locations indexed by workspace search, never by project formatting.
    pub module_roots: Vec<PathBuf>,
}

/// The syntax tools and compiler share one manifest reader, including BOM handling.
fn read_manifest(
    start: &Path,
    explicit: Option<&Path>,
    snapshots: &mut Snapshots,
) -> Result<(PathBuf, folio_project_model::Manifest), LoadError> {
    let path = discover(start, explicit)?;
    let bytes = read_bytes(&path, snapshots)?;
    let text = std::str::from_utf8(&bytes).map_err(|cause| LoadError::SourceDeclarations {
        path: path.clone(),
        reason: format!("manifest is not UTF-8: {cause}"),
    })?;
    let manifest = manifest::parse(MANIFEST_FILE, text.strip_prefix('\u{feff}').unwrap_or(text))
        .map_err(LoadError::Manifest)?;
    Ok((path, manifest))
}

/// Read an explicit project's syntax settings without loading SDKs or scanning source files.
///
/// # Errors
/// Reports an invalid manifest or a missing explicit project.
pub fn manifest_dialect(path: &Path) -> Result<PapyrusDialect, LoadError> {
    let (_, manifest) = load_manifest(Path::new("."), Some(path))?;
    Ok(manifest.compilation.dialect())
}

/// Discover and parse one manifest without loading sources or dependencies.
///
/// # Errors
/// Reports a missing, unreadable or invalid manifest.
pub fn load_manifest(
    start: &Path,
    explicit: Option<&Path>,
) -> Result<(PathBuf, folio_project_model::Manifest), LoadError> {
    read_manifest(start, explicit, &mut Snapshots::default())
}

/// Load only editable sources for tools that do not require dependency APIs.
///
/// # Errors
/// Returns an error if discovery, manifest parsing, path validation, source scanning, or decoding fails.
///
/// # Panics
/// Panics if a canonical manifest path has no parent directory.
#[instrument(name = "project.load_root_sources", skip_all, fields(phase = "load"))]
pub fn load_root_sources(start: &Path, explicit: Option<&Path>) -> Result<RootSources, LoadError> {
    syntax_sources(start, explicit, false)
}

/// Index local Reed modules alongside project files, without opening any SDK carriers.
///
/// # Errors
/// Reports invalid manifests, paths and unreadable source inputs.
pub fn load_symbol_sources(
    start: &Path,
    explicit: Option<&Path>,
) -> Result<RootSources, LoadError> {
    syntax_sources(start, explicit, true)
}

fn syntax_sources(
    start: &Path,
    explicit: Option<&Path>,
    include_modules: bool,
) -> Result<RootSources, LoadError> {
    let (path, manifest) = load_manifest(start, explicit)?;
    let base = path.parent().expect("canonical manifest has parent");
    let key = path_key(&path)?;
    validate_workspace_directory(base, &manifest.source_path.value, true)?;
    let mut snapshots = Snapshots::default();
    let mut inputs = collect_sources(
        base,
        &manifest.source_path.value,
        scan::FileFilter::Project(&manifest),
        &key,
        SourceEncoding::Utf8,
        &mut snapshots,
    )?;
    let mut module_roots = Vec::new();
    if include_modules {
        for (index, dependency) in manifest.dependencies.iter().enumerate() {
            if dependency.kind != DependencyKind::Reed {
                continue;
            }
            let declared = &dependency.path.value;
            let root = canonical_file(&base.join(declared))?;
            inputs.extend(dependencies::read_modules(
                declared,
                &root,
                &format!("dependency:{index}"),
                &mut snapshots,
            )?);
            module_roots.push(root);
        }
    }
    let with_bom = snapshots
        .into_records()
        .into_iter()
        .filter_map(|snapshot| match snapshot {
            InputSnapshot::File { path, bytes } if bytes.starts_with("\u{feff}".as_bytes()) => {
                Some(path)
            },
            _ => None,
        })
        .collect();
    info!(
        sources = inputs.len(),
        "loaded root sources for syntax tool"
    );
    Ok(RootSources {
        package_name: manifest.name,
        dialect: manifest.compilation.dialect(),
        inputs,
        with_bom,
        module_roots,
    })
}

#[derive(Debug)]
pub enum LoadError {
    NotFound(PathBuf),
    Io {
        operation: &'static str,
        path: PathBuf,
        cause: std::io::Error,
    },
    Manifest(manifest::ManifestError),
    Declaration {
        path: PathBuf,
        cause: folio_format_declarations::DecodeError,
    },
    SourceDeclarations {
        path: PathBuf,
        reason: String,
    },
    PscDeclarations {
        path: PathBuf,
        cause: folio_declaration_tools::GenerationError,
    },
    PexDeclarations {
        path: PathBuf,
        cause: folio_declaration_tools::GenerationError,
    },
    ExperimentalDependency {
        name: String,
    },
    ReedDisabled(PathBuf),
    RepoMissing {
        repo: PathBuf,
        key: String,
        candidates: Vec<PathBuf>,
    },
    RepoAmbiguous {
        key: String,
        candidates: Vec<PathBuf>,
    },
    InputChanged(PathBuf),
    Cancelled,
    Resolve(Box<graph::ResolveError>),
    InvalidPath {
        path: PathBuf,
        reason: &'static str,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "no {MANIFEST_FILE} found from {}", path.display()),
            Self::Io {
                operation,
                path,
                cause,
            } => write!(f, "{operation} {}: {cause}", path.display()),
            Self::Manifest(cause) => write!(f, "{cause}"),
            Self::Declaration { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::PscDeclarations { path, cause } | Self::PexDeclarations { path, cause } => {
                write!(f, "{}: {cause}", path.display())
            },
            Self::SourceDeclarations { path, reason } => {
                write!(f, "{}: {reason}", path.display())
            },
            Self::ExperimentalDependency { name } => write!(
                f,
                "PEX dependency {name} requires [experimental] pex-dependencies = true"
            ),
            Self::ReedDisabled(root) => write!(
                f,
                "{} contains .reed files but no .psc files. Set reed = true under [experimental] in folio.toml",
                root.display()
            ),
            Self::RepoMissing {
                repo,
                key,
                candidates,
            } => {
                write!(
                    f,
                    "repository declaration {key} not found in {}; tried",
                    repo.display()
                )?;
                for candidate in candidates {
                    write!(f, " {}", candidate.display())?;
                }
                Ok(())
            },
            Self::RepoAmbiguous { key, candidates } => {
                write!(
                    f,
                    "repository declaration {key} is ambiguous; specify .json or .fdecl explicitly:"
                )?;
                for candidate in candidates {
                    write!(f, " {}", candidate.display())?;
                }
                Ok(())
            },
            Self::InputChanged(path) => {
                write!(f, "input changed during operation: {}", path.display())
            },
            Self::Cancelled => write!(f, "project loading cancelled"),
            Self::Resolve(cause) => write!(f, "{cause}"),
            Self::InvalidPath { path, reason } => write!(f, "{}: {reason}", path.display()),
        }
    }
}

impl std::error::Error for LoadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { cause, .. } => Some(cause),
            Self::Manifest(cause) => Some(cause),
            Self::Declaration { cause, .. } => Some(cause),
            Self::PscDeclarations { cause, .. } | Self::PexDeclarations { cause, .. } => {
                Some(cause)
            },
            Self::Resolve(cause) => Some(cause.as_ref()),
            _ => None,
        }
    }
}

/// Find the nearest manifest, or use an explicitly selected manifest.
///
/// # Errors
/// Returns an error if no manifest is found or the selected manifest cannot be safely resolved.
pub fn discover(start: &Path, explicit: Option<&Path>) -> Result<PathBuf, LoadError> {
    if let Some(path) = explicit {
        if path.file_name().is_none_or(|name| name != MANIFEST_FILE) {
            return Err(LoadError::InvalidPath {
                path: path.into(),
                reason: "manifest name must be folio.toml",
            });
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !contains_manifest(parent)? {
            return Err(LoadError::NotFound(path.into()));
        }
        return canonical_file(path);
    }
    let start = canonical_file(start)?;
    let directory = if start.is_dir() {
        start
    } else {
        start
            .parent()
            .ok_or_else(|| LoadError::InvalidPath {
                path: start.clone(),
                reason: "has no parent directory",
            })?
            .to_owned()
    };
    for directory in directory.ancestors() {
        let candidate = directory.join(MANIFEST_FILE);
        if contains_manifest(directory)? {
            return canonical_file(&candidate);
        }
    }
    Err(LoadError::NotFound(directory))
}

fn contains_manifest(directory: &Path) -> Result<bool, LoadError> {
    for entry in
        fs::read_dir(directory).map_err(|cause| io("read project directory", directory, cause))?
    {
        let entry = entry.map_err(|cause| io("read project entry", directory, cause))?;
        if entry.file_name() == MANIFEST_FILE
            && entry
                .file_type()
                .map_err(|cause| io("inspect manifest", &entry.path(), cause))?
                .is_file()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// # Errors
/// Returns an error for invalid Folio home settings, manifest or dependency data, paths, or filesystem reads.
pub fn load(start: &Path, explicit: Option<&Path>) -> Result<LoadedProject, LoadError> {
    load_with_home(start, explicit, &FolioHome::from_env()?)
}

/// Read all dependency modes through the same normalized declaration boundary.
///
/// # Errors
/// Returns an error when project discovery, validation, source loading, or dependency loading fails.
pub fn load_with_home(
    start: &Path,
    explicit: Option<&Path>,
    home: &FolioHome,
) -> Result<LoadedProject, LoadError> {
    load_disk_inputs(start, explicit, home).map(|(loaded, _)| loaded)
}

#[instrument(name = "project.load", skip_all, fields(phase = "load"))]
fn load_disk_inputs(
    start: &Path,
    explicit: Option<&Path>,
    home: &FolioHome,
) -> Result<(LoadedProject, ParsedRoots), LoadError> {
    let mut syntax = RootParser::default();
    let loaded = load_inputs(
        start,
        explicit,
        home,
        &mut LoadCache::default(),
        &mut PscBuffers::default(),
        &mut syntax,
        &mut |_| true,
    )?;
    Ok((loaded, syntax.finish()))
}

/// The same parsed manifest supplies watch registrations and dependency decoding.
pub enum LoadProgress<'a> {
    Watches {
        plan: &'a WatchPlan,
        dialect: Option<PapyrusDialect>,
    },
    Dependency {
        completed: usize,
        total: usize,
        name: &'a str,
    },
}

/// Load a verified disk revision for an editor. Open PSC buffers take precedence
/// during declaration extraction and remain private to this revision.
/// Returning false from progress cancels between dependencies; no partial project escapes.
///
/// # Errors
/// Returns an error for invalid manifests, unsafe paths, unreadable inputs, or malformed dependency declarations.
///
/// # Panics
/// Panics if a canonical manifest path has no parent directory.
pub fn load_editor_with_home(
    start: &Path,
    explicit: Option<&Path>,
    home: &FolioHome,
    cache: &mut LoadCache,
    buffers: &BTreeMap<PathBuf, Arc<str>>,
    previous: Option<&ResolvedProject>,
    progress: &mut dyn FnMut(LoadProgress<'_>) -> bool,
) -> Result<ResolvedProject, LoadError> {
    let mut psc = PscBuffers::new(buffers);
    let mut syntax = ParsedRoots::default().edit(previous);
    let loaded = load_inputs(
        start,
        explicit,
        home,
        cache,
        &mut psc,
        &mut syntax,
        progress,
    )?;
    let mut initial = psc.applied;
    // A live primary rename can fix a duplicate provider before the first
    // selection. New unsaved files enter later through with_overlays.
    for input in &loaded.source_inputs {
        if let Some(text) = buffers.get(&input.canonical_path)
            && input.language(loaded.root.manifest.compilation.dialect()) == SourceLanguage::Reed
            && text != &input.text
        {
            initial.insert(input.canonical_path.clone(), Arc::clone(text));
        }
    }
    loaded.resolve_editor(initial, syntax)
}

fn load_inputs(
    start: &Path,
    explicit: Option<&Path>,
    home: &FolioHome,
    cache: &mut LoadCache,
    psc: &mut PscBuffers<'_>,
    syntax: &mut RootParser<'_>,
    progress: &mut dyn FnMut(LoadProgress<'_>) -> bool,
) -> Result<LoadedProject, LoadError> {
    let mut snapshots = Snapshots::default();
    let (path, manifest) = read_manifest(start, explicit, &mut snapshots).inspect_err(|_| {
        let plan = watch::unavailable(start, explicit);
        progress(LoadProgress::Watches {
            plan: &plan,
            dialect: None,
        });
    })?;
    let base = path.parent().expect("canonical manifest has parent");
    let root_key = path_key(&path)?;
    let watch_plan = watch::for_manifest(&path, base, &manifest, home);
    if !progress(LoadProgress::Watches {
        plan: &watch_plan,
        dialect: Some(manifest.compilation.dialect()),
    }) {
        return Err(LoadError::Cancelled);
    }
    validate_workspace_directory(base, &manifest.source_path.value, true)?;
    validate_workspace_directory(base, &manifest.output_path.value, false)?;
    let mut source_inputs = collect_sources(
        base,
        &manifest.source_path.value,
        scan::FileFilter::Project(&manifest),
        &root_key,
        SourceEncoding::Utf8,
        &mut snapshots,
    )?;
    info!(manifest = %path.display(), dependency_count = manifest.dependencies.len(), "loading root and declaration dependencies");
    let LoadedDependencies {
        dependencies,
        bundles,
        modules,
    } = load_dependencies(&manifest, base, home, cache, psc, &mut snapshots, progress)?;
    source_inputs.extend(modules);
    let source_files = source_inputs
        .iter()
        .map(|input| syntax.disk_file(input, manifest.compilation.dialect()))
        .collect();
    let root = LoadedRoot {
        source_key: root_key.clone(),
        source_id: SourceId::Project,
        manifest,
        source_files,
    };
    let snapshots = snapshots.into_records();
    verify_snapshots(&snapshots)?;
    Ok(LoadedProject {
        root_key,
        root,
        dependencies,
        declaration_bundles: bundles,
        source_inputs,
        input_snapshots: snapshots,
        watch_plan,
        folio_home: home.clone(),
    })
}

/// Windows junctions are reparse points even when their file type is not a symlink.
#[must_use]
pub fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

/// Root source and output directories never traverse links or non-directory components.
fn validate_workspace_directory(
    base: &Path,
    relative: &str,
    required: bool,
) -> Result<(), LoadError> {
    let mut path = base.to_owned();
    let mut missing = false;
    for component in Path::new(relative).components() {
        path.push(component.as_os_str());
        if missing {
            continue;
        }
        match fs::symlink_metadata(&path) {
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Err(LoadError::InvalidPath {
                    path,
                    reason: "workspace path is not a plain directory",
                });
            },
            Ok(_) => {},
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound && !required => {
                missing = true;
            },
            Err(cause) => return Err(io("inspect workspace path", &path, cause)),
        }
    }
    Ok(())
}

/// # Errors
/// Returns an error when loading or dependency resolution fails.
pub fn load_and_resolve(
    start: &Path,
    explicit: Option<&Path>,
) -> Result<ResolvedProject, LoadError> {
    load_and_resolve_with_home(start, explicit, &FolioHome::from_env()?)
}

/// # Errors
/// Returns an error when loading or dependency resolution fails.
pub fn load_and_resolve_with_home(
    start: &Path,
    explicit: Option<&Path>,
    home: &FolioHome,
) -> Result<ResolvedProject, LoadError> {
    // Only this uninterrupted path retains proof that the selected source and API
    // facts were derived from the checked physical snapshot.
    let (loaded, syntax) = load_disk_inputs(start, explicit, home)?;
    loaded.resolve_capture(start, explicit, syntax)
}
