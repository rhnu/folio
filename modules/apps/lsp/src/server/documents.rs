//! The URI owning an open buffer stays bound to its original path until didClose.
use std::{borrow::Cow, sync::MutexGuard};

use folio_ide::{Documents, EditError, Range};

use super::{
    Arc, BTreeMap, LspError, Mutex, Path, PathBuf, PositionEncoding, project::DocumentIndex,
};
use crate::protocol::{file_uri_path, path_to_uri, uri_to_path};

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
pub(super) struct OpenUris(Arc<BTreeMap<PathBuf, Arc<OpenUri>>>);

/// A fresh identity on each open distinguishes a reused URI and version after close.
struct OpenUri {
    uri: String,
    path: PathBuf,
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
        let open = live.opened.0.get(&self.key);
        match &self.target {
            EditTarget::Open(owner, version) => {
                open.is_some_and(|now| Arc::ptr_eq(owner, now))
                    && live.files.version(&owner.path) == Some(*version)
            },
            EditTarget::Closed(path) => open.is_none() && !live.files.is_open(path),
        }
    }
}

impl OpenUris {
    pub fn path(&self, uri: &str) -> Option<&PathBuf> {
        Some(&self.0.get(&file_uri_path(uri)?)?.path)
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &PathBuf)> {
        self.0.values().map(|open| (open.uri.as_str(), &open.path))
    }

    pub fn paths(&self) -> impl Iterator<Item = &PathBuf> { self.0.values().map(|open| &open.path) }

    pub fn resolve(&self, uri: &str) -> Option<PathBuf> {
        self.path(uri).cloned().or_else(|| uri_to_path(uri))
    }

    /// Never send edits or diagnostics for a new disk file under another buffer's URI.
    pub fn uri(&self, path: &Path) -> Option<Cow<'_, str>> {
        if let Some(open) = self.0.values().find(|open| open.path == path) {
            return Some(Cow::Borrowed(&open.uri));
        }
        let uri = path_to_uri(path);
        (self.0.is_empty() || self.path(&uri).is_none()).then_some(Cow::Owned(uri))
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
        let (target, text) = match (self.opened.0.get(&key), self.files.buffer(&path)) {
            (Some(owner), Some((version, text))) if owner.path == path => {
                (EditTarget::Open(Arc::clone(owner), version), text)
            },
            (None, None) => {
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
        Arc::ptr_eq(&self.opened.0, &opened.0)
            || self.opened.0.iter().all(|(key, open)| {
                opened.0.get(key).is_some_and(|old| Arc::ptr_eq(old, open))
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
        if self.opened.0.contains_key(&key) {
            tracing::warn!(uri, "ignored duplicate document open");
            return None;
        }
        let path = resolve(&key)?;
        if self.files.version(&path).is_some() {
            tracing::warn!(uri, "ignored document already open under another URI");
            return None;
        }
        if let Err(error) = self.files.open(&path, version, text) {
            tracing::warn!(?error, uri, "ignored document open");
            return None;
        }
        Arc::make_mut(&mut self.opened.0).insert(
            key,
            Arc::new(OpenUri {
                uri: uri.to_owned(),
                path: path.clone(),
            }),
        );
        Some(path)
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
        let open = self.opened.0.get(&key).ok_or(EditError::NotOpen)?;
        self.files.close(&open.path)?;
        Arc::make_mut(&mut self.opened.0).remove(&key);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
