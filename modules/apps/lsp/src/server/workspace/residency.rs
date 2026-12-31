//! Keep one idle project ready for reopening. A routed input keeps every consumer active.
use std::sync::atomic::Ordering;

use super::{BTreeMap, BTreeSet, LspError, Workspace};
use crate::server::documents::OpenUris;

#[derive(Default)]
pub(super) struct Residency {
    idle: Option<String>,
    declarations: BTreeMap<String, BTreeSet<String>>,
    generation_floor: u64,
    pub recheck: bool,
}

impl Residency {
    pub fn open_declaration(&mut self, id: &str, owner: String) {
        self.declarations
            .entry(id.to_owned())
            .or_default()
            .insert(owner);
        if self.idle.as_deref() == Some(id) {
            self.idle = None;
        }
    }

    pub fn close_declaration(&mut self, id: &str, owner: &str) {
        if let Some(open) = self.declarations.get_mut(id) {
            open.remove(owner);
            if open.is_empty() {
                self.declarations.remove(id);
            }
        }
    }

    /// A missing manifest retires the project, but VS Code keeps the virtual
    /// document open while it displays the unavailable declaration message.
    pub fn has_declarations(&self, id: &str) -> bool { self.declarations.contains_key(id) }

    fn evictions<'a>(
        &mut self,
        projects: impl Iterator<Item = (&'a str, &'a OpenUris)>,
        last_owner: Option<&str>,
        reading: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        self.recheck = false;
        let idle = projects
            .filter(|(id, opened)| {
                if opened.paths().next().is_some() || self.has_declarations(id) {
                    return false;
                }
                if reading(id) {
                    // Concurrent declaration opens may still be waiting for analysis.
                    self.recheck = true;
                    return false;
                }
                true
            })
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        // A single close may leave several overlapping roots idle. Prefer the
        // query owner, then a newly idle consumer over the previously idle one.
        let keep = idle
            .iter()
            .copied()
            .max_by_key(|&id| (Some(id) == last_owner, Some(id) != self.idle.as_deref()));
        self.idle = keep.map(str::to_owned);
        idle.into_iter()
            .filter(|&id| Some(id) != keep)
            .map(str::to_owned)
            .collect()
    }

    /// Reopened projects can reuse local completion IDs, never their old generation.
    pub fn generation_floor(&self) -> u64 { self.generation_floor }

    fn retired(&mut self, id: &str, generation: u64) {
        self.generation_floor = self.generation_floor.max(generation);
        if self.idle.as_deref() == Some(id) {
            self.idle = None;
        }
    }
}

impl Workspace {
    /// VS Code reads the virtual document before sending didOpen.
    pub(super) fn wake_declaration(&mut self, id: &str) -> Result<(), LspError> {
        if let Some(manifest) = self.discovery.parked_manifest(id) {
            if manifest.is_file() {
                self.ensure_project(manifest.to_owned())?;
                self.rebind_all(Some(id))?;
            } else {
                self.discovery.unpark(id);
            }
        }
        Ok(())
    }

    /// Check only after the entire binding batch. A project may lose one
    /// input and acquire another in the same provider update.
    pub(super) fn prune_idle(&mut self, last_owner: Option<&str>) -> Result<(), LspError> {
        if self.multi {
            let active = &self.projects;
            let projects = active
                .iter()
                .map(|(id, project)| (id.as_str(), &project.documents.opened));
            let reading = |id: &str| {
                active[id]
                    .pending
                    .lock()
                    .is_ok_and(|queries| queries.has_virtual_request())
            };
            for id in self.residency.evictions(projects, last_owner, reading) {
                if let Some(path) = &self.projects[&id].manifest_path {
                    self.discovery.park(&id, path);
                }
                self.retire_project(&id)?;
            }
        }
        Ok(())
    }

    pub(super) fn retire_project(&mut self, id: &str) -> Result<(), LspError> {
        let Some(mut server) = self.projects.remove(id) else {
            return Ok(());
        };
        server.stop(true)?;
        self.residency
            .retired(id, server.generation.load(Ordering::SeqCst));
        if let Some(manifest) = &server.manifest_path {
            self.index.release(manifest);
        }
        self.diagnostics.dirty = true;
        self.refresh.watches = true;
        self.refresh.all();
        tracing::debug!(project = id, "retired LSP project");
        Ok(())
    }
}

#[cfg(test)]
mod tests;
