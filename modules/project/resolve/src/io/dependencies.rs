//! Declaration loading, physical snapshot reuse, and extraction from source directories.
use folio_declaration_tools::{
    GenerationOptions, PexInput, SourceInput, extract_pex, generate_validated,
};
use folio_format_declarations::{DeclarationBundle, ValidatedBundle, semantic_digest};
use folio_project_model::{DeclarationLocation, DeclaredScript, DependencySpec};
use tracing::debug;

use super::{
    Arc, BTreeMap, DependencyKind, FolioHome, LoadError, LoadProgress, LoadedDependency,
    LoadedSourceInput, PapyrusDialect, Path, PathBuf, Snapshots, SourceEncoding, SourceId,
    canonical_file, collect_sources, read_bytes, scan, verify_snapshots,
};

mod cache;
use cache::Projection;
pub use cache::{LoadCache, SharedDeclarations};

/// Record only buffers belonging to real files in each verified PSC directory.
#[derive(Default)]
pub(super) struct PscBuffers<'a> {
    requested: Option<&'a BTreeMap<PathBuf, Arc<str>>>,
    pub applied: BTreeMap<PathBuf, Arc<str>>,
}

impl<'a> PscBuffers<'a> {
    pub fn new(buffers: &'a BTreeMap<PathBuf, Arc<str>>) -> Self {
        Self {
            requested: (!buffers.is_empty()).then_some(buffers),
            applied: BTreeMap::new(),
        }
    }

    fn select(&mut self, root: &Path, inputs: &Inputs) -> BTreeMap<usize, Arc<str>> {
        let mut selected = BTreeMap::new();
        let (Some(buffers), Inputs::Psc(encoding, files)) = (self.requested, inputs) else {
            return selected;
        };
        // The scan sorts portable relative paths. Probe just the open buffers,
        // preserving the ordinary shared cache for unchanged documents.
        for (path, text) in buffers {
            let Some(relative) = path.strip_prefix(root).ok().and_then(Path::to_str) else {
                continue;
            };
            let relative = relative.replace('\\', "/");
            let Ok(index) = files.binary_search_by(|(name, _)| name.cmp(&relative)) else {
                continue;
            };
            let bytes = &files[index].1;
            if scan::decode_source(bytes, *encoding).is_ok_and(|disk| disk == text.as_ref()) {
                continue;
            }
            self.applied.insert(path.clone(), Arc::clone(text));
            selected.insert(index, Arc::clone(text));
        }
        selected
    }
}

/// Cached dependency projections collected for one coherent manifest snapshot.
pub(super) struct LoadedDependencies {
    pub dependencies: Vec<LoadedDependency>,
    pub bundles: BTreeMap<String, Arc<DeclarationBundle>>,
}

/// Resolve dependency paths and reuse only physically verified cached projections.
pub(super) fn load_dependencies(
    manifest: &folio_project_model::Manifest,
    base: &Path,
    home: &FolioHome,
    cache: &mut LoadCache,
    psc: &mut PscBuffers<'_>,
    snapshots: &mut Snapshots,
    progress: &mut dyn FnMut(LoadProgress<'_>) -> bool,
) -> Result<LoadedDependencies, LoadError> {
    let mut dependencies = Vec::new();
    let mut bundles = BTreeMap::new();
    cache
        .dependencies
        .retain(|index, _| *index < manifest.dependencies.len());
    for (index, specification) in manifest.dependencies.iter().enumerate() {
        if !progress(LoadProgress::Dependency {
            completed: index,
            total: manifest.dependencies.len(),
            name: &specification.name.value,
        }) {
            return Err(LoadError::Cancelled);
        }
        if specification.kind == DependencyKind::Pex && !manifest.experimental.pex_dependencies {
            return Err(LoadError::ExperimentalDependency {
                name: specification.name.value.clone(),
            });
        }
        let declared = &specification.path.value;
        let canonical_path = if specification.kind == DependencyKind::Repo {
            home.locate(declared, snapshots)?
        } else {
            let path = base.join(declared);
            let canonical_path = canonical_file(&path)?;
            snapshots.resolution(path, &canonical_path);
            canonical_path
        };
        let source_key = format!("dependency:{index}");
        let dialect = manifest.compilation.dialect();
        let source_label = format!("dependency/{index}");
        let inputs = Inputs::read(specification, &canonical_path, snapshots)?;
        let selected = psc.select(&canonical_path, &inputs);
        let projection = if selected.is_empty() {
            cache.project(
                index,
                home,
                &inputs,
                dialect,
                &canonical_path,
                &source_label,
            )?
        } else {
            // A mixed projection must never enter the persistent or cross-project cache.
            cache.dependencies.remove(&index);
            Arc::new(inputs.project(
                &canonical_path,
                GenerationOptions {
                    source: &source_label,
                    dialect,
                },
                &selected,
            )?)
        };
        let bundle = &projection.bundle;
        let carrier = if specification.kind == DependencyKind::Repo {
            format!("repo:{declared}")
        } else {
            declared.clone()
        };
        let scripts = declared_scripts(bundle, &carrier, projection.pex_paths.as_deref());
        let source_id = SourceId::Dependency {
            index,
            kind: specification.kind,
            path: declared.clone(),
            digest: projection.digest.clone(),
        };
        debug!(name = %specification.name.value, kind = ?specification.kind, script_count = bundle.scripts.len(), "normalized dependency declarations");
        let dependency = LoadedDependency {
            source_key: source_key.clone(),
            source_id,
            kind: specification.kind,
            name: specification.name.value.clone(),
            declared_path: declared.clone(),
            canonical_path,
            declaration: specification.path.span.clone(),
            profile: bundle.profile.clone(),
            scripts,
        };
        dependencies.push(dependency);
        bundles.insert(source_key, bundle.shared());
    }
    if !progress(LoadProgress::Dependency {
        completed: manifest.dependencies.len(),
        total: manifest.dependencies.len(),
        name: "",
    }) {
        return Err(LoadError::Cancelled);
    }
    Ok(LoadedDependencies {
        dependencies,
        bundles,
    })
}

/// Keep carrier provenance separate from navigable root source locations.
pub(super) fn declared_scripts(
    bundle: &DeclarationBundle,
    carrier: &str,
    pex_paths: Option<&[String]>,
) -> Arc<[DeclaredScript]> {
    bundle
        .scripts
        .iter()
        .enumerate()
        .map(|(index, script)| DeclaredScript {
            name: script.name.clone(),
            location: DeclarationLocation {
                carrier_path: pex_paths.map_or_else(
                    || carrier.to_owned(),
                    |paths| format!("{carrier}/{}", paths[index]),
                ),
                script_name: script.name.to_ascii_lowercase(),
                source_path: script.source.as_ref().map(|source| source.path.clone()),
                line: script.source.as_ref().map(|source| source.line),
                column: script.source.as_ref().map(|source| source.column),
            },
        })
        .collect()
}

/// Input collection precedes cache lookup. A hit still participates in the final physical
/// snapshot verification, and a miss consumes those same bytes without rereading the files.
type DirectoryInputs = Vec<(String, Arc<[u8]>)>;

enum Inputs {
    Carrier(Arc<[u8]>),
    Psc(SourceEncoding, DirectoryInputs),
    Pex(DirectoryInputs),
}

impl Inputs {
    fn read(
        specification: &DependencySpec,
        path: &Path,
        snapshots: &mut Snapshots,
    ) -> Result<Self, LoadError> {
        match specification.kind {
            DependencyKind::Psc | DependencyKind::Pex => {
                let psc = specification.kind == DependencyKind::Psc;
                let extension = if psc { "psc" } else { "pex" };
                let files = scan::collect_files(
                    path,
                    scan::FileFilter::Extensions(&[extension]),
                    snapshots,
                )?;
                if psc && files.is_empty() {
                    return Err(LoadError::InvalidPath {
                        path: path.to_owned(),
                        reason: "PSC dependency contains no scripts",
                    });
                }
                let mut inputs = Vec::with_capacity(files.len());
                for (relative, file) in files {
                    inputs.push((relative, read_bytes(&file, snapshots)?));
                }
                Ok(if psc {
                    Self::Psc(specification.encoding, inputs)
                } else {
                    Self::Pex(inputs)
                })
            },
            DependencyKind::Decl | DependencyKind::Repo => {
                if !path.is_file() {
                    return Err(LoadError::InvalidPath {
                        path: path.to_owned(),
                        reason: "declaration dependency is not a file",
                    });
                }
                Ok(Self::Carrier(read_bytes(path, snapshots)?))
            },
        }
    }

    fn project(
        &self,
        path: &Path,
        options: GenerationOptions<'_>,
        buffers: &BTreeMap<usize, Arc<str>>,
    ) -> Result<Projection, LoadError> {
        let (bundle, pex_paths) = match self {
            Self::Psc(encoding, files) => {
                let decoded = files
                    .iter()
                    .enumerate()
                    .map(|(index, (relative, bytes))| {
                        if let Some(text) = buffers.get(&index) {
                            return Ok(std::borrow::Cow::Borrowed(text.as_ref()));
                        }
                        scan::decode_source(bytes, *encoding)
                            .map(std::borrow::Cow::Owned)
                            .map_err(|reason| LoadError::SourceDeclarations {
                                path: path.join(relative),
                                reason,
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let inputs = files
                    .iter()
                    .zip(&decoded)
                    .map(|((path, _), text)| SourceInput { path, text })
                    .collect::<Vec<_>>();
                let mut bundle = generate_validated(options, &inputs).map_err(|cause| {
                    LoadError::PscDeclarations {
                        path: path.to_owned(),
                        cause,
                    }
                })?;
                if !buffers.is_empty() {
                    bundle = bundle.without_input_digest();
                }
                (bundle, None)
            },
            Self::Pex(files) => {
                let inputs = files
                    .iter()
                    .map(|(path, bytes)| PexInput { path, bytes })
                    .collect::<Vec<_>>();
                let extracted =
                    extract_pex(options, &inputs).map_err(|cause| LoadError::PexDeclarations {
                        path: path.to_owned(),
                        cause,
                    })?;
                (extracted.bundle, Some(extracted.paths))
            },
            Self::Carrier(bytes) => {
                let bundle =
                    ValidatedBundle::decode(bytes).map_err(|cause| LoadError::Declaration {
                        path: path.to_owned(),
                        cause,
                    })?;
                (bundle, None)
            },
        };
        Ok(Projection {
            digest: semantic_digest(&bundle),
            bundle,
            pex_paths,
        })
    }
}

/// Read, extract, and recheck the original PSC directory as one operation.
///
/// # Errors
/// Returns an error for unsafe or unreadable inputs, invalid source declarations, or duplicate script identities.
pub fn generate_psc_directory(
    root: &Path,
    source: &str,
    dialect: PapyrusDialect,
    encoding: SourceEncoding,
) -> Result<ValidatedBundle, LoadError> {
    let mut snapshots = Snapshots::default();
    let inputs = collect_sources(
        root,
        "",
        scan::FileFilter::Extensions(&["psc"]),
        "generation",
        encoding,
        &mut snapshots,
    )?;
    if inputs.is_empty() {
        return Err(LoadError::InvalidPath {
            path: root.to_owned(),
            reason: "PSC source directory contains no scripts",
        });
    }
    let bundle =
        psc_declarations(source, dialect, &inputs).map_err(|cause| LoadError::PscDeclarations {
            path: root.to_owned(),
            cause,
        })?;
    verify_snapshots(&snapshots.into_records())?;
    Ok(bundle)
}

fn psc_declarations(
    source: &str,
    dialect: PapyrusDialect,
    inputs: &[LoadedSourceInput],
) -> Result<ValidatedBundle, folio_declaration_tools::GenerationError> {
    let sources = inputs
        .iter()
        .map(|input| SourceInput {
            path: &input.display_path,
            text: &input.text,
        })
        .collect::<Vec<_>>();
    generate_validated(GenerationOptions { source, dialect }, &sources)
}

#[cfg(test)]
mod tests;
