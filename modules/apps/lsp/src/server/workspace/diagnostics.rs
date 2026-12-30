//! Only the workspace publishes or clears a URI, even when several roots contain it.
use std::sync::atomic::Ordering;

use super::{Arc, BTreeMap, LspError, PathBuf, Value, Workspace, json, send};
use crate::server::documents::SessionDocuments;

#[derive(Default)]
pub(super) struct Published {
    pub dirty: bool,
    entries: BTreeMap<String, Entry>,
}

struct Entry {
    owner: String,
    path: PathBuf,
    version: Option<i32>,
    values: Arc<[Value]>,
}

impl Workspace {
    pub(super) fn publish_diagnostics(&mut self) -> Result<(), LspError> {
        let live = self.documents.lock()?;
        let mut next = BTreeMap::new();
        for (id, server) in &self.projects {
            let current = server.diagnostics_generation == server.generation.load(Ordering::SeqCst);
            for (path, values) in &server.diagnostics {
                // Ownership is independent of the arrival order and of whether the owner
                // has any issues. An empty set from the owner suppresses every other set.
                // A manifest owns its own errors even when loading failed before
                // publishing a semantic project or discovering any source files.
                let manifest = server.manifest_path.as_ref() == Some(path);
                if !manifest && self.owner_for_query(path) != Some(id.as_str()) {
                    continue;
                }
                let Some(uri) = live.opened.uri(path) else {
                    continue;
                };
                let version = if manifest {
                    None
                } else {
                    live.files.version(path)
                };
                if current {
                    if version.is_some()
                        && server
                            .project
                            .as_ref()
                            .and_then(|p| p.resolved.root_text(path))
                            .map(AsRef::as_ref)
                            != live.files.text(path)
                    {
                        continue;
                    }
                } else if !self.diagnostics.can_retain(&uri, id, path, version) {
                    // A stale result may stay visible for an unchanged binding while
                    // checking finishes, but must never be rebound to another version.
                    continue;
                }
                next.insert(
                    uri.into_owned(),
                    Entry {
                        owner: id.clone(),
                        path: path.clone(),
                        version,
                        values: Arc::clone(values),
                    },
                );
            }
        }
        let output = &self.output;
        self.diagnostics
            .replace(next, &live, |uri, version, values| {
                send(
                    output,
                    &json!({"jsonrpc":"2.0","method":"textDocument/publishDiagnostics","params":{
                "uri":uri,"version":version,"diagnostics":values}}),
                )
            })
    }
}

impl Published {
    fn can_retain(
        &self,
        uri: &str,
        owner: &str,
        path: &std::path::Path,
        version: Option<i32>,
    ) -> bool {
        self.entries
            .get(uri)
            .is_some_and(|old| old.owner == owner && old.path == path && old.version == version)
    }

    fn replace(
        &mut self,
        next: BTreeMap<String, Entry>,
        live: &SessionDocuments,
        mut publish: impl FnMut(&str, Option<i32>, &[Value]) -> Result<(), LspError>,
    ) -> Result<(), LspError> {
        // Clients may normalize two spellings to one editor. Clear an old alias first.
        for uri in self.entries.keys().filter(|uri| !next.contains_key(*uri)) {
            let version = live
                .opened
                .path(uri)
                .and_then(|path| live.files.version(path));
            publish(uri, version, &[])?;
        }
        for (uri, entry) in &next {
            if self.entries.get(uri).is_none_or(|old| {
                old.version != entry.version
                    || (!Arc::ptr_eq(&old.values, &entry.values) && old.values != entry.values)
            }) {
                publish(uri, entry.version, &entry.values)?;
            }
        }
        self.entries = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
