//! Retire private generations only while the publication lock is held.
//! The visible output transaction owns all of its own recovery files.
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde::de::DeserializeOwned;
use tracing::warn;

use super::{
    BuildLock, CacheEntry, OutputError, SuccessRecord, UnitRecord, create_generation, error,
    generation_id, index, is_link, safe_artifact_name, safe_hex,
};

/// Keep a small working set across edits, including the currently selected unit.
const CACHE_ENTRIES: usize = 8;

pub(crate) struct Generations<'a> {
    _lock: &'a BuildLock,
    build: &'a Path,
    cache: &'a Path,
    previous: Option<&'a SuccessRecord>,
    staged: Vec<(PathBuf, Vec<String>)>,
    pinned: BTreeSet<String>,
}

fn fingerprints(record: &SuccessRecord) -> BTreeSet<String> {
    record
        .units
        .iter()
        .map(|unit| unit.fingerprint.clone())
        .collect()
}

impl<'a> Generations<'a> {
    pub(crate) fn new(
        lock: &'a BuildLock,
        build: &'a Path,
        cache: &'a Path,
        previous: Option<&'a SuccessRecord>,
    ) -> Self {
        Self {
            _lock: lock,
            build,
            cache,
            previous,
            staged: Vec::new(),
            pinned: previous.map_or_default(fingerprints),
        }
    }

    /// Record the directory before the first write, including a partial manifest.
    pub(crate) fn create(
        &mut self,
        unit: &str,
        expected: Vec<String>,
    ) -> Result<(String, PathBuf), OutputError> {
        let (relative, dir) = create_generation(self.build, unit)?;
        self.staged.push((dir.clone(), expected));
        Ok((relative, dir))
    }

    /// Called only after the new index has replaced its predecessor.
    pub(crate) fn committed(mut self, selected: &SuccessRecord) {
        self.staged.clear();
        self.pinned = fingerprints(selected);
        if let Err(cause) = retire(self.build, selected, self.previous) {
            warn!(%cause, "could not finish retiring old generations");
        }
    }
}

impl Drop for Generations<'_> {
    fn drop(&mut self) {
        for (path, names) in &self.staged {
            if let Err(cause) = remove_entry(path, names.iter().map(String::as_str)) {
                warn!(%cause, "retained incomplete generation");
            }
        }
        // Failed and cancelled publications may also have written a new cache.
        if let Err(cause) = prune_cache(self.cache, &self.pinned) {
            warn!(%cause, "could not finish pruning artifact cache");
        }
    }
}

fn directories(
    root: &Path,
    matches: fn(&str) -> bool,
) -> Result<Vec<(String, SystemTime)>, OutputError> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(cause) => return Err(error("inspect managed directory", root, cause)),
    };
    if !metadata.is_dir() || is_link(&metadata) {
        return Ok(Vec::new());
    }
    let mut directories = Vec::new();
    for entry in fs::read_dir(root).map_err(|cause| error("list managed directory", root, cause))? {
        let entry = entry.map_err(|cause| error("list managed entry", root, cause))?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !matches(&name) {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())
            .map_err(|cause| error("inspect managed entry", &entry.path(), cause))?;
        if metadata.is_dir() && !is_link(&metadata) {
            directories.push((name, metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        }
    }
    Ok(directories)
}

fn manifest<T: DeserializeOwned>(directory: &Path) -> Option<T> {
    let path = directory.join("manifest.json");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || is_link(&metadata) {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn retire(
    build: &Path,
    selected: &SuccessRecord,
    previous: Option<&SuccessRecord>,
) -> Result<(), OutputError> {
    for (unit, _) in directories(build, safe_hex)? {
        let root = build.join(&unit).join("generations");
        let mut retired = false;
        for (id, _) in directories(&root, generation_id)? {
            let relative = format!("{unit}/generations/{id}");
            if selected.units.iter().any(|u| u.generation == relative) {
                continue;
            }
            let dir = root.join(&id);
            // A previous index can identify damaged copies with no readable manifest.
            // Other generations must identify themselves, including interrupted builds.
            let old =
                previous.and_then(|record| record.units.iter().find(|u| u.generation == relative));
            let saved;
            let record = if let Some(old) = old {
                old
            } else {
                let Some(entry) = manifest::<UnitRecord>(&dir) else {
                    continue;
                };
                if !index::valid_unit(&entry) || entry.generation != relative {
                    continue;
                }
                saved = entry;
                &saved
            };
            if let Err(cause) =
                remove_entry(&dir, record.artifacts.iter().map(|item| item.path.as_str()))
            {
                warn!(%cause, "retained old generation");
            } else {
                retired = true;
            }
        }
        // Changing a package version or build profile creates a new unit identity.
        if retired && !selected.units.iter().any(|u| u.unit_id == unit) {
            for dir in [root, build.join(unit)] {
                if let Err(cause) = fs::remove_dir(&dir) {
                    if cause.kind() != io::ErrorKind::DirectoryNotEmpty {
                        warn!(path = %dir.display(), %cause, "retained old unit directory");
                    }
                    break;
                }
            }
        }
    }
    Ok(())
}

fn expired(
    mut candidates: Vec<(String, SystemTime)>,
    pinned: &BTreeSet<String>,
) -> impl Iterator<Item = String> {
    candidates.sort_unstable_by(|a, b| {
        (pinned.contains(&b.0), b.1, &b.0).cmp(&(pinned.contains(&a.0), a.1, &a.0))
    });
    candidates
        .into_iter()
        .skip(CACHE_ENTRIES.max(pinned.len()))
        .map(|(name, _)| name)
}

fn prune_cache(cache: &Path, pinned: &BTreeSet<String>) -> Result<(), OutputError> {
    for key in expired(directories(cache, safe_hex)?, pinned) {
        let dir = cache.join(&key);
        let Some(entry) = manifest::<CacheEntry>(&dir) else {
            continue;
        };
        if entry.schema != 1
            || entry.fingerprint != key
            || !index::valid_artifacts(&entry.artifacts)
        {
            continue;
        }
        if let Err(cause) = remove_entry(&dir, entry.artifacts.iter().map(|a| a.path.as_str())) {
            warn!(%cause, "retained obsolete cache entry");
        }
    }
    Ok(())
}

/// Preflight the entire entry. Never descend into a subdirectory or remove an
/// unknown file, even when its parent looks like a generated fingerprint.
pub(super) fn remove_entry<'a>(
    dir: &Path,
    artifacts: impl Iterator<Item = &'a str>,
) -> Result<(), OutputError> {
    let metadata = match fs::symlink_metadata(dir) {
        Ok(value) => value,
        Err(cause) if cause.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(cause) => return Err(error("inspect expired entry", dir, cause)),
    };
    if is_link(&metadata) || !metadata.is_dir() {
        return Err(error("retire entry", dir, "not a plain managed directory"));
    }
    let names: BTreeSet<_> = artifacts.collect();
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).map_err(|cause| error("list expired entry", dir, cause))? {
        let entry = entry.map_err(|cause| error("inspect expired entry", dir, cause))?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|cause| error("inspect expired file", &path, cause))?;
        if !metadata.is_file()
            || is_link(&metadata)
            || !entry
                .file_name()
                .to_str()
                .is_some_and(|name| recognized(name, &names))
        {
            return Err(error("retire entry", &path, "unexpected file or directory"));
        }
        files.push(path);
    }
    // Keep the identity available if one payload cannot be removed.
    files.sort_unstable_by_key(|file| file.file_name() == Some("manifest.json".as_ref()));
    for file in files {
        fs::remove_file(&file).map_err(|cause| error("retire managed file", &file, cause))?;
    }
    fs::remove_dir(dir).map_err(|cause| error("retire managed directory", dir, cause))
}

fn recognized(name: &str, expected: &BTreeSet<&str>) -> bool {
    name == "manifest.json" || (safe_artifact_name(name) && expected.contains(name))
}

#[cfg(test)]
mod tests;
