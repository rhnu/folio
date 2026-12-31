//! Discover ancestors only for opened sources, caching misses as well as hits.
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use folio_profiles::SourceLanguage;
use folio_project_model::{DependencyKind, Manifest};
use folio_project_resolve::io::{MANIFEST_FILE, load_manifest};
use serde_json::Value;

use crate::{
    protocol::{canonical_or_parent, client_path, uri_to_path},
    server::project::DocumentIndex,
};

/// Deeper source roots take precedence for closed files. Open sources use discovery.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Input {
    Dependency,
    Source(usize),
}

#[derive(Default)]
pub(super) struct Discovery {
    pub folders: Vec<PathBuf>,
    overrides: BTreeMap<PathBuf, PathBuf>,
    ancestors: BTreeMap<PathBuf, Option<PathBuf>>,
    manifests: BTreeMap<PathBuf, Option<Layout>>,
    // An opaque declaration URI can reopen a known manifest without a workspace scan.
    parked: BTreeMap<String, PathBuf>,
}

#[derive(Clone, PartialEq, Eq)]
struct Layout {
    manifest: Manifest,
    source: PathBuf,
    dependencies: Vec<PathBuf>,
    modules: Vec<PathBuf>,
}

impl Layout {
    fn read(path: &Path) -> Option<Self> {
        let base = path.parent()?;
        let (_, manifest) = load_manifest(base, Some(path))
            .map_err(|error| {
                tracing::debug!(?error, ?path, "manifest unavailable for editor discovery");
            })
            .ok()?;
        let source = base.join(&manifest.source_path.value);
        let source = canonical_or_parent(&source)
            .filter(|actual| actual.starts_with(base))
            .unwrap_or(source);
        let paths = |kind| {
            manifest
                .dependencies
                .iter()
                .filter(|d| d.kind == kind)
                .filter_map(|d| canonical_or_parent(&base.join(&d.path.value)))
                .collect()
        };
        let dependencies = paths(DependencyKind::Psc);
        let modules = paths(DependencyKind::Reed);
        Some(Self {
            manifest,
            source,
            dependencies,
            modules,
        })
    }

    fn contains(&self, path: &Path) -> bool { self.exclusion(path).is_none() }

    fn exclusion(&self, path: &Path) -> Option<&'static str> {
        if !path.starts_with(&self.source) {
            return Some("This file is outside the source directory configured under [paths].");
        }
        if self.manifest.includes_source(path) {
            return None;
        }
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("reed"))
        {
            return Some("Reed is disabled. Set reed = true under [experimental].");
        }
        Some("This file extension is not enabled by the project.")
    }
}

impl Discovery {
    pub fn new(options: &Value) -> Self {
        let mut folders: Vec<_> = options["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| uri_to_path(v.as_str()?))
            .collect();
        folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        let overrides = options["manifests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some((
                    uri_to_path(item["folder"].as_str()?)?,
                    uri_to_path(item["manifest"].as_str()?)?,
                ))
            })
            .collect();
        // Restore just the manifests of still-open virtual API tabs. A didOpen
        // wakes the appropriate project without scanning the entire workspace.
        let parked = options["declarationManifests"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|uri| uri_to_path(uri.as_str()?))
            .filter(|path| path.file_name().is_some_and(|name| name == MANIFEST_FILE))
            .map(|path| (project_id(&path), path))
            .collect();
        Self {
            folders,
            overrides,
            parked,
            ..Self::default()
        }
    }

    /// Overrides can point outside their folder. Otherwise the deepest root wins.
    pub fn folder_for(&self, manifest: &Path) -> Option<&Path> {
        self.folders
            .iter()
            .find(|root| {
                self.overrides
                    .get(*root)
                    .is_some_and(|path| path == manifest)
            })
            .or_else(|| self.folders.iter().find(|root| manifest.starts_with(root)))
            .map(PathBuf::as_path)
    }

    fn find(&mut self, file: &Path) -> Result<PathBuf, String> {
        let folder = self.folders.iter().find(|root| file.starts_with(root));
        if let Some(explicit) = folder.and_then(|root| self.overrides.get(root)) {
            return Ok(explicit.clone());
        }
        let mut visited = Vec::new();
        let mut found = None;
        for dir in file.parent().into_iter().flat_map(Path::ancestors) {
            if folder.is_some()
                && let Some(cached) = self.ancestors.get(dir)
            {
                found.clone_from(cached);
                break;
            }
            if folder.is_some() {
                visited.push(dir.to_owned());
            }
            let candidate = dir.join(MANIFEST_FILE);
            match candidate.try_exists() {
                Ok(true) => {
                    found = Some(candidate);
                    break;
                },
                Err(error) => {
                    tracing::warn!(?candidate, ?error, "cannot inspect candidate manifest");
                    return Err(format!(
                        "Could not inspect {}. {error}",
                        client_path(&candidate).display()
                    ));
                },
                Ok(false) => {},
            }
            if folder.is_some_and(|root| root == dir) {
                break;
            }
        }
        for path in visited {
            self.ancestors.insert(path, found.clone());
        }
        found.ok_or_else(|| String::from("No folio.toml found for this file."))
    }

    pub fn register(&mut self, path: &Path) {
        self.manifests
            .entry(path.to_owned())
            .or_insert_with(|| Layout::read(path));
    }

    /// Reopening a retired project must rediscover its layout after watches stop.
    pub fn park(&mut self, id: &str, path: &Path) {
        self.parked.insert(id.to_owned(), path.to_owned());
        self.manifests.remove(path);
        self.ancestors
            .retain(|_, found| found.as_deref() != Some(path));
    }

    pub fn parked_manifest(&self, id: &str) -> Option<&Path> {
        self.parked.get(id).map(PathBuf::as_path)
    }

    pub fn unpark(&mut self, id: &str) { self.parked.remove(id); }

    pub fn changed(&mut self, path: &Path) -> bool {
        self.ancestors
            .retain(|dir, _| !path.parent().is_some_and(|p| dir.starts_with(p)));
        if !path.exists() {
            self.unpark(&project_id(path));
            return self.manifests.remove(path).is_some();
        }
        let layout = Layout::read(path);
        let changed = layout.is_none() || self.manifests.get(path) != Some(&layout);
        self.manifests.insert(path.to_owned(), layout);
        changed
    }

    pub fn owner(&mut self, path: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
        let manifest = match explicit {
            Some(p) => p.to_owned(),
            None => self.find(path)?,
        };
        self.register(&manifest);
        // A broken manifest owns its own error, never silently inherit a parent's SDK.
        if let Some(reason) = self.manifests[&manifest]
            .as_ref()
            .and_then(|layout| layout.exclusion(path))
        {
            return Err(format!("{reason}\n{}", client_path(&manifest).display()));
        }
        Ok(manifest)
    }

    pub fn source(&self, manifest: &Path, path: &Path) -> Option<SourceLanguage> {
        let layout = self.manifests.get(manifest)?.as_ref()?;
        layout
            .contains(path)
            .then(|| SourceLanguage::for_path(path, layout.manifest.compilation.dialect()))
    }

    /// Every containing root needs the buffer, including unsaved files absent from
    /// the previous index. For PSC dependencies the selected providers are authoritative.
    pub fn input(
        &self,
        manifest: &Path,
        path: &Path,
        index: Option<&DocumentIndex>,
    ) -> Option<Input> {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("reed"))
            && self
                .manifests
                .get(manifest)
                .and_then(Option::as_ref)
                .is_some_and(|layout| layout.modules.iter().any(|root| path.starts_with(root)))
        {
            return Some(Input::Dependency);
        }
        if self.source(manifest, path).is_some()
            || index.is_some_and(|i| i.paths.contains_key(path))
        {
            return Some(Input::Source(manifest.components().count()));
        }
        let selected = index.map_or_else(
            || self.dependency(manifest, path),
            |i| i.external_paths.contains_key(path),
        );
        selected.then_some(Input::Dependency)
    }

    fn dependency(&self, manifest: &Path, path: &Path) -> bool {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("psc"))
        {
            return false;
        }
        self.manifests
            .get(manifest)
            .and_then(Option::as_ref)
            .is_some_and(|layout| {
                layout
                    .dependencies
                    .iter()
                    .any(|root| path.starts_with(root))
            })
    }
}

pub(super) fn project_id(path: &Path) -> String {
    blake3::hash(path.as_os_str().as_encoded_bytes()).to_hex()[..32].to_owned()
}

#[cfg(test)]
mod tests;
