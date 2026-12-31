//! One connection multiplexes independent project generations, buffers and SDK views.
use folio_project_resolve::io::{self, SharedDeclarations};

use super::{
    Arc, BTreeMap, BTreeSet, FolioHome, Instant, LspError, Output, Path, PathBuf, PositionEncoding,
    Server, Value, canonical_or_parent, capabilities, documents::WorkspaceDocuments, editor, json,
    negotiate_encoding, parse_range, presentation, scheduling, send, settings, symbols,
    uri_to_path,
};
use crate::protocol::file_uri_path;

mod diagnostics;
mod discovery;
mod events;
mod refresh;
mod residency;
use discovery::{Discovery, project_id};

pub(crate) struct Workspace {
    pub(super) cwd: PathBuf,
    explicit: Option<PathBuf>,
    default_project: Option<PathBuf>,
    multi: bool,
    pub(super) output: Output,
    pub(super) home: FolioHome,
    pub(super) encoding: PositionEncoding,
    pub(super) client: capabilities::Client,
    preferences: Preferences,
    pub(super) queries: Arc<scheduling::QueryPool>,
    pub(super) shared: SharedDeclarations,
    discovery: Discovery,
    residency: residency::Residency,
    projects: BTreeMap<String, Server>,
    pub(super) documents: WorkspaceDocuments,
    diagnostics: diagnostics::Published,
    owners: BTreeMap<PathBuf, Option<String>>,
    pub(super) index: symbols::Index,
    shutdown: bool,
    refresh: refresh::Updates,
}

impl Workspace {
    pub(crate) fn new(
        cwd: PathBuf,
        explicit: Option<PathBuf>,
        output: Output,
        home: FolioHome,
    ) -> Self {
        Self {
            cwd,
            explicit,
            output,
            home,
            default_project: None,
            multi: false,
            encoding: PositionEncoding::Utf16,
            client: capabilities::Client::default(),
            preferences: Preferences::default(),
            queries: Arc::new(scheduling::QueryPool::new()),
            shared: SharedDeclarations::default(),
            discovery: Discovery::default(),
            residency: residency::Residency::default(),
            projects: BTreeMap::new(),
            documents: WorkspaceDocuments::default(),
            diagnostics: diagnostics::Published::default(),
            owners: BTreeMap::new(),
            index: symbols::Index::default(),
            shutdown: false,
            refresh: refresh::Updates::default(),
        }
    }

    fn initialize(&mut self, params: &Value, id: Option<&Value>) -> Result<(), LspError> {
        self.encoding = negotiate_encoding(params);
        self.client = capabilities::Client::read(params);
        self.preferences = Preferences::read(&params["initializationOptions"]);
        let options = &params["initializationOptions"]["folio"];
        self.multi = options["multiProject"].as_bool() == Some(true);
        self.discovery = Discovery::new(options);
        if self.explicit.is_none()
            && let Some(root) = params["rootUri"]
                .as_str()
                .and_then(uri_to_path)
                .or_else(|| params["rootPath"].as_str().map(PathBuf::from))
        {
            self.cwd = root;
        }
        if let Some(id) = id {
            capabilities::initialize(&self.output, self.encoding, id)?;
        }
        Ok(())
    }

    fn start(&mut self) -> Result<(), LspError> {
        if !self.multi {
            let manifest =
                io::discover(&self.cwd, self.explicit.as_deref()).unwrap_or_else(|error| {
                    tracing::debug!(?error, "retaining the requested manifest for recovery");
                    self.explicit
                        .clone()
                        .unwrap_or_else(|| self.cwd.join(io::MANIFEST_FILE))
                });
            self.default_project = Some(manifest.clone());
            self.ensure_project(manifest)?;
        }
        Ok(())
    }

    pub(super) fn project_settings(&self, manifest: &Path) -> &settings::EditorSettings {
        self.preferences
            .for_folder(self.discovery.folder_for(manifest))
    }

    fn configure(&mut self, value: &Value) {
        self.preferences = Preferences::read(value);
        for project in self.projects.values_mut() {
            let folder = project
                .manifest_path
                .as_deref()
                .and_then(|path| self.discovery.folder_for(path));
            let next = self.preferences.for_folder(folder);
            let current = &mut project.editor_settings;
            self.refresh.features.code_lens |= current.lenses != next.lenses;
            self.refresh.features.inlay_hint |= current.parameter_names != next.parameter_names
                || current.inferred_types != next.inferred_types;
            current.clone_from(next);
        }
    }

    fn ensure_project(&mut self, manifest: PathBuf) -> Result<String, LspError> {
        let id = project_id(&manifest);
        if !self.projects.contains_key(&id) {
            self.discovery.unpark(&id);
            self.discovery.register(&manifest);
            let mut project = Server::new(self, manifest, &id, self.residency.generation_floor());
            project.reload_report(true)?;
            self.projects.insert(id.clone(), project);
        }
        Ok(id)
    }

    pub(crate) fn poll_background(&mut self) -> Result<bool, LspError> {
        let mut rebind = false;
        for project in self.projects.values_mut() {
            let previous = project.diagnostics_generation;
            project.poll_background()?;
            rebind |= std::mem::take(&mut project.updates.routes);
            self.diagnostics.dirty |= previous != project.diagnostics_generation;
            self.refresh.watches |= std::mem::take(&mut project.updates.watches);
            if std::mem::take(&mut project.updates.refresh) {
                self.refresh.all();
            }
        }
        if rebind && !self.shutdown {
            self.diagnostics.dirty = true;
            self.rebind_all(None)?;
        }
        if !self.shutdown {
            // A newly selected source may already have an unsaved buffer in another project.
            // Route all such buffers before admitting requests against a ready snapshot.
            for project in self
                .projects
                .values_mut()
                .filter(|p| !p.loading && !p.deferred.is_empty())
            {
                project.poll_deferred()?;
            }
            if self.residency.recheck {
                self.prune_idle(None)?;
            }
            if std::mem::take(&mut self.diagnostics.dirty) {
                self.publish_diagnostics()?;
            }
            self.flush_updates()?;
        }
        Ok(!self.shutdown
            && (self.residency.recheck || self.projects.values().any(|p| p.reload.busy())))
    }

    pub(crate) fn handle(&mut self, message: &Value) -> Result<bool, LspError> {
        let started = Instant::now();
        let Some(method) = message["method"].as_str() else {
            if let Some(error) = message.get("error") {
                tracing::warn!(id=?message.get("id"),%error,"LSP client request failed");
            }
            return Ok(false);
        };
        let params = &message["params"];
        let id = message.get("id");
        match method {
            "exit" => return Ok(true),
            "shutdown" => {
                self.shutdown = true;
                self.index.cancel_all();
                for mut project in std::mem::take(&mut self.projects).into_values() {
                    project.stop(false)?;
                }
                if let Some(id) = id {
                    self.reply(id, &Value::Null)?;
                }
            },
            _ if self.shutdown => {
                if let Some(id) = id {
                    self.error(id, -32600, "server is shutting down")?;
                }
            },
            "initialize" => self.initialize(params, id)?,
            "initialized" => self.start()?,
            "$/cancelRequest" => {
                self.index.cancel(&params["id"]);
                for project in self.projects.values_mut() {
                    project.cancel_request(params)?;
                }
                self.queries.cancel(&params["id"].to_string());
            },
            "textDocument/didOpen" => self.open(params)?,
            "textDocument/didChange" => self.change(params)?,
            "textDocument/didClose" => self.close(params)?,
            "textDocument/didSave" => {
                self.inputs_changed(params["textDocument"]["uri"].as_str().into_iter())?;
            },
            "workspace/didChangeWatchedFiles" => self.inputs_changed(
                params["changes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["uri"].as_str()),
            )?,
            "folio/manifestsChanged" => self.inputs_changed(uris(params))?,
            "folio/workspaceManifests" => self.index.discover(
                uris(params)
                    .filter_map(uri_to_path)
                    .filter(|p| p.file_name().is_some_and(|n| n == io::MANIFEST_FILE)),
            ),
            "folio/symbolFilesChanged" => {
                for path in uris(params).filter_map(uri_to_path) {
                    self.index.invalidate(&path);
                }
            },
            "workspace/didChangeConfiguration" => self.configure(&params["settings"]),
            "workspace/symbol" => {
                if let Some(id) = id {
                    let documents = symbols::SearchDocuments::capture(&*self.documents.lock()?);
                    self.index.search(
                        id,
                        params["query"].as_str().unwrap_or(""),
                        &self.projects,
                        |manifest, path| self.discovery.source(manifest, path).is_some(),
                        documents,
                        self.transport(),
                    );
                }
            },
            _ => {
                if let Some(id) = id {
                    self.request(id, method, params, started)?;
                }
            },
        }
        tracing::debug!(
            method,
            elapsed_us = started.elapsed().as_micros(),
            "handled LSP message"
        );
        Ok(false)
    }

    fn transport(&self) -> symbols::Transport {
        symbols::Transport {
            pool: Arc::clone(&self.queries),
            output: Arc::clone(&self.output),
            home: self.home.clone(),
            encoding: self.encoding,
        }
    }

    fn request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        received: Instant,
    ) -> Result<(), LspError> {
        match method {
            "textDocument/hover"
            | "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/implementation"
            | "textDocument/references"
            | "textDocument/documentHighlight"
            | "textDocument/completion"
            | "textDocument/codeAction"
            | "completionItem/resolve"
            | "textDocument/codeLens"
            | "codeLens/resolve"
            | "textDocument/inlayHint"
            | "textDocument/prepareRename"
            | "textDocument/rename"
            | "folio/declarationContent"
            | "textDocument/signatureHelp"
            | "textDocument/documentSymbol"
            | "textDocument/semanticTokens/full"
            | "textDocument/formatting" => {},
            _ => return self.error(id, -32601, "method not found"),
        }
        let uri = if method == "codeLens/resolve" {
            params["data"]["uri"].as_str()
        } else {
            params["textDocument"]["uri"]
                .as_str()
                .or_else(|| params["uri"].as_str())
        }
        .unwrap_or("");
        let mut path = self.documents.lock()?.opened.resolve(uri);
        let resolve = matches!(method, "completionItem/resolve" | "codeLens/resolve");
        let project_id = if resolve {
            params["data"]["project"].as_str().map(str::to_owned)
        } else if let Some(owner) = presentation::virtual_project(uri) {
            if method == "folio/declarationContent" && presentation::virtual_owner(uri).is_some() {
                self.wake_declaration(owner)?;
            }
            Some(owner.to_owned())
        } else {
            path.as_ref()
                .and_then(|p| self.owner_for_query(p))
                .map(str::to_owned)
        };
        let Some(project) = project_id.as_ref().and_then(|key| self.projects.get(key)) else {
            if resolve || params.get("folioProject").is_some() {
                return self.error(id, -32801, "project is no longer active");
            }
            return self.reply(id, &editor::empty_answer(method));
        };
        if method == "completionItem/resolve" {
            let Some(source) = project.completion_path(&params["data"]) else {
                return self.error(id, -32801, "completion candidate expired");
            };
            path = Some(source);
        }
        if resolve
            && path.as_deref().and_then(|p| self.owner_for_query(p)) != Some(&project.project_id)
        {
            return self.error(id, -32801, "document ownership changed; request a new item");
        }
        if method == "textDocument/formatting" {
            // Only manifest-enabled Reed roots are eligible. A selected PSC
            // dependency can also have an editable live buffer outside the root.
            let language = path.as_deref().and_then(|path| {
                if path.extension()?.eq_ignore_ascii_case("psc") {
                    project
                        .format_dialect
                        .map(folio_profiles::SourceLanguage::Papyrus)
                } else {
                    self.discovery.source(project.manifest_path.as_ref()?, path)
                }
            });
            return project.format_document(id, params, path, language, received);
        }
        if method == "textDocument/documentSymbol"
            && let Some(path) = path.as_ref()
            && let Some(manifest) = project.manifest_path.as_ref()
            && let Some(language) = self.discovery.source(manifest, path)
            && let Some((_, text)) = self.documents.lock()?.files.buffer(path)
        {
            self.index
                .document(id, path, text, language, project, self.transport());
            return Ok(());
        }
        self.projects
            .get_mut(&project.project_id.clone())
            .expect("routed active project")
            .editor_request(id.clone(), method, params, path, received)
    }

    fn owner_for_query(&self, path: &Path) -> Option<&str> {
        if let Some(owner) = self.owners.get(path) {
            return owner.as_deref();
        }
        // For a closed source, prefer the deepest active source root. A declaration
        // consumer can answer only when no active project owns the source itself.
        self.projects
            .iter()
            .rev()
            .filter_map(|(id, project)| {
                let manifest = project.manifest_path.as_deref()?;
                let input = self.discovery.input(
                    manifest,
                    path,
                    project.project.as_ref().map(|p| p.documents.as_ref()),
                )?;
                Some((input, id))
            })
            .max_by_key(|(input, _)| *input)
            .map(|(_, id)| id.as_str())
    }

    fn reply(&self, id: &Value, result: &Value) -> Result<(), LspError> {
        send(
            &self.output,
            &json!({"jsonrpc":"2.0","id":id,"result":result}),
        )
    }

    fn error(&self, id: &Value, code: i32, message: &str) -> Result<(), LspError> {
        send(
            &self.output,
            &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
        )
    }
}

/// Read-only APIs and shared dependencies inherit the querying project's settings.
#[derive(Default)]
struct Preferences {
    window: settings::EditorSettings,
    folders: BTreeMap<PathBuf, settings::EditorSettings>,
}

impl Preferences {
    fn read(value: &Value) -> Self {
        let folders = value["folio"]["folderEditors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some((
                    uri_to_path(entry["folder"].as_str()?)?,
                    settings::EditorSettings::from_editor(&entry["editor"]),
                ))
            })
            .collect();
        Self {
            window: settings::EditorSettings::read(value),
            folders,
        }
    }

    fn for_folder(&self, folder: Option<&Path>) -> &settings::EditorSettings {
        folder
            .and_then(|path| self.folders.get(path))
            .unwrap_or(&self.window)
    }
}

fn uris(params: &Value) -> impl Iterator<Item = &str> {
    params["uris"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

#[cfg(test)]
mod tests;
