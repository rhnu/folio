//! Keep the document selected at routing time until the response retires its request id.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(in crate::server) struct PendingQueries {
    // A virtual declaration belongs to the project itself and has no physical document.
    documents: BTreeMap<String, Option<PathBuf>>,
    cancelled: BTreeSet<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum DeferredAction {
    Wait,
    Cancel,
    Submit(Option<PathBuf>),
}

impl PendingQueries {
    /// The client reads generated declarations before it opens the resulting document.
    pub(in crate::server) fn has_virtual_request(&self) -> bool {
        self.documents.values().any(Option::is_none)
    }

    pub(super) fn register(&mut self, id: String, path: Option<PathBuf>) {
        self.documents.insert(id, path);
    }

    pub(in crate::server) fn cancel(&mut self, id: &str) -> bool {
        self.documents.contains_key(id) && self.cancelled.insert(id.to_owned())
    }

    pub(in crate::server) fn cancel_document(&mut self, path: &Path) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        for (id, document) in &self.documents {
            if document.as_deref() == Some(path) && self.cancelled.insert(id.clone()) {
                ids.insert(id.clone());
            }
        }
        ids
    }

    pub(super) fn is_cancelled(&self, id: &str) -> bool { self.cancelled.contains(id) }

    /// Transfer the original binding to a worker only after the project is ready.
    pub(super) fn poll(&mut self, id: &str, loading: bool, stale: bool) -> DeferredAction {
        if stale || self.is_cancelled(id) {
            self.finish(id);
            DeferredAction::Cancel
        } else if loading {
            DeferredAction::Wait
        } else {
            DeferredAction::Submit(self.finish(id))
        }
    }

    pub(super) fn finish(&mut self, id: &str) -> Option<PathBuf> {
        self.cancelled.remove(id);
        self.documents.remove(id).flatten()
    }
}

#[cfg(test)]
mod tests;
