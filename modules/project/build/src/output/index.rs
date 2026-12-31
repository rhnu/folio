//! Ownership comes from a structurally valid success index. Internal copies
//! must also exist and match before a build can reuse the selected generation.

use std::{collections::BTreeSet, fs, path::Path};

use folio_project_model::{PackageId, SourceId};

use super::{
    ArtifactRecord, OutputError, SuccessRecord, UnitRecord, error, is_link, read_verified,
    safe_artifact_name, safe_generation, safe_hex, safe_workspace_path,
};

/// A damaged internal generation can still identify the last successful publication.
#[derive(Debug)]
pub enum IndexRead {
    Missing,
    Incomplete(SuccessRecord),
    Complete(SuccessRecord),
}

pub(super) fn valid_artifacts(artifacts: &[ArtifactRecord]) -> bool {
    let mut scripts = BTreeSet::new();
    artifacts.iter().all(|artifact| {
        let Some(stem) = artifact.path.strip_suffix(".pex") else {
            return false;
        };
        artifact.kind == "pex"
            && safe_artifact_name(&artifact.path)
            && safe_hex(&artifact.digest)
            && !artifact.format.is_empty()
            && artifact.script == stem.to_ascii_lowercase()
            && scripts.insert(&artifact.script)
            && valid_source(&artifact.source_path, stem)
    })
}

/// Only PSC output spelling is derived from the file stem. Multiple Reed
/// declarations can legitimately share a single portable source path.
fn valid_source(source: &str, stem: &str) -> bool {
    let path = Path::new(source);
    safe_workspace_path(source)
        && path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("reed")
                || (extension.eq_ignore_ascii_case("psc")
                    && path.file_stem() == Some(stem.as_ref()))
        })
}

pub(crate) fn unit_id(package: &PackageId, target: &str) -> String {
    ownership_id(&(package, target))
}

fn ownership_id(identity: &impl serde::Serialize) -> String {
    let bytes = serde_json::to_vec(identity).expect("build identity is serializable");
    blake3::hash(&bytes).to_hex().to_string()
}

pub(super) fn valid_unit(unit: &UnitRecord) -> bool {
    let package = PackageId {
        name: unit.package.clone(),
        version: Some(unit.package_version.clone()),
        source: SourceId::Project,
    };
    let expected = match unit.recorded_profile.as_deref() {
        None => unit_id(&package, &unit.target),
        Some("") => return false,
        Some(profile) => ownership_id(&(&package, &unit.target, profile)),
    };
    !unit.package.is_empty()
        && !unit.package_version.is_empty()
        && unit.package_source == serde_json::json!({"source_kind":"project"})
        && !unit.target.is_empty()
        && unit.unit_id == expected
        && safe_hex(&unit.fingerprint)
        && safe_generation(&unit.generation, &unit.unit_id)
        && valid_artifacts(&unit.artifacts)
        && unit
            .artifacts
            .iter()
            .all(|artifact| artifact.source_package == unit.package)
}

fn valid_index(record: &SuccessRecord) -> bool {
    // Version 2 contains exactly one root build unit. Dependencies never emit PEX.
    record.schema == 2
        && safe_workspace_path(&record.output)
        && matches!(record.units.as_slice(), [unit] if valid_unit(unit))
}

/// # Errors
/// Returns an error for an unreadable or untrusted index. Never claim ownership
/// based on a cache hit, an orphan generation or matching output bytes alone.
pub fn read_index(build: &Path) -> Result<IndexRead, OutputError> {
    let path = build.join("last-success.json");
    if !super::existing_plain_artifact(&path)? {
        return Ok(IndexRead::Missing);
    }
    let bytes = fs::read(&path).map_err(|cause| error("read success index", &path, cause))?;
    let record: SuccessRecord = serde_json::from_slice(&bytes)
        .map_err(|cause| error("decode success index", &path, cause))?;
    if !valid_index(&record) {
        return Err(error(
            "verify success index",
            &path,
            "inconsistent or unsupported ownership record, restore a valid index before replacing outputs",
        ));
    }
    if verify_generations(build, &record)? {
        Ok(IndexRead::Complete(record))
    } else {
        Ok(IndexRead::Incomplete(record))
    }
}

/// Check both the selection and all internal generation files.
///
/// # Errors
/// Returns an error if recorded generation paths or artifact contents cannot be inspected safely.
pub fn verify_success(build: &Path, result: &SuccessRecord) -> Result<bool, OutputError> {
    Ok(valid_index(result) && verify_generations(build, result)?)
}

fn verify_generations(build: &Path, result: &SuccessRecord) -> Result<bool, OutputError> {
    for unit in &result.units {
        let dir = build.join(&unit.generation);
        let unit_root = build.join(&unit.unit_id);
        let generations = unit_root.join("generations");
        for part in [&unit_root, &generations, &dir] {
            let Ok(metadata) = fs::symlink_metadata(part) else {
                return Ok(false);
            };
            if is_link(&metadata) || !metadata.is_dir() {
                return Ok(false);
            }
        }
        let manifest = dir.join("manifest.json");
        let Ok(manifest_metadata) = fs::symlink_metadata(&manifest) else {
            return Ok(false);
        };
        if !manifest_metadata.is_file() || is_link(&manifest_metadata) {
            return Ok(false);
        }
        let manifest_bytes = match fs::read(&manifest) {
            Ok(bytes) => bytes,
            Err(cause) if cause.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(cause) => return Err(error("read generation manifest", &manifest, cause)),
        };
        let Ok(persisted) = serde_json::from_slice::<UnitRecord>(&manifest_bytes) else {
            return Ok(false);
        };
        if &persisted != unit {
            return Ok(false);
        }
        for artifact in &unit.artifacts {
            if read_verified(&dir.join(&artifact.path), &artifact.digest)?.is_none() {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
