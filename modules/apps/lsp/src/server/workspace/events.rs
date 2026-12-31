//! Buffer ownership is stable through edits. Reconsider it on manifest or provider changes.
use super::{
    Arc, BTreeSet, LspError, PathBuf, Value, Workspace, canonical_or_parent, file_uri_path, io,
    json, parse_range, presentation, send,
};
use crate::protocol::client_path;

impl Workspace {
    pub(super) fn open(&mut self, params: &Value) -> Result<(), LspError> {
        let doc = &params["textDocument"];
        if let (Some(uri), Some(version), Some(text)) = (
            doc["uri"].as_str(),
            doc["version"].as_i64(),
            doc["text"].as_str(),
        ) && let Ok(version) = i32::try_from(version)
        {
            if let Some(id) = presentation::virtual_project(uri) {
                if self.multi
                    && let Some(owner) = presentation::virtual_owner(uri)
                {
                    self.residency.open_declaration(id, owner);
                    self.wake_declaration(id)?;
                }
                return Ok(());
            }
            let path =
                self.documents
                    .lock()?
                    .open(uri, version, Arc::from(text), canonical_or_parent);
            let Some(path) = path else {
                let alias = self.documents.lock()?.opened.rejected_path(uri).cloned();
                if let Some(alias) = alias {
                    self.diagnostics.dirty = true;
                    self.index.edit(&alias);
                    if self.multi {
                        self.notify_owner(uri, None, Some(
                            "This file is open under another path. Close both copies and reopen this one to enable project features.",
                        ))?;
                    }
                }
                return Ok(());
            };
            self.diagnostics.dirty = true;
            let count = self.projects.len();
            self.bind(uri, &path)?;
            if self.projects.len() != count && self.owners.len() > 1 {
                self.rebind_all(None)?;
            } else {
                self.prune_idle(None)?;
            }
        }
        Ok(())
    }

    pub(super) fn change(&mut self, params: &Value) -> Result<(), LspError> {
        let doc = &params["textDocument"];
        let (Some(uri), Some(version), Some(changes)) = (
            doc["uri"].as_str(),
            doc["version"].as_i64(),
            params["contentChanges"].as_array(),
        ) else {
            return Ok(());
        };
        let Some(parsed) = changes
            .iter()
            .map(|change| {
                let range = if let Some(range) = change.get("range") {
                    Some(parse_range(range)?)
                } else {
                    None
                };
                Some((range, change["text"].as_str()?.to_owned()))
            })
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(());
        };
        let Ok(version) = i32::try_from(version) else {
            return Ok(());
        };
        let update = {
            let mut documents = self.documents.lock()?;
            documents
                .change(uri, version, &parsed, self.encoding)
                .map(|path| {
                    let (_, text) = documents
                        .files
                        .buffer(&path)
                        .expect("updated live document");
                    (path, text)
                })
        };
        match update {
            Ok((path, text)) => {
                self.diagnostics.dirty = true;
                self.index.edit(&path);
                for project in self
                    .projects
                    .values_mut()
                    .filter(|p| p.documents.files.is_open(&path))
                {
                    project
                        .documents
                        .files
                        .open(&path, version, Arc::clone(&text))
                        .expect("project received a newer buffer");
                    project.update_document(&path)?;
                }
            },
            Err(error) => tracing::warn!(?error, uri, "ignored document change"),
        }
        Ok(())
    }

    pub(super) fn close(&mut self, params: &Value) -> Result<(), LspError> {
        let Some(uri) = params["textDocument"]["uri"].as_str() else {
            return Ok(());
        };
        if let Some(id) = presentation::virtual_project(uri) {
            if self.multi
                && let Some(owner) = presentation::virtual_owner(uri)
            {
                self.residency.close_declaration(id, &owner);
                self.prune_idle(Some(id))?;
            }
            return Ok(());
        }
        let path = {
            let mut documents = self.documents.lock()?;
            if let Some(alias) = documents.opened.rejected_path(uri).cloned() {
                documents.close(uri).expect("known document alias");
                drop(documents);
                self.index.edit(&alias);
                self.diagnostics.dirty = true;
                return Ok(());
            }
            documents.opened.path(uri).cloned()
        };
        let Some(path) = path else {
            return Ok(());
        };
        self.cancel_owner_requests(&path)?;
        self.index.edit(&path);
        {
            let mut documents = self.documents.lock()?;
            documents.close(uri).expect("known live buffer");
            documents.files.remove_disk(&path);
        }
        self.diagnostics.dirty = true;
        let owner = self.owners.remove(&path).flatten();
        for project in self
            .projects
            .values_mut()
            .filter(|p| p.documents.files.is_open(&path))
        {
            project.detach(uri, &path)?;
        }
        self.prune_idle(owner.as_deref())
    }

    /// Never hold the workspace document lock while waiting for project publication.
    fn cancel_owner_requests(&mut self, path: &std::path::Path) -> Result<(), LspError> {
        if let Some(Some(id)) = self.owners.get(path)
            && let Some(project) = self.projects.get_mut(id)
        {
            project.cancel_document(path)?;
        }
        Ok(())
    }

    pub(super) fn rebind_all(&mut self, preferred: Option<&str>) -> Result<(), LspError> {
        let opened = self.documents.lock()?.opened.clone();
        for (uri, path) in opened.entries() {
            self.bind(uri, path)?;
        }
        self.prune_idle(preferred)
    }

    fn bind(&mut self, uri: &str, path: &PathBuf) -> Result<(), LspError> {
        let root = self.discovery.owner(path, self.default_project.as_deref());
        let (root_owner, reason) = match root {
            Ok(manifest) => (Some(self.ensure_project(manifest)?), None),
            Err(reason) => (None, Some(reason)),
        };
        let mut dependency_owner = None;
        let (version, text) = self
            .documents
            .lock()?
            .files
            .buffer(path)
            .expect("routing live buffer");
        for (id, project) in &mut self.projects {
            // Recursive source roots can overlap, while discovery has one query owner.
            let manifest = project
                .manifest_path
                .as_deref()
                .expect("active project manifest");
            let input = self.discovery.input(
                manifest,
                path,
                project.project.as_ref().map(|p| p.documents.as_ref()),
            );
            let attached = project.documents.files.is_open(path);
            if root_owner.as_ref() == Some(id) || input.is_some() {
                if dependency_owner.is_none() && input == Some(super::discovery::Input::Dependency)
                {
                    dependency_owner = Some(id.clone());
                }
                if !attached
                    && project
                        .documents
                        .open(uri, version, Arc::clone(&text), |_| Some(path.clone()))
                        .is_some()
                {
                    project.update_document(path)?;
                }
            } else if attached {
                project.detach(uri, path)?;
            }
        }
        let owner = root_owner.or(dependency_owner);
        let changed = self.owners.get(path) != Some(&owner);
        if changed {
            self.cancel_owner_requests(path)?;
            self.index.edit(path);
            self.diagnostics.dirty = true;
        }
        // A manifest edit can change the exclusion reason without assigning an owner.
        if self.multi && (changed || owner.is_none()) {
            self.notify_owner(uri, owner.as_deref(), reason.as_deref())?;
        }
        if changed {
            self.owners.insert(path.clone(), owner);
        }
        Ok(())
    }

    fn notify_owner(
        &self,
        uri: &str,
        owner: Option<&str>,
        reason: Option<&str>,
    ) -> Result<(), LspError> {
        let mut params = json!({"uri":uri,"project":owner});
        if owner.is_none() {
            params["reason"] = json!(reason);
        }
        send(
            &self.output,
            &json!({"jsonrpc":"2.0","method":"folio/ownership","params":params}),
        )
    }

    pub(super) fn inputs_changed<'a>(
        &mut self,
        uris: impl Iterator<Item = &'a str>,
    ) -> Result<(), LspError> {
        let mut paths = BTreeSet::new();
        let mut declared = BTreeSet::new();
        let mut manifests = BTreeSet::new();
        let opened = self.documents.lock()?.opened.clone();
        for uri in uris {
            if let Some(original) = opened.path(uri) {
                paths.insert(original.clone());
            }
            if let Some(logical) = file_uri_path(uri) {
                let path = canonical_or_parent(&logical).unwrap_or_else(|| logical.clone());
                if path.file_name().is_some_and(|n| n == io::MANIFEST_FILE) {
                    manifests.insert(path);
                } else {
                    declared.insert(logical);
                    paths.insert(path);
                }
            }
        }
        let mut rebind = false;
        for manifest in manifests {
            if !self.discovery.changed(&manifest) {
                // An unopened mod may only have been seen by workspace symbol discovery.
                if !manifest.exists() {
                    self.index.manifest_changed(&manifest);
                }
                continue;
            }
            self.index.manifest_changed(&manifest);
            rebind = true;
            let id = super::project_id(&manifest);
            if self.multi && !manifest.exists() {
                self.retire_project(&id)?;
            } else if let Some(project) = self.projects.get_mut(&id) {
                project.reload_report(true)?;
            } else if self.multi
                && self.residency.has_declarations(&id)
                && self.discovery.folder_for(&manifest).is_some()
                && manifest.is_file()
            {
                // Physical buffers are rebound below. An open declaration tab
                // receives no new didOpen when its manifest reappears.
                self.ensure_project(manifest)?;
            }
        }
        for path in &paths {
            self.index.invalidate(path);
        }
        if !paths.is_empty() {
            for project in self.projects.values_mut() {
                // A replaced alias can resolve outside all previously selected inputs.
                // Only structural watches need the original spelling. A source save
                // still follows the single canonical path through targeted refresh.
                if project
                    .watchers_plan
                    .as_ref()
                    .is_some_and(|plan| declaration_changed(plan, &declared))
                {
                    project.reload_report(true)?;
                } else {
                    project.inputs_changed(&paths)?;
                }
            }
        }
        if rebind {
            self.rebind_all(None)?;
        }
        Ok(())
    }
}

fn declaration_changed(plan: &io::WatchPlan, declared: &BTreeSet<PathBuf>) -> bool {
    plan.files.iter().any(|file| {
        let logical = client_path(file);
        declared.iter().any(|changed| logical.starts_with(changed))
    })
}

#[cfg(test)]
mod tests;
