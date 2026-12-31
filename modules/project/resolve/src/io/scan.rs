//! Raw filesystem snapshots and stable source-directory traversal.

use std::collections::{HashMap, hash_map::Entry};

use folio_project_model::Manifest;

use super::{Arc, Component, LoadError, LoadedSourceInput, Path, PathBuf, SourceEncoding, fs};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputSnapshot {
    File {
        path: PathBuf,
        bytes: Arc<[u8]>,
    },
    Directory {
        path: PathBuf,
        entries: Arc<[SnapshotEntry]>,
    },
    Probe {
        path: PathBuf,
        exists: bool,
    },
    /// Preserve the declared path's destination as well as the bytes at that destination.
    Resolution {
        path: PathBuf,
        canonical_path: PathBuf,
    },
}

impl InputSnapshot {
    fn path(&self) -> &Path {
        match self {
            Self::File { path, .. }
            | Self::Directory { path, .. }
            | Self::Probe { path, .. }
            | Self::Resolution { path, .. } => path,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub name: String,
    pub kind: SnapshotEntryKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotEntryKind {
    File,
    Directory,
    Other,
}

/// Only physical bytes and complete directory listings are shared during a scan.
/// Each logical occurrence retains its order, encoding, extension filter and provider.
#[derive(Default)]
pub(super) struct Snapshots {
    records: Vec<InputSnapshot>,
    files: HashMap<PathBuf, Arc<[u8]>>,
    directories: HashMap<PathBuf, Arc<[SnapshotEntry]>>,
}

impl Snapshots {
    pub fn into_records(self) -> Vec<InputSnapshot> { self.records }

    pub fn probe(&mut self, path: &Path, exists: bool) {
        self.records.push(InputSnapshot::Probe {
            path: path.to_owned(),
            exists,
        });
    }

    pub fn resolution(&mut self, path: PathBuf, canonical_path: &Path) {
        self.records.push(InputSnapshot::Resolution {
            path,
            canonical_path: canonical_path.to_owned(),
        });
    }

    fn file(
        &mut self,
        path: &Path,
        read: impl FnOnce(&Path) -> Result<Vec<u8>, LoadError>,
    ) -> Result<Arc<[u8]>, LoadError> {
        let bytes = read_once(&mut self.files, path, read)?;
        self.records.push(InputSnapshot::File {
            path: path.to_owned(),
            bytes: Arc::clone(&bytes),
        });
        Ok(bytes)
    }

    fn directory(
        &mut self,
        path: &Path,
        read: impl FnOnce(&Path) -> Result<Vec<SnapshotEntry>, LoadError>,
    ) -> Result<Arc<[SnapshotEntry]>, LoadError> {
        let entries = read_once(&mut self.directories, path, read)?;
        self.records.push(InputSnapshot::Directory {
            path: path.to_owned(),
            entries: Arc::clone(&entries),
        });
        Ok(entries)
    }
}

fn read_once<T>(
    cache: &mut HashMap<PathBuf, Arc<[T]>>,
    path: &Path,
    read: impl FnOnce(&Path) -> Result<Vec<T>, LoadError>,
) -> Result<Arc<[T]>, LoadError> {
    if let Some(data) = cache.get(path) {
        return Ok(Arc::clone(data));
    }
    let data = Arc::from(read(path)?);
    cache.insert(path.to_owned(), Arc::clone(&data));
    Ok(data)
}

pub(super) fn read_bytes(path: &Path, snapshots: &mut Snapshots) -> Result<Arc<[u8]>, LoadError> {
    snapshots.file(path, |file| {
        fs::read(file).map_err(|cause| io("read input", file, cause))
    })
}

fn directory_entries(path: &Path) -> Result<Vec<SnapshotEntry>, LoadError> {
    let mut entries = fs::read_dir(path)
        .map_err(|cause| io("read input directory", path, cause))?
        .map(|entry| {
            let entry = entry.map_err(|cause| io("read input entry", path, cause))?;
            let name =
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_cause| LoadError::InvalidPath {
                        path: entry.path(),
                        reason: "input entry name is not UTF-8",
                    })?;
            let kind = entry
                .file_type()
                .map_err(|cause| io("inspect input entry", &entry.path(), cause))?;
            Ok(SnapshotEntry {
                name,
                kind: if kind.is_file() {
                    SnapshotEntryKind::File
                } else if kind.is_dir() {
                    SnapshotEntryKind::Directory
                } else {
                    SnapshotEntryKind::Other
                },
            })
        })
        .collect::<Result<Vec<_>, LoadError>>()?;
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(entries)
}

/// A single observed state can satisfy repeated occurrences only when they agree.
/// Keep first-occurrence order for deterministic verification errors.
fn verify_distinct(
    snapshots: &[InputSnapshot],
    mut verify: impl FnMut(&InputSnapshot) -> Result<(), LoadError>,
) -> Result<(), LoadError> {
    if let [only] = snapshots {
        return verify(only);
    }
    let mut first = HashMap::with_capacity(snapshots.len());
    let mut distinct = Vec::with_capacity(snapshots.len());
    for snapshot in snapshots {
        let path = snapshot.path();
        match first.entry((std::mem::discriminant(snapshot), path)) {
            Entry::Vacant(slot) => {
                slot.insert(snapshot);
                distinct.push(snapshot);
            },
            Entry::Occupied(slot) if *slot.get() != snapshot => {
                return Err(LoadError::InputChanged(path.to_owned()));
            },
            Entry::Occupied(_) => {},
        }
    }
    distinct.into_iter().try_for_each(&mut verify)
}

/// Verify the exact bytes and membership used by an operation before publication.
///
/// # Errors
/// Returns an error if any recorded input changes or cannot be inspected safely.
pub fn verify_snapshots(snapshots: &[InputSnapshot]) -> Result<(), LoadError> {
    verify_distinct(snapshots, |snapshot| {
        let (path, unchanged) = match snapshot {
            InputSnapshot::File { path, bytes } => (
                path,
                fs::read(path)
                    .map_err(|cause| io("verify input", path, cause))?
                    .as_slice()
                    == bytes.as_ref(),
            ),
            InputSnapshot::Directory { path, entries } => (
                path,
                directory_entries(path)?.as_slice() == entries.as_ref(),
            ),
            InputSnapshot::Probe { path, exists } => (
                path,
                path.try_exists()
                    .map_err(|cause| io("verify declaration candidate", path, cause))?
                    == *exists,
            ),
            InputSnapshot::Resolution {
                path,
                canonical_path,
            } => (path, canonical_file(path)? == *canonical_path),
        };
        if unchanged {
            Ok(())
        } else {
            Err(LoadError::InputChanged(path.clone()))
        }
    })
}

/// Only a project root observes language opt-ins. SDK and repository scans
/// always select their declared formats, even when the directories overlap.
#[derive(Clone, Copy)]
pub(super) enum FileFilter<'a> {
    Project(&'a Manifest),
    Extensions(&'a [&'a str]),
}

impl FileFilter<'_> {
    fn includes(self, path: &Path) -> bool {
        match self {
            Self::Project(manifest) => manifest.includes_source(path),
            Self::Extensions(extensions) => path
                .extension()
                .is_some_and(|ext| extensions.iter().any(|item| ext.eq_ignore_ascii_case(item))),
        }
    }
}

/// The caller records the declared root's resolution before passing its canonical path.
pub(super) fn collect_files(
    root: &Path,
    filter: FileFilter<'_>,
    snapshots: &mut Snapshots,
) -> Result<Vec<(String, PathBuf)>, LoadError> {
    if !snapshots.directories.contains_key(root) && !root.is_dir() {
        return Err(LoadError::InvalidPath {
            path: root.to_owned(),
            reason: "input root is not a directory",
        });
    }
    walk_files(root, filter, |path| {
        snapshots.directory(path, directory_entries)
    })
}

fn walk_files(
    root: &Path,
    filter: FileFilter<'_>,
    mut directory_entries: impl FnMut(&Path) -> Result<Arc<[SnapshotEntry]>, LoadError>,
) -> Result<Vec<(String, PathBuf)>, LoadError> {
    let mut pending = vec![root.to_owned()];
    let mut files = Vec::new();
    let mut skipped_reed = false;
    while let Some(directory) = pending.pop() {
        let entries = directory_entries(&directory)?;
        for entry in entries.iter() {
            let path = directory.join(&entry.name);
            match entry.kind {
                SnapshotEntryKind::Directory => pending.push(path),
                SnapshotEntryKind::Other => {
                    return Err(LoadError::InvalidPath {
                        path,
                        reason: "input directory contains a link or unsupported file type",
                    });
                },
                SnapshotEntryKind::File if filter.includes(&path) => {
                    let relative = path
                        .strip_prefix(root)
                        .expect("enumerated under source root")
                        .to_str()
                        .ok_or_else(|| LoadError::InvalidPath {
                            path: path.clone(),
                            reason: "input path is not UTF-8",
                        })?
                        .replace('\\', "/");
                    files.push((relative, path));
                },
                SnapshotEntryKind::File => {
                    skipped_reed |= matches!(filter, FileFilter::Project(_))
                        && path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("reed"));
                },
            }
        }
    }
    // Publishing an empty selection would remove the last successful PEX files.
    if files.is_empty() && skipped_reed {
        return Err(LoadError::ReedDisabled(root.to_owned()));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

pub(super) fn collect_sources(
    base: &Path,
    root: &str,
    filter: FileFilter<'_>,
    package_key: &str,
    encoding: SourceEncoding,
    snapshots: &mut Snapshots,
) -> Result<Vec<LoadedSourceInput>, LoadError> {
    let declared = base.join(root);
    let canonical_path = canonical_file(&declared)?;
    snapshots.resolution(declared, &canonical_path);
    let files = collect_files(&canonical_path, filter, snapshots)?;
    read_sources(files, root, package_key, encoding, snapshots)
}

pub(super) fn read_sources(
    files: Vec<(String, PathBuf)>,
    root: &str,
    package_key: &str,
    encoding: SourceEncoding,
    snapshots: &mut Snapshots,
) -> Result<Vec<LoadedSourceInput>, LoadError> {
    let mut inputs = Vec::with_capacity(files.len());
    for (relative, path) in files {
        let display_path = if root.is_empty() {
            relative.clone()
        } else {
            format!("{root}/{relative}")
        };
        let candidate = Path::new(&relative)
            .file_stem()
            .and_then(|value| value.to_str())
            .expect("validated UTF-8 source path")
            .to_owned();
        let bytes = read_bytes(&path, snapshots)?;
        let text =
            decode_source(&bytes, encoding).map_err(|reason| LoadError::SourceDeclarations {
                path: path.clone(),
                reason,
            })?;
        inputs.push(LoadedSourceInput {
            package_key: package_key.into(),
            canonical_path: path,
            display_path,
            script_candidate: candidate,
            text: text.into(),
        });
    }
    Ok(inputs)
}

/// Decode once at the filesystem boundary; semantics sees ordinary UTF-8 text.
///
/// # Errors
/// Returns an error when bytes are invalid for the selected encoding.
pub fn decode_source(bytes: &[u8], encoding: SourceEncoding) -> Result<String, String> {
    match encoding {
        SourceEncoding::Utf8 => std::str::from_utf8(bytes)
            .map(|value| value.strip_prefix('\u{feff}').unwrap_or(value).to_owned())
            .map_err(|cause| format!("source is not UTF-8: {cause}")),
        SourceEncoding::Windows1252 => {
            let (text, errors) = encoding_rs::WINDOWS_1252.decode_without_bom_handling(bytes);
            if errors {
                Err("source contains invalid Windows-1252 data".into())
            } else {
                Ok(text.into_owned())
            }
        },
    }
}

pub(super) fn canonical_file(path: &Path) -> Result<PathBuf, LoadError> {
    fs::canonicalize(path).map_err(|cause| io("resolve path", path, cause))
}

pub(super) fn path_key(path: &Path) -> Result<String, LoadError> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| LoadError::InvalidPath {
            path: path.to_owned(),
            reason: "canonical path is not UTF-8",
        })
}

pub(super) fn io(operation: &'static str, path: &Path, cause: std::io::Error) -> LoadError {
    LoadError::Io {
        operation,
        path: path.to_owned(),
        cause,
    }
}

/// Portable identity for paths known to lie on the same filesystem root.
///
/// # Errors
/// Returns an error for different or incompatible filesystem roots or non-UTF-8 target components.
pub fn relative_portable(base: &Path, target: &Path) -> Result<String, LoadError> {
    let base: Vec<_> = base.components().collect();
    let target_components: Vec<_> = target.components().collect();
    if base.first() != target_components.first() {
        return Err(LoadError::InvalidPath {
            path: target.to_owned(),
            reason: "path is on another filesystem root",
        });
    }
    let shared = base
        .iter()
        .zip(&target_components)
        .take_while(|(left, right)| left == right)
        .count();
    let mut parts = Vec::new();
    for component in &base[shared..] {
        if matches!(component, Component::Normal(_)) {
            parts.push("..".to_owned());
        }
    }
    for component in &target_components[shared..] {
        match component {
            Component::Normal(value) => parts.push(
                value
                    .to_str()
                    .ok_or_else(|| LoadError::InvalidPath {
                        path: target.to_owned(),
                        reason: "path component is not UTF-8",
                    })?
                    .to_owned(),
            ),
            Component::CurDir => {},
            _ => {
                return Err(LoadError::InvalidPath {
                    path: target.to_owned(),
                    reason: "path has incompatible root",
                });
            },
        }
    }
    Ok(if parts.is_empty() {
        ".".into()
    } else {
        parts.join("/")
    })
}

#[cfg(test)]
mod tests;
