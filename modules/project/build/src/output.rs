//! Managed generation, discardable cache and replaceable success index.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use folio_project_resolve::{io::is_link, manifest::safe_workspace_path};
use serde::{Deserialize, Serialize};
use tracing::{debug, info};

mod index;
mod publication;
mod retention;

pub(crate) use index::unit_id;
pub use index::{IndexRead, read_index, verify_success};
pub(crate) use publication::{check_private_inputs, publish_project};
pub(crate) use retention::Generations;

/// Persisted provenance for one generated PEX.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRecord {
    pub kind: String,
    pub path: String,
    pub digest: String,
    pub format: String,
    pub script: String,
    pub source_package: String,
    pub source_path: String,
}

impl ArtifactRecord {
    /// A PEX name identifies the script, but it does not identify the primary
    /// source file. Use the same provenance check for every form of reuse.
    pub(crate) fn matches_script(&self, script: &crate::plan::PlannedScript, format: &str) -> bool {
        self.kind == "pex"
            && self.format == format
            && self.path == script.artifact_path
            && self.script == script.script
            && self.source_package == script.package.name
            && self.source_path == script.source_path
            && !self.digest.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitRecord {
    pub unit_id: String,
    pub package: String,
    pub package_version: String,
    pub package_source: serde_json::Value,
    pub target: String,
    /// Previously published generations can include this component in their
    /// ownership digest. New builds identify units by package and target alone.
    #[serde(rename = "profile", skip_serializing_if = "Option::is_none")]
    pub(crate) recorded_profile: Option<String>,
    pub fingerprint: String,
    /// A diagnostic-free build can prove its unit identity before lowering.
    /// Missing evidence never affects ownership of existing output files.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_decisions: Option<String>,
    pub generation: String,
    pub artifacts: Vec<ArtifactRecord>,
}

/// Last complete command selection in the success index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuccessRecord {
    pub schema: u32,
    pub output: String,
    pub units: Vec<UnitRecord>,
    pub external_requirements: Vec<ExternalRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalRecord {
    pub package: String,
    pub package_version: Option<String>,
    pub package_source: serde_json::Value,
    pub target: String,
    pub abi: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheDecision {
    Hit,
    Missing,
    Invalid(&'static str),
}

/// Only a freshly emitted PEX or a verified cache read can pair a record
/// with its payload. Cache manifests serialize the record alone.
#[derive(Serialize)]
#[serde(transparent)]
pub(crate) struct PreparedArtifact {
    record: ArtifactRecord,
    #[serde(skip)]
    bytes: Vec<u8>,
}

impl PreparedArtifact {
    pub(crate) fn pex(script: &crate::plan::PlannedScript, format: &str, bytes: Vec<u8>) -> Self {
        let record = ArtifactRecord {
            kind: "pex".into(),
            path: script.artifact_path.clone(),
            digest: blake3::hash(&bytes).to_hex().to_string(),
            format: format.into(),
            script: script.script.clone(),
            source_package: script.package.name.clone(),
            source_path: script.source_path.clone(),
        };
        Self { record, bytes }
    }

    pub(crate) fn record(&self) -> &ArtifactRecord { &self.record }

    /// The generation manifest is installed first so cleanup knows its complete file list.
    pub(crate) fn into_parts(self) -> (ArtifactRecord, Vec<u8>) { (self.record, self.bytes) }
}

type CacheRead = (CacheDecision, Vec<PreparedArtifact>);

#[derive(Debug)]
pub struct OutputError {
    pub operation: &'static str,
    pub path: PathBuf,
    pub cause: String,
}

impl std::fmt::Display for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}: {}",
            self.operation,
            self.path.display(),
            self.cause
        )
    }
}

impl std::error::Error for OutputError {}

fn error(operation: &'static str, path: &Path, cause: impl std::fmt::Display) -> OutputError {
    OutputError {
        operation,
        path: path.to_owned(),
        cause: format!("{cause}"),
    }
}

fn output_directory(project_root: &Path, relative: &str) -> Result<PathBuf, OutputError> {
    if !safe_workspace_path(relative) {
        return Err(error("validate output path", project_root, relative));
    }
    let mut directory = project_root.to_owned();
    for part in Path::new(relative).components() {
        directory.push(part.as_os_str());
        ensure_plain_directory(&directory)?;
    }
    Ok(directory)
}

fn existing_output_directory(
    project_root: &Path,
    relative: &str,
) -> Result<Option<PathBuf>, OutputError> {
    if !safe_workspace_path(relative) {
        return Ok(None);
    }
    let mut directory = project_root.to_owned();
    for part in Path::new(relative).components() {
        directory.push(part.as_os_str());
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Ok(None);
            },
            Ok(_) => {},
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(cause) => return Err(error("inspect output directory", &directory, cause)),
        }
    }
    Ok(Some(directory))
}

/// The visible output is valid only when every selected artifact matches its digest.
///
/// # Errors
/// Returns an error if managed paths or published artifacts cannot be inspected safely.
pub fn verify_published(project_root: &Path, result: &SuccessRecord) -> Result<bool, OutputError> {
    if !safe_workspace_path(&result.output) {
        return Ok(false);
    }
    let Some(directory) = existing_output_directory(project_root, &result.output)? else {
        return Ok(false);
    };
    for unit in &result.units {
        for artifact in &unit.artifacts {
            if !safe_artifact_name(&artifact.path)
                || read_verified(&directory.join(&artifact.path), &artifact.digest)?.is_none()
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Validate that a relative artifact name cannot escape a managed directory.
#[must_use]
pub fn safe_artifact_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".pex") else {
        return false;
    };
    if stem.is_empty()
        || !stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return false;
    }
    let upper = stem.to_ascii_uppercase();
    !matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn ensure_plain_directory(path: &Path) -> Result<(), OutputError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => Err(error(
            "inspect managed directory",
            path,
            "not a plain directory",
        )),
        Ok(_) => Ok(()),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|cause| error("create managed directory", path, cause))
        },
        Err(cause) => Err(error("inspect managed directory", path, cause)),
    }
}

/// The output root is private to Folio; each component is checked for symlinks.
///
/// # Errors
/// Returns an error if managed directories cannot be safely created or contain links or unexpected entry types.
pub fn managed_paths(project_root: &Path) -> Result<(PathBuf, PathBuf), OutputError> {
    let folio = project_root.join(".folio");
    ensure_plain_directory(&folio)?;
    let build = folio.join("build");
    let cache = folio.join("cache");
    ensure_plain_directory(&build)?;
    ensure_plain_directory(&cache)?;
    Ok((build, cache))
}

/// Locate an existing managed build root without changing the project.
///
/// # Errors
/// Returns an error if the managed build directory cannot be inspected safely.
pub fn existing_build_root(project_root: &Path) -> Result<Option<PathBuf>, OutputError> {
    let folio = project_root.join(".folio");
    let build = folio.join("build");
    for path in [&folio, &build] {
        match fs::symlink_metadata(path) {
            Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
                return Err(error(
                    "inspect managed directory",
                    path,
                    "not a plain directory",
                ));
            },
            Ok(_) => {},
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(cause) => return Err(error("inspect managed directory", path, cause)),
        }
    }
    Ok(Some(build))
}

/// # Errors
/// Returns an error if managed directories or a fresh generation directory cannot be created safely.
pub fn create_generation(build: &Path, unit_id: &str) -> Result<(String, PathBuf), OutputError> {
    if !safe_hex(unit_id) {
        return Err(error("create generation", build, "invalid unit identity"));
    }
    let unit_root = build.join(unit_id);
    ensure_plain_directory(&unit_root)?;
    let generations = unit_root.join("generations");
    ensure_plain_directory(&generations)?;
    for attempt in 0..16_u32 {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|cause| error("read clock", &generations, cause))?
            .as_nanos();
        let id = format!("g{nanos:x}-{:x}-{attempt:x}", std::process::id());
        let relative = format!("{unit_id}/generations/{id}");
        let path = build.join(&relative);
        match fs::create_dir(&path) {
            Ok(()) => return Ok((relative, path)),
            Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => {},
            Err(cause) => return Err(error("create generation", &path, cause)),
        }
    }
    Err(error(
        "create generation",
        &generations,
        "exhausted unique names",
    ))
}

/// # Errors
/// Returns an error for unsafe artifact names, invalid directory entries, or file write failures.
pub(crate) fn write_artifact(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), OutputError> {
    if !safe_artifact_name(name) {
        return Err(error("validate artifact name", dir, name));
    }
    let path = dir.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|cause| error("create artifact", &path, cause))?;
    file.write_all(bytes)
        .map_err(|cause| error("write artifact", &path, cause))?;
    file.sync_all()
        .map_err(|cause| error("sync artifact", &path, cause))
}

/// Store a content-addressed patch apart from ordinary generations and their success index.
///
/// # Errors
/// Refuses paths redirected by links, unsafe script names and conflicting files.
pub fn save_patch(project_root: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, OutputError> {
    if !safe_artifact_name(name) {
        return Err(error("validate patch name", project_root, name));
    }
    let digest = blake3::hash(bytes).to_hex();
    let mut dir = project_root.to_owned();
    for part in [".folio", "patches", digest.as_str(), "Scripts"] {
        dir.push(part);
        ensure_plain_directory(&dir)?;
    }
    let path = dir.join(name);
    if read_verified(&path, digest.as_str())?.is_none() {
        write_artifact(&dir, name, bytes)?;
    }
    Ok(path)
}

fn read_verified(path: &Path, digest: &str) -> Result<Option<Vec<u8>>, OutputError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(cause) => return Err(error("inspect artifact", path, cause)),
    };
    if !metadata.is_file() || is_link(&metadata) {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|cause| error("read artifact", path, cause))?;
    Ok((blake3::hash(&bytes).to_hex().as_str() == digest).then_some(bytes))
}

fn existing_plain_artifact(path: &Path) -> Result<bool, OutputError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_file() => {
            Err(error("inspect output artifact", path, "not a plain file"))
        },
        Ok(_) => Ok(true),
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(cause) => Err(error("inspect output artifact", path, cause)),
    }
}

#[derive(Serialize, Deserialize)]
struct CacheEntry<T = Vec<ArtifactRecord>> {
    schema: u32,
    fingerprint: String,
    artifacts: T,
}

/// A cache hit requires an exact artifact list, valid metadata and content digests.
///
/// # Errors
/// Returns an error if the cache directory cannot be inspected safely or read.
pub(crate) fn read_cache(
    cache: &Path,
    fingerprint: &str,
    expected: &[String],
) -> Result<CacheRead, OutputError> {
    let dir = cache.join(fingerprint);
    if !safe_hex(fingerprint) {
        return Ok((CacheDecision::Invalid("fingerprint"), Vec::new()));
    }
    match fs::symlink_metadata(&dir) {
        Ok(metadata) if is_link(&metadata) || !metadata.is_dir() => {
            return Ok((CacheDecision::Invalid("cache directory"), Vec::new()));
        },
        Ok(_) => {},
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {
            return Ok((CacheDecision::Missing, Vec::new()));
        },
        Err(cause) => return Err(error("inspect cache directory", &dir, cause)),
    }
    let manifest = dir.join("manifest.json");
    let manifest_metadata = match fs::symlink_metadata(&manifest) {
        Ok(value) => value,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {
            return Ok((CacheDecision::Invalid("manifest missing"), Vec::new()));
        },
        Err(cause) => return Err(error("inspect cache manifest", &manifest, cause)),
    };
    if !manifest_metadata.is_file() || is_link(&manifest_metadata) {
        return Ok((CacheDecision::Invalid("manifest file"), Vec::new()));
    }
    let bytes = match fs::read(&manifest) {
        Ok(bytes) => bytes,
        Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => {
            return Ok((CacheDecision::Invalid("manifest missing"), Vec::new()));
        },
        Err(cause) => return Err(error("read cache manifest", &manifest, cause)),
    };
    let entry: CacheEntry = match serde_json::from_slice(&bytes) {
        Ok(entry) => entry,
        Err(_) => return Ok((CacheDecision::Invalid("manifest decode"), Vec::new())),
    };
    if entry.schema != 1 || entry.fingerprint != fingerprint {
        return Ok((CacheDecision::Invalid("schema or fingerprint"), Vec::new()));
    }
    if entry.artifacts.len() != expected.len()
        || entry
            .artifacts
            .iter()
            .zip(expected)
            .any(|(record, name)| record.path != *name || !safe_artifact_name(name))
    {
        return Ok((CacheDecision::Invalid("artifact list"), Vec::new()));
    }
    let mut artifacts = Vec::with_capacity(expected.len());
    for artifact in entry.artifacts {
        match read_verified(&dir.join(&artifact.path), &artifact.digest)? {
            Some(bytes) => artifacts.push(PreparedArtifact {
                record: artifact,
                bytes,
            }),
            None => return Ok((CacheDecision::Invalid("artifact digest"), Vec::new())),
        }
    }
    Ok((CacheDecision::Hit, artifacts))
}

fn safe_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// Discard only a fingerprint-named directory directly beneath Folio's cache.
///
/// # Errors
/// Returns an error for invalid cache keys, unsafe directory entries, or cache removal failures.
pub(crate) fn discard_cache(
    cache: &Path,
    fingerprint: &str,
    expected: &[String],
) -> Result<(), OutputError> {
    if !safe_hex(fingerprint) {
        return Err(error("discard cache", cache, "invalid fingerprint"));
    }
    retention::remove_entry(
        &cache.join(fingerprint),
        expected.iter().map(String::as_str),
    )
}

/// Cache entries are immutable; concurrent or abandoned partial entries are misses.
///
/// # Errors
/// Returns an error for invalid cache keys, unsafe paths, or cache publication failures.
pub(crate) fn write_cache(
    cache: &Path,
    fingerprint: &str,
    artifacts: &[PreparedArtifact],
) -> Result<(), OutputError> {
    if !safe_hex(fingerprint) {
        return Err(error("write cache", cache, "invalid fingerprint"));
    }
    let dir = cache.join(fingerprint);
    match fs::create_dir(&dir) {
        Ok(()) => {},
        Err(cause) if cause.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(cause) => return Err(error("create cache entry", &dir, cause)),
    }
    if let Err(cause) = populate_cache(&dir, fingerprint, artifacts) {
        if let Err(cleanup) =
            retention::remove_entry(&dir, artifacts.iter().map(|a| a.record.path.as_str()))
        {
            tracing::warn!(%cleanup, "retained incomplete artifact cache");
        }
        return Err(cause);
    }
    Ok(())
}

fn populate_cache(
    dir: &Path,
    fingerprint: &str,
    artifacts: &[PreparedArtifact],
) -> Result<(), OutputError> {
    // An interrupted write is a miss. Its manifest still identifies the permitted files.
    let entry = CacheEntry {
        schema: 1,
        fingerprint: fingerprint.to_owned(),
        artifacts,
    };
    let bytes =
        serde_json::to_vec(&entry).map_err(|cause| error("encode cache manifest", dir, cause))?;
    let path = dir.join("manifest.json");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|cause| error("create cache manifest", &path, cause))?;
    file.write_all(&bytes)
        .map_err(|cause| error("write cache manifest", &path, cause))?;
    file.sync_all()
        .map_err(|cause| error("sync cache manifest", &path, cause))?;
    for artifact in artifacts {
        write_artifact(dir, &artifact.record.path, &artifact.bytes)?;
    }
    Ok(())
}

/// # Errors
/// Returns an error if the record cannot be serialized or written to the generation.
pub fn write_generation_manifest(dir: &Path, unit: &UnitRecord) -> Result<(), OutputError> {
    let path = dir.join("manifest.json");
    let bytes = serde_json::to_vec_pretty(unit)
        .map_err(|cause| error("encode generation manifest", &path, cause))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|cause| error("create generation manifest", &path, cause))?;
    file.write_all(&bytes)
        .map_err(|cause| error("write generation manifest", &path, cause))?;
    file.sync_all()
        .map_err(|cause| error("sync generation manifest", &path, cause))?;
    Ok(())
}

#[must_use]
pub fn safe_generation(path: &str, unit_id: &str) -> bool {
    let Some(id) = path.strip_prefix(&format!("{unit_id}/generations/")) else {
        return false;
    };
    !unit_id.is_empty() && unit_id.bytes().all(|byte| byte.is_ascii_hexdigit()) && generation_id(id)
}

fn generation_id(id: &str) -> bool {
    let Some(value) = id.strip_prefix('g') else {
        return false;
    };
    let mut parts = value.split('-');
    (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    }) && parts.next().is_none()
}

/// Publish one complete selection through a synced same-directory temporary file.
/// Rename replaces the prior index only after every generation has been verified.
///
/// # Errors
/// Returns an error if the success index cannot be serialized, staged, or replaced.
pub fn publish(build: &Path, result: &SuccessRecord) -> Result<(), OutputError> {
    if !verify_success(build, result)? {
        return Err(error(
            "publish build",
            build,
            "generation validation failed",
        ));
    }
    let path = build.join("last-success.json");
    let body = serde_json::to_vec_pretty(result)
        .map_err(|cause| error("encode success index", &path, cause))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|cause| error("read clock", build, cause))?
        .as_nanos();
    let staging = build.join(format!(
        ".last-success-{nanos:x}-{:x}.tmp",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)
        .map_err(|cause| error("create staged success index", &staging, cause))?;
    let operation = file
        .write_all(&body)
        .map_err(|cause| error("write staged success index", &staging, cause))
        .and_then(|()| {
            file.sync_all()
                .map_err(|cause| error("sync staged success index", &staging, cause))
        });
    drop(file);
    // The old index remains authoritative on failure. Its replacement must never
    // reference an abandoned generation when the caller rolls the outputs back.
    if let Err(cause) = operation.and_then(|()| {
        fs::rename(&staging, &path).map_err(|cause| error("publish success index", &path, cause))
    }) {
        if let Err(cleanup) = fs::remove_file(&staging) {
            tracing::warn!(path = %staging.display(), %cleanup, "could not remove staged success index");
        }
        return Err(cause);
    }
    info!(units = result.units.len(), path = %path.display(), "published build selection");
    Ok(())
}

/// An OS file lock is released on process exit, including abrupt termination.
pub struct BuildLock {
    _file: File,
}

impl BuildLock {
    /// Hold a shared lock through inspection so a publisher cannot retire the
    /// selected generation while its files and visible outputs are being read.
    ///
    /// # Errors
    /// Returns an error when the existing guard cannot be safely opened or locked.
    pub fn for_verification(build: &Path) -> Result<Self, OutputError> {
        let path = build.join(".publish.guard");
        if !existing_plain_artifact(&path)? {
            return Err(error(
                "inspect build guard",
                &path,
                "missing guard, run folio build first",
            ));
        }
        let file = File::open(&path).map_err(|cause| error("open build guard", &path, cause))?;
        file.try_lock_shared()
            .map_err(|cause| error("lock build for inspection", &path, cause))?;
        Ok(Self { _file: file })
    }

    /// # Errors
    /// Returns an error if the build publication guard cannot be created or is already held.
    pub fn acquire(build: &Path) -> Result<Self, OutputError> {
        let path = build.join(".publish.guard");
        if let Ok(metadata) = fs::symlink_metadata(&path)
            && (is_link(&metadata) || !metadata.is_file())
        {
            return Err(error("inspect build lock", &path, "not a plain file"));
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|cause| error("acquire build lock", &path, cause))?;
        file.try_lock()
            .map_err(|cause| error("lock build output", &path, cause))?;
        debug!(path = %path.display(), "acquired build lock");
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests;
