//! The URI owning an open buffer stays bound to its original path until didClose.
use std::{
    borrow::Cow,
    collections::HashMap,
    sync::{MutexGuard, OnceLock},
};

use folio_ide::{Documents, EditError, Range};

use super::{
    Arc, BTreeMap, LspError, Mutex, Path, PathBuf, PositionEncoding, project::DocumentIndex,
};
use crate::protocol::{canonical_or_parent, file_uri_path, path_to_uri};

#[derive(Default)]
pub(super) struct SessionDocuments {
    pub files: Documents,
    pub opened: OpenUris,
}

/// Workspace events update this table before routing the edit to individual projects.
/// Edit requests hold the same lock from their final version check through the response write.
#[derive(Clone, Default)]
pub(super) struct WorkspaceDocuments(Arc<Mutex<SessionDocuments>>);

impl WorkspaceDocuments {
    pub fn lock(&self) -> Result<MutexGuard<'_, SessionDocuments>, LspError> {
        self.0
            .lock()
            .map_err(|_poisoned| LspError::Protocol("workspace documents lock poisoned".into()))
    }
}

/// Queries share the current associations. Changes to text and versions stay in Documents.
#[derive(Clone, Default)]
pub(super) struct OpenUris {
    by_uri: Arc<BTreeMap<PathBuf, Arc<OpenUri>>>,
    by_path: Arc<OnceLock<HashMap<PathBuf, Arc<OpenUri>>>>,
}

/// A fresh identity on each open distinguishes a reused URI and version after close.
struct OpenUri {
    uri: String,
    path: PathBuf,
    // A second alias has a client document but no routed text. Remember it
    // until its own close, even if the original buffer has already closed.
    owns_buffer: bool,
}

/// One edit targets either a specific open session or a file with no live overlay.
pub(super) struct EditDocument {
    pub text: Arc<str>,
    key: PathBuf,
    target: EditTarget,
}

enum EditTarget {
    Open(Arc<OpenUri>, i32),
    Closed(PathBuf),
}

impl EditDocument {
    pub fn current(&self, live: &SessionDocuments) -> bool {
        let open = live.opened.by_uri.get(&self.key);
        match &self.target {
            EditTarget::Open(owner, version) => {
                open.is_some_and(|now| Arc::ptr_eq(owner, now))
                    && live.files.version(&owner.path) == Some(*version)
            },
            EditTarget::Closed(path) => open.is_none() && live.opened.document(path).is_none(),
        }
    }
}

impl OpenUris {
    pub fn path(&self, uri: &str) -> Option<&PathBuf> {
        let open = self.by_uri.get(&file_uri_path(uri)?)?;
        open.owns_buffer.then_some(&open.path)
    }

    pub fn rejected_path(&self, uri: &str) -> Option<&PathBuf> {
        let open = self.by_uri.get(&file_uri_path(uri)?)?;
        (!open.owns_buffer).then_some(&open.path)
    }

    fn bindings_mut(&mut self) -> &mut BTreeMap<PathBuf, Arc<OpenUri>> {
        self.by_path = Arc::default();
        Arc::make_mut(&mut self.by_uri)
    }

    /// References, symbols and diagnostics map many locations back to client
    /// URIs. Share the reverse lookup until an open or close changes ownership.
    fn document(&self, path: &Path) -> Option<&OpenUri> {
        self.by_path
            .get_or_init(|| {
                let mut paths = HashMap::with_capacity(self.by_uri.len());
                for open in self.by_uri.values() {
                    if open.owns_buffer {
                        paths.insert(open.path.clone(), Arc::clone(open));
                    } else {
                        // Keep evidence of a live alias when the owning buffer closes.
                        paths
                            .entry(open.path.clone())
                            .or_insert_with(|| Arc::clone(open));
                    }
                }
                paths
            })
            .get(path)
            .map(Arc::as_ref)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &PathBuf)> {
        self.by_uri
            .values()
            .filter(|open| open.owns_buffer)
            .map(|open| (open.uri.as_str(), &open.path))
    }

    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> { self.entries().map(|(_, path)| path) }

    pub fn resolve(&self, uri: &str) -> Option<PathBuf> {
        let key = file_uri_path(uri)?;
        match self.by_uri.get(&key) {
            Some(open) => open.owns_buffer.then(|| open.path.clone()),
            None => canonical_or_parent(&key),
        }
    }

    /// Never send edits or diagnostics for a new disk file under another buffer's URI.
    pub fn uri(&self, path: &Path) -> Option<Cow<'_, str>> {
        if let Some(open) = self.document(path) {
            return open.owns_buffer.then_some(Cow::Borrowed(&open.uri));
        }
        let uri = path_to_uri(path);
        (self.by_uri.is_empty() || !self.by_uri.contains_key(&file_uri_path(&uri)?))
            .then_some(Cow::Owned(uri))
    }
}

impl SessionDocuments {
    /// Capture the authoritative buffer without waiting for a semantic project snapshot.
    pub fn edit_document(
        &self,
        uri: &str,
        path: PathBuf,
        disk: impl FnOnce(&PathBuf) -> Option<Arc<str>>,
    ) -> Option<EditDocument> {
        let key = file_uri_path(uri)?;
        let (target, text) = match (self.opened.by_uri.get(&key), self.files.buffer(&path)) {
            (Some(owner), Some((version, text))) if owner.owns_buffer && owner.path == path => {
                (EditTarget::Open(Arc::clone(owner), version), text)
            },
            (None, None) if self.opened.document(&path).is_none() => {
                let text = disk(&path)?;
                (EditTarget::Closed(path), text)
            },
            // Another URI owns this path or the requested URI now names a different file.
            _ => return None,
        };
        Some(EditDocument { text, key, target })
    }

    /// Reject changes to any input used to verify the rename, including a new alias
    /// that would make a previously unversioned disk edit target an open editor.
    pub fn edits_current(
        &self,
        documents: &DocumentIndex,
        opened: &OpenUris,
        versions: &BTreeMap<PathBuf, i32>,
    ) -> bool {
        if versions
            .iter()
            .any(|(path, version)| self.files.version(path) != Some(*version))
        {
            return false;
        }
        Arc::ptr_eq(&self.opened.by_uri, &opened.by_uri)
            || self.opened.by_uri.iter().all(|(key, open)| {
                opened
                    .by_uri
                    .get(key)
                    .is_some_and(|old| Arc::ptr_eq(old, open))
                    || (!documents.paths.contains_key(&open.path)
                        && !documents.external_paths.contains_key(&open.path)
                        && !documents.uris.contains_key(&path_to_uri(key)))
            })
    }

    pub fn open(
        &mut self,
        uri: &str,
        version: i32,
        text: Arc<str>,
        resolve: impl FnOnce(&Path) -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        let key = file_uri_path(uri)?;
        if self.opened.by_uri.contains_key(&key) {
            tracing::warn!(uri, "ignored duplicate document open");
            return None;
        }
        let path = resolve(&key)?;
        let owns_buffer = !self.files.is_open(&path);
        if !owns_buffer {
            tracing::warn!(uri, "ignored document already open under another URI");
        } else if let Err(error) = self.files.open(&path, version, text) {
            tracing::warn!(?error, uri, "ignored document open");
            return None;
        }
        self.opened.bindings_mut().insert(
            key,
            Arc::new(OpenUri {
                uri: uri.to_owned(),
                path: path.clone(),
                owns_buffer,
            }),
        );
        owns_buffer.then_some(path)
    }

    pub fn change(
        &mut self,
        uri: &str,
        version: i32,
        changes: &[(Option<Range>, String)],
        encoding: PositionEncoding,
    ) -> Result<PathBuf, EditError> {
        let path = self.opened.path(uri).ok_or(EditError::NotOpen)?;
        self.files.change(path, version, changes, encoding)?;
        Ok(path.clone())
    }

    pub fn close(&mut self, uri: &str) -> Result<(), EditError> {
        let key = file_uri_path(uri).ok_or(EditError::UnknownDocument)?;
        let open = self.opened.by_uri.get(&key).ok_or(EditError::NotOpen)?;
        if open.owns_buffer {
            self.files.close(&open.path)?;
        }
        self.opened.bindings_mut().remove(&key);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
