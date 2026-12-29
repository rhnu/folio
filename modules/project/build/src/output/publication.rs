//! Output ownership checks, staged installation, and ordinary-failure rollback.

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use tracing::info;

use self::staging::{Pending, Staging};
use super::{
    OutputError, SuccessRecord, error, existing_output_directory, existing_plain_artifact,
    output_directory, publish, read_verified, safe_artifact_name, verify_published, verify_success,
};

mod staging;

/// The path keeps its spelling for installation or rollback. Canonical names are
/// only lookup keys and never authorize writes through a redirected path.
struct Revision<'a> {
    path: PathBuf,
    digest: &'a str,
}

type Owned<'a> = BTreeMap<PathBuf, Revision<'a>>;

struct Change<'a> {
    destination: PathBuf,
    prior: Option<Revision<'a>>,
    source: Option<Revision<'a>>,
}

/// Visible outputs are flat, but private generation and cache cleanup can
/// affect files anywhere below their managed directories.
#[derive(Clone, Copy)]
enum WriteScope {
    Flat,
    Recursive,
}

/// Check before staging or pruning any private entry, including on failure.
pub(crate) fn check_private_inputs(
    build: &Path,
    cache: &Path,
    pex_roots: &[&Path],
) -> Result<(), OutputError> {
    if pex_roots.is_empty() {
        return Ok(());
    }
    let mut spellings = Spellings::default();
    for directory in [build, cache] {
        spellings.check_inputs(
            &canonical_directory(directory)?,
            pex_roots,
            WriteScope::Recursive,
        )?;
    }
    Ok(())
}

fn canonical_directory(directory: &Path) -> Result<PathBuf, OutputError> {
    fs::canonicalize(directory)
        .map_err(|cause| error("resolve publication directory", directory, cause))
}

/// Publish the complete selected set to the configured output, preserving unrelated files.
/// Normal failures restore the prior files whenever no other writer has taken their place.
/// The canonical PEX dependency roots cover all binary inputs scanned recursively.
///
/// # Errors
/// Returns an error for unsafe outputs, ownership or digest conflicts, staging failures, or publication failures.
pub fn publish_project(
    project_root: &Path,
    build: &Path,
    previous: Option<&SuccessRecord>,
    result: &SuccessRecord,
    pex_roots: &[&Path],
) -> Result<(), OutputError> {
    if !verify_success(build, result)? {
        return Err(error(
            "publish output",
            build,
            "generation validation failed",
        ));
    }
    let output = output_directory(project_root, &result.output)?;
    let changes = preflight(project_root, build, previous, result, &output, pex_roots)?;
    let mut staging = Staging::default();
    let mut pending = changes
        .into_iter()
        .enumerate()
        .map(|(index, change)| staging.prepare(index, change))
        .collect::<Result<Vec<_>, _>>()?;

    let operation =
        install_outputs(&mut pending, project_root, result).and_then(|()| publish(build, result));
    if let Err(mut cause) = operation {
        for file in pending.iter().rev() {
            file.rollback(&mut cause);
        }
        return Err(cause);
    }
    for file in &pending {
        file.commit();
    }
    info!(output = %output.display(), changes = pending.len(), "published workspace output");
    Ok(())
}

/// Directory entries that differ only in case may be aliases on this volume.
/// Hard links with distinct names must remain separate ownership decisions.
fn existing_key(path: &Path) -> Result<Option<PathBuf>, OutputError> {
    if !existing_plain_artifact(path)? {
        return Ok(None);
    }
    fs::canonicalize(path)
        .map(Some)
        .map_err(|cause| error("resolve output artifact", path, cause))
}

/// Some volumes preserve the caller's spelling during canonicalization. Only
/// inspect directory entries when two existing paths differ solely by case.
#[derive(Default)]
struct Spellings {
    candidates: Option<BTreeMap<OsString, PathBuf>>,
    directories: BTreeMap<PathBuf, BTreeMap<OsString, bool>>,
}

impl Spellings {
    fn check_inputs(
        &mut self,
        directory: &Path,
        pex_roots: &[&Path],
        scope: WriteScope,
    ) -> Result<(), OutputError> {
        for root in pex_roots {
            if self.contains(root, directory)?
                || matches!(scope, WriteScope::Recursive) && self.contains(directory, root)?
            {
                return Err(error(
                    "protect PEX inputs",
                    directory,
                    format!("publication would modify PEX dependency {}", root.display()),
                ));
            }
        }
        Ok(())
    }

    /// Both paths are canonical. On volumes that preserve the caller's spelling,
    /// only a unique directory entry can establish a case-insensitive alias.
    fn contains(&mut self, root: &Path, path: &Path) -> Result<bool, OutputError> {
        if path.starts_with(root) {
            return Ok(true);
        }
        let mut components = path.components();
        if !root.components().all(|part| {
            components
                .next()
                .is_some_and(|other| part.as_os_str().eq_ignore_ascii_case(other.as_os_str()))
        }) {
            return Ok(false);
        }
        self.unique_alias(root, path)
    }

    fn destination_key(
        &mut self,
        owned: &Owned<'_>,
        destination: &Path,
    ) -> Result<Option<PathBuf>, OutputError> {
        let Some(key) = existing_key(destination)? else {
            return Ok(None);
        };
        if owned.contains_key(&key) {
            return Ok(Some(key));
        }
        let candidates = self.candidates.get_or_insert_with(|| {
            owned
                .iter()
                .map(|(key, prior)| (prior.path.as_os_str().to_ascii_lowercase(), key.clone()))
                .collect()
        });
        let candidate = candidates
            .get(&destination.as_os_str().to_ascii_lowercase())
            .and_then(|key| owned.get_key_value(key));
        if let Some((prior_key, prior)) = candidate
            && prior_key.as_os_str().eq_ignore_ascii_case(key.as_os_str())
            && prior.path != destination
            && self.unique_alias(&prior.path, destination)?
            && existing_plain_artifact(&prior.path)?
        {
            return Ok(Some(prior_key.clone()));
        }
        Ok(Some(key))
    }

    /// A case-sensitive parent can contain two separate directories or two
    /// hard links with matching folded names. Neither pair grants ownership.
    fn unique_alias(&mut self, prior: &Path, destination: &Path) -> Result<bool, OutputError> {
        let mut parent = PathBuf::new();
        for (left, right) in prior.components().zip(destination.components()) {
            if left != right {
                let entries = match self.directories.entry(parent.clone()) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => entry.insert(unique_names(&parent)?),
                };
                if entries.get(&left.as_os_str().to_ascii_lowercase()) != Some(&true) {
                    return Ok(false);
                }
            }
            parent.push(left);
        }
        Ok(true)
    }
}

fn unique_names(parent: &Path) -> Result<BTreeMap<OsString, bool>, OutputError> {
    let inspect = |cause| error("inspect output spellings", parent, cause);
    let mut names = BTreeMap::new();
    for entry in fs::read_dir(parent).map_err(inspect)? {
        names
            .entry(entry.map_err(inspect)?.file_name().to_ascii_lowercase())
            .and_modify(|unique| *unique = false)
            .or_insert(true);
    }
    Ok(names)
}

fn owned_outputs<'a>(
    project_root: &Path,
    previous: Option<&'a SuccessRecord>,
) -> Result<Owned<'a>, OutputError> {
    let mut owned = Owned::new();
    let Some(old) = previous else {
        return Ok(owned);
    };
    let Some(directory) = existing_output_directory(project_root, &old.output)? else {
        return Ok(owned);
    };
    for artifact in old.units.iter().flat_map(|unit| &unit.artifacts) {
        if !safe_artifact_name(&artifact.path) {
            return Err(error(
                "inspect prior output",
                &directory,
                "unsafe artifact name",
            ));
        }
        let path = directory.join(&artifact.path);
        let Some(key) = existing_key(&path)? else {
            continue;
        };
        if owned.contains_key(&key) {
            return Err(error("inspect prior output", &path, "ambiguous ownership"));
        }
        if read_verified(&path, &artifact.digest)?.is_none() {
            return Err(error("publish output", &path, "owned file was modified"));
        }
        owned.insert(
            key,
            Revision {
                path,
                digest: &artifact.digest,
            },
        );
    }
    Ok(owned)
}

/// Check each existing owned file once, including removals. Claiming a destination
/// consumes its old entry so a case-only rename cannot also schedule its removal.
fn preflight<'a>(
    project_root: &Path,
    build: &Path,
    previous: Option<&'a SuccessRecord>,
    result: &'a SuccessRecord,
    output: &Path,
    pex_roots: &[&Path],
) -> Result<Vec<Change<'a>>, OutputError> {
    let mut owned = owned_outputs(project_root, previous)?;
    let mut spellings = Spellings::default();
    let mut changes = Vec::new();
    for unit in &result.units {
        let generation = build.join(&unit.generation);
        for artifact in &unit.artifacts {
            let destination = output.join(&artifact.path);
            let key = spellings.destination_key(&owned, &destination)?;
            let source = Revision {
                path: generation.join(&artifact.path),
                digest: &artifact.digest,
            };
            if let Some(change) = select(&mut owned, destination, key, source)? {
                changes.push(change);
            }
        }
    }
    changes.extend(owned.into_values().map(|prior| Change {
        destination: prior.path.clone(),
        prior: Some(prior),
        source: None,
    }));
    if !pex_roots.is_empty() {
        for directory in changed_directories(&changes) {
            spellings.check_inputs(
                &canonical_directory(directory)?,
                pex_roots,
                WriteScope::Flat,
            )?;
        }
    }
    Ok(changes)
}

/// Include stale removals in the previous output as well as additions and
/// replacements. A matching artifact left in place does not touch its inputs.
fn changed_directories<'a>(changes: &'a [Change<'_>]) -> BTreeSet<&'a Path> {
    changes
        .iter()
        .flat_map(|change| {
            std::iter::once(change.destination.as_path())
                .chain(change.prior.as_ref().map(|old| old.path.as_path()))
        })
        .filter_map(Path::parent)
        .collect()
}

fn select<'a>(
    owned: &mut Owned<'a>,
    destination: PathBuf,
    key: Option<PathBuf>,
    source: Revision<'a>,
) -> Result<Option<Change<'a>>, OutputError> {
    let prior = match key {
        Some(key) => {
            let prior = owned.remove(&key).ok_or_else(|| {
                error(
                    "publish output",
                    &destination,
                    "existing file is not owned by Folio",
                )
            })?;
            if prior.digest == source.digest
                && prior.path.file_name() == destination.file_name()
                && key.file_name() == destination.file_name()
            {
                return Ok(None);
            }
            Some(prior)
        },
        None => None,
    };
    Ok(Some(Change {
        destination,
        prior,
        source: Some(source),
    }))
}

fn install_outputs(
    pending: &mut [Pending<'_>],
    project_root: &Path,
    result: &SuccessRecord,
) -> Result<(), OutputError> {
    for file in pending.iter_mut() {
        file.install()?;
    }
    // An earlier file (including an unchanged one) may have been saved while
    // installing a later file. Do not select a generation with stale output.
    if !verify_published(project_root, result)? {
        return Err(error(
            "publish output",
            project_root,
            "installed output changed",
        ));
    }
    for file in pending {
        file.verify_removal()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
