//! Editor queries run against immutable inputs and share cancellation and publication.
use folio_hir::Symbol;
use folio_source::{SourceSpan, TextRange};

use super::{
    Arc, BTreeMap, FileId, Instant, LspError, Mutex, Ordering, PathBuf, PositionEncoding, Server,
    Value,
    documents::{OpenUris, SessionDocuments},
    json, presentation,
    project::EditorProject,
    requests, scheduling, send, settings, uri_to_path,
};
use crate::protocol::{parse_position, range_json};

mod completions;
mod features;
mod navigation;
mod pending;
pub(super) use completions::CompletionCache;
use pending::DeferredAction;
pub(super) use pending::PendingQueries;

#[derive(Clone)]
pub(super) struct QueryContext {
    project_id: String,
    project: EditorProject,
    opened: OpenUris,
    versions: BTreeMap<PathBuf, i32>,
    encoding: PositionEncoding,
    generation: u64,
    settings: settings::EditorSettings,
    markdown: bool,
    commands: bool,
    virtual_documents: bool,
    completions: CompletionCache,
}

pub(super) type QueryResult = Result<Value, (i32, String)>;

/// The optional project header consists of complete lines. The IDE indexes
/// only the provider's body so a path change can reuse the same syntax.
struct ExternalDocument {
    body: Arc<folio_ide::DeclarationDocument>,
    header: String,
}

impl ExternalDocument {
    fn into_text(mut self) -> String {
        self.header.push_str(self.body.text());
        self.header
    }

    fn offset(
        &self,
        mut position: folio_ide::Position,
        encoding: PositionEncoding,
    ) -> Option<usize> {
        position.line = position
            .line
            .checked_sub(u32::try_from(self.header.lines().count()).ok()?)?;
        self.body.positions().offset(position, encoding)
    }

    fn range(&self, span: TextRange, encoding: PositionEncoding) -> Option<folio_ide::Range> {
        let mut range = self.body.positions().range(span, encoding)?;
        let lines = u32::try_from(self.header.lines().count()).ok()?;
        range.start.line = range.start.line.checked_add(lines)?;
        range.end.line = range.end.line.checked_add(lines)?;
        Some(range)
    }

    fn declaration_range(
        &self,
        symbol: &Symbol,
        encoding: PositionEncoding,
    ) -> Option<folio_ide::Range> {
        self.range(self.body.span(symbol)?, encoding)
    }
}

enum EditorQuery {
    Semantic(QueryContext),
    Formatting(requests::Formatting),
}

impl EditorQuery {
    fn answer_cancellable(
        &mut self,
        method: &str,
        params: &Value,
        obsolete: &Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> QueryResult {
        if obsolete() {
            return Err((-32800, "request cancelled".into()));
        }
        match self {
            Self::Semantic(context) => {
                context.project.view = context.project.view.with_cancellation(Arc::clone(obsolete));
                context.answer(method, params)
            },
            Self::Formatting(query) => query.answer(),
        }
    }

    /// Called under both publication and workspace locks, held through the response write.
    fn check_edits(&self, live: &SessionDocuments, result: QueryResult) -> QueryResult {
        match self {
            Self::Semantic(context)
                if !live.edits_current(
                    &context.project.documents,
                    &context.opened,
                    &context.versions,
                ) =>
            {
                Err((-32801, "open buffers changed during workspace edit".into()))
            },
            Self::Formatting(query) if !query.document.current(live) => {
                Err((-32801, "document changed during formatting".into()))
            },
            _ => result,
        }
    }
}

#[derive(Clone, Copy)]
struct QueryTiming {
    received: Instant,
    loading_wait_us: u128,
    context_started: Instant,
}

/// Retains the original arrival time while the matching project snapshot is loading.
pub(super) struct DeferredQuery {
    id: Value,
    method: String,
    params: Value,
    generation: u64,
    received: Instant,
}

/// Only interchangeable automatic requests may supersede each other while waiting.
fn query_meta(
    project: &str,
    id: &str,
    generation: u64,
    method: &str,
    params: &Value,
) -> scheduling::QueryMeta {
    let interactive = matches!(
        method,
        "textDocument/completion"
            | "completionItem/resolve"
            | "textDocument/hover"
            | "textDocument/signatureHelp"
            | "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/documentSymbol"
            | "textDocument/documentHighlight"
    );
    let coalesce_key = matches!(
        method,
        "textDocument/semanticTokens/full" | "textDocument/codeLens" | "textDocument/inlayHint"
    )
    .then(|| format!("{method}:{params}"));
    scheduling::QueryMeta {
        project: project.to_owned(),
        id: id.into(),
        generation,
        interactive,
        coalesce_key,
    }
}

/// Move large result arrays directly into the envelope without copying every location.
fn query_response(id: &Value, result: QueryResult) -> Value {
    let mut response = json!({"jsonrpc":"2.0","id":id});
    match result {
        Ok(value) => response["result"] = value,
        Err((code, message)) => response["error"] = json!({"code":code,"message":message}),
    }
    response
}

/// Retire bookkeeping before making a response visible: clients may then reuse its id.
fn finish_request(
    pending: &Mutex<PendingQueries>,
    key: &str,
    publish: impl FnOnce() -> Result<(), LspError>,
) -> Result<(), LspError> {
    if let Ok(mut items) = pending.lock() {
        items.finish(key);
    }
    publish()
}

impl Server {
    pub(super) fn completion_path(&self, data: &Value) -> Option<PathBuf> {
        let file = self
            .completions
            .file(data["completion"].as_u64()?, data["generation"].as_u64()?)?;
        self.project.as_ref()?.documents.files.get(&file).cloned()
    }

    /// A live buffer can be formatted before project analysis finishes. Closed files
    /// can only use an already published source from the current generation.
    pub(super) fn format_document(
        &self,
        id: &Value,
        params: &Value,
        path: Option<PathBuf>,
        language: Option<folio_profiles::SourceLanguage>,
        received: Instant,
    ) -> Result<(), LspError> {
        let context_started = Instant::now();
        let Some(uri) = params["textDocument"]["uri"].as_str() else {
            return self.error(id, -32602, "missing document URI");
        };
        let Some(path) = path else {
            return self.error(id, -32602, "invalid document URI");
        };
        let query = requests::Formatting::capture(
            &*self.workspace_documents.lock()?,
            uri,
            path.clone(),
            language,
            self.encoding,
            self.project.as_ref().filter(|_| !self.loading),
        );
        let Some(query) = query else {
            return self.reply(id, &json!([]));
        };
        self.submit_query(
            id.clone(),
            "textDocument/formatting",
            params,
            Some(path),
            EditorQuery::Formatting(query),
            QueryTiming {
                received,
                loading_wait_us: 0,
                context_started,
            },
        )
    }

    pub(super) fn editor_request(
        &mut self,
        id: Value,
        method: &str,
        params: &Value,
        path: Option<PathBuf>,
        received: Instant,
    ) -> Result<(), LspError> {
        if let Some(revision) = params["folioGeneration"].as_u64()
            && (params["folioProject"].as_str() != Some(self.project_id.as_str())
                || revision != self.generation.load(Ordering::SeqCst))
        {
            return self.error(
                &id,
                -32801,
                "navigation belongs to an obsolete project snapshot",
            );
        }
        if self.shutdown {
            return self.error(&id, -32800, "server is shutting down");
        }
        if self.loading {
            if matches!(method, "completionItem/resolve" | "codeLens/resolve") {
                return self.error(&id, -32801, "project snapshot changed; request a new item");
            }
            if matches!(
                method,
                "textDocument/semanticTokens/full"
                    | "textDocument/codeLens"
                    | "textDocument/inlayHint"
            ) {
                return self.reply(&id, &empty_answer(method));
            }
            // Outlines have no standard refresh notification. Keep their request,
            // along with interactive queries, until the matching snapshot is ready.
            if self.deferred.len() >= 64 {
                return self.error(&id, -32800, "loading query queue is full");
            }
            self.pending
                .lock()
                .map_err(|_poisoned| LspError::Protocol("pending lock poisoned".into()))?
                .register(id.to_string(), path);
            self.deferred.push_back(DeferredQuery {
                id,
                method: method.to_owned(),
                params: params.clone(),
                generation: self.generation.load(Ordering::SeqCst),
                received,
            });
            return Ok(());
        }
        self.enqueue_query(id, method, params, path, received, 0)
    }

    fn enqueue_query(
        &self,
        id: Value,
        method: &str,
        params: &Value,
        path: Option<PathBuf>,
        received: Instant,
        loading_wait_us: u128,
    ) -> Result<(), LspError> {
        let context_started = Instant::now();
        let Some(mut context) = self.query_context() else {
            return self.reply(&id, &empty_answer(method));
        };
        if matches!(method, "textDocument/rename" | "textDocument/codeAction")
            && !context.capture_edit_inputs(&*self.workspace_documents.lock()?)
        {
            return self.error(&id, -32801, "open buffers differ from the project snapshot");
        }
        self.submit_query(
            id,
            method,
            params,
            path,
            EditorQuery::Semantic(context),
            QueryTiming {
                received,
                loading_wait_us,
                context_started,
            },
        )
    }

    fn submit_query(
        &self,
        id: Value,
        method: &str,
        params: &Value,
        path: Option<PathBuf>,
        mut query: EditorQuery,
        timing: QueryTiming,
    ) -> Result<(), LspError> {
        let QueryTiming {
            received,
            loading_wait_us,
            context_started,
        } = timing;
        let (generation, edits) = match &query {
            EditorQuery::Semantic(context) => (
                context.generation,
                matches!(method, "textDocument/rename" | "textDocument/codeAction"),
            ),
            EditorQuery::Formatting(_) => (self.generation.load(Ordering::SeqCst), true),
        };
        let workspace = edits.then(|| self.workspace_documents.clone());
        let method = method.to_owned();
        let params = params.clone();
        let pending = Arc::clone(&self.pending);
        let output = Arc::clone(&self.output);
        let publication = Arc::clone(&self.publication);
        let key = id.to_string();
        pending
            .lock()
            .map_err(|_poisoned| LspError::Protocol("pending lock poisoned".into()))?
            .register(key.clone(), path);
        let rejected_id = id.clone();
        let obsolete = self.query_cancellation(generation, key.clone());
        let meta = query_meta(&self.project_id, &key, generation, &method, &params);
        let cancel_queued =
            self.queued_cancellation(id.clone(), method.clone(), received, loading_wait_us);
        let context_us = context_started.elapsed().as_micros();
        let queued = Instant::now();
        let accepted = self.queries.submit(
            meta,
            move || {
                let started = Instant::now();
                let queue_wait_us = queued.elapsed().as_micros();
                let result = query.answer_cancellable(&method, &params, &obsolete);
                let query_us = started.elapsed().as_micros();
                let publication_started = Instant::now();
                // The handler cannot invalidate or cancel between this check and the write.
                let publication_guard = publication.lock();
                let live = workspace
                    .as_ref()
                    .map(super::documents::WorkspaceDocuments::lock)
                    .transpose();
                let result = if publication_guard.is_err() || live.is_err() {
                    Err((-32603, "publication state unavailable".into()))
                } else if obsolete() {
                    Err((-32800, "request cancelled".into()))
                } else if let Ok(Some(documents)) = &live {
                    query.check_edits(documents, result)
                } else {
                    result
                };
                let publication_wait_us = publication_started.elapsed().as_micros();
                let cancelled_response = result.as_ref().is_err_and(|error| error.0 == -32800);
                let response_started = Instant::now();
                let response = query_response(&id, result);
                if let Err(error) = finish_request(&pending, &key, || send(&output, &response)) {
                    tracing::error!(%error, method, "failed to send editor query response");
                }
                drop(live);
                drop(publication_guard);
                tracing::debug!(
                    method,
                    generation,
                    loading_wait_us,
                    context_us,
                    queue_wait_us,
                    query_us,
                    publication_wait_us,
                    response_us = response_started.elapsed().as_micros(),
                    elapsed_us = received.elapsed().as_micros(),
                    cancelled = cancelled_response,
                    "completed editor query"
                );
            },
            cancel_queued,
        );
        if !accepted {
            return self.reject_query(&rejected_id);
        }
        Ok(())
    }

    fn query_cancellation(
        &self,
        request_generation: u64,
        key: String,
    ) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let generation = Arc::clone(&self.generation);
        let pending = Arc::clone(&self.pending);
        Arc::new(move || {
            requests::request_stale(
                request_generation,
                generation.load(Ordering::SeqCst),
                pending.lock().is_ok_and(|items| items.is_cancelled(&key)),
            )
        })
    }

    fn reject_query(&self, id: &Value) -> Result<(), LspError> {
        if let Ok(mut pending) = self.pending.lock() {
            pending.finish(&id.to_string());
        }
        tracing::warn!(%id, "editor query queue full");
        self.error(id, -32800, "editor query queue is full; retry request")
    }

    /// A task evicted from the queue never starts the normal query handler.
    fn queued_cancellation(
        &self,
        id: Value,
        method: String,
        received: Instant,
        loading_wait_us: u128,
    ) -> impl FnOnce() + Send + use<> {
        let output = Arc::clone(&self.output);
        let pending = Arc::clone(&self.pending);
        move || {
            let response = query_response(&id, Err((-32800, "queued request cancelled".into())));
            if let Err(error) =
                finish_request(&pending, &id.to_string(), || send(&output, &response))
            {
                tracing::error!(%error, method, "failed to send query cancellation");
            }
            tracing::debug!(
                method,
                loading_wait_us,
                elapsed_us = received.elapsed().as_micros(),
                "cancelled queued editor query"
            );
        }
    }

    /// Capture all query inputs before a worker starts using the immutable generation.
    fn query_context(&self) -> Option<QueryContext> {
        let project = self.project.as_ref()?;
        Some(QueryContext {
            project_id: self.project_id.clone(),
            project: project.clone(),
            opened: self.documents.opened.clone(),
            versions: BTreeMap::new(),
            encoding: self.encoding,
            generation: self.generation.load(Ordering::SeqCst),
            settings: self.editor_settings.clone(),
            markdown: self.client.presentation.markdown,
            commands: self.client.presentation.commands,
            virtual_documents: self.client.presentation.declaration_documents,
            completions: self.completions.clone(),
        })
    }

    pub(super) fn poll_deferred(&mut self) -> Result<(), LspError> {
        for query in std::mem::take(&mut self.deferred) {
            let stale = self.shutdown || query.generation != self.generation.load(Ordering::SeqCst);
            let action = self
                .pending
                .lock()
                .map_err(|_poisoned| LspError::Protocol("pending lock poisoned".into()))?
                .poll(&query.id.to_string(), self.loading, stale);
            match action {
                DeferredAction::Wait => self.deferred.push_back(query),
                DeferredAction::Cancel => {
                    self.error(&query.id, -32800, "loading query cancelled")?;
                    tracing::debug!(
                        method = query.method,
                        generation = query.generation,
                        elapsed_us = query.received.elapsed().as_micros(),
                        "cancelled deferred editor query"
                    );
                },
                DeferredAction::Submit(path) => self.enqueue_query(
                    query.id,
                    &query.method,
                    &query.params,
                    path,
                    query.received,
                    query.received.elapsed().as_micros(),
                )?,
            }
        }
        Ok(())
    }
}

impl QueryContext {
    /// Use the connection's authoritative URI and version even when a different
    /// manifest owns navigation for a source that this project also compiles.
    fn capture_edit_inputs(&mut self, live: &SessionDocuments) -> bool {
        self.opened = live.opened.clone();
        let index = &self.project.documents;
        for path in self.opened.paths() {
            let Some((version, text)) = live.files.buffer(path) else {
                return false;
            };
            if let Some(file) = index.paths.get(path) {
                if self.project.view.analysis().text(*file) != Some(text.as_ref()) {
                    return false;
                }
            } else if let Some(owner) = index.external_paths.get(path) {
                if self
                    .project
                    .declaration_source(owner)
                    .is_none_or(|(_, selected)| selected != text)
                {
                    return false;
                }
            } else {
                continue;
            }
            self.versions.insert(path.clone(), version);
        }
        true
    }

    fn answer(&self, method: &str, params: &Value) -> QueryResult {
        match method {
            "textDocument/hover"
            | "textDocument/definition"
            | "textDocument/declaration"
            | "textDocument/references"
            | "textDocument/implementation"
            | "textDocument/documentHighlight"
            | "folio/declarationContent" => self.navigation(method, params),
            _ => self.features(method, params),
        }
    }

    fn file(&self, uri: &str) -> Option<FileId> {
        if presentation::virtual_project(uri) == Some(self.project_id.as_str())
            && let Some((owner, folio_hir::SourceLanguage::Reed)) = presentation::virtual_owner(uri)
        {
            return self.project.view.analysis().reed_module_file(&owner);
        }
        if let Some(path) = self.opened.path(uri) {
            return self.project.documents.paths.get(path).copied();
        }
        if let Some(file) = self.project.documents.uris.get(uri) {
            return Some(*file);
        }
        // Selected dependency snapshots have no root FileId. Resolve their exact URIs
        // without consulting a filesystem that may have changed since this generation.
        if self.project.documents.external_uris.contains_key(uri)
            || presentation::virtual_owner(uri).is_some()
        {
            return None;
        }
        self.project
            .documents
            .paths
            .get(&uri_to_path(uri)?)
            .copied()
    }

    fn at(&self, params: &Value) -> Option<(FileId, usize)> {
        let file = self.file(params["textDocument"]["uri"].as_str()?)?;
        let byte = self
            .project
            .view
            .positions(file)?
            .offset(parse_position(&params["position"])?, self.encoding)?;
        Some((file, byte))
    }

    fn source_location(&self, span: SourceSpan) -> Option<Value> {
        let uri = if let Some(module) = self.project.view.analysis().reed_module(span.file) {
            if !self.virtual_documents {
                return None;
            }
            std::borrow::Cow::Owned(presentation::module_uri(&self.project_id, module.name))
        } else {
            let path = self.project.documents.files.get(&span.file)?;
            self.opened.uri(path)?
        };
        let range = self
            .project
            .view
            .positions(span.file)?
            .range(span.range, self.encoding)?;
        Some(json!({"uri":uri,"range":range_json(range)}))
    }

    fn locations(&self, spans: &[SourceSpan]) -> Vec<Value> {
        spans
            .iter()
            .filter_map(|span| self.source_location(*span))
            .collect()
    }

    fn document_source(&self, uri: &str) -> Option<ExternalDocument> {
        if let Some((owner, language)) = presentation::virtual_owner(uri) {
            return match language {
                folio_hir::SourceLanguage::Reed => None,
                folio_hir::SourceLanguage::Papyrus(_) => self.generated_source(&owner),
            };
        }
        let documents = &self.project.documents;
        let owner = if let Some(path) = self.opened.path(uri) {
            documents.external_paths.get(path)?
        } else {
            documents
                .external_uris
                .get(uri)
                .or_else(|| documents.external_paths.get(&uri_to_path(uri)?))?
        };
        Some(self.psc_source(owner)?.1)
    }

    fn psc_source(&self, owner: &str) -> Option<(PathBuf, ExternalDocument)> {
        let (path, text) = self.project.declaration_source(owner)?;
        Some((
            path,
            ExternalDocument {
                body: self.project.view.psc_document(
                    owner,
                    text,
                    self.project.resolved.context().dialect(),
                ),
                header: String::new(),
            },
        ))
    }

    fn occurrence(&self, params: &Value) -> Option<(Symbol, Option<SourceSpan>)> {
        if let Some((file, byte)) = self.at(params) {
            let occurrence = folio_ide::symbol_at(&self.project.view, file, byte)?;
            return Some((occurrence.symbol, occurrence.definition));
        }
        let (source, byte) = self.external_at(params)?;
        let symbol = source.body.symbol_at(byte)?;
        Some((symbol, None))
    }

    fn external_at(&self, params: &Value) -> Option<(ExternalDocument, usize)> {
        let uri = params["textDocument"]["uri"].as_str()?;
        let source = self.document_source(uri)?;
        let byte = source.offset(parse_position(&params["position"])?, self.encoding)?;
        Some((source, byte))
    }
}

/// Unsupported documents and an unavailable project still receive valid result shapes.
pub(super) fn empty_answer(method: &str) -> Value {
    match method {
        "textDocument/semanticTokens/full" => json!({"data":[]}),
        "textDocument/documentSymbol"
        | "textDocument/codeAction"
        | "textDocument/codeLens"
        | "textDocument/inlayHint"
        | "textDocument/references"
        | "textDocument/implementation"
        | "textDocument/documentHighlight"
        | "workspace/symbol"
        | "textDocument/completion" => json!([]),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests;
