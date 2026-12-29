//! Rich hover, definition locations, and project-wide navigation.
use folio_hir::{MemberNamespace, SourceLanguage};

use super::{QueryContext, QueryResult, Symbol, Value, json, presentation, range_json, requests};

impl QueryContext {
    pub(super) fn navigation(&self, method: &str, params: &Value) -> QueryResult {
        let view = &self.project.view;
        if method == "folio/declarationContent" {
            let Some(owner) = params["uri"].as_str().and_then(presentation::virtual_owner) else {
                return Err((-32602, "invalid declaration document URI".into()));
            };
            return Ok(self.generated_source(&owner).map_or(
                Value::Null,
                |source| json!({"text":source.text(),"languageId":"papyrus"}),
            ));
        }
        if method == "textDocument/hover" {
            return Ok(self.hover(params).unwrap_or(Value::Null));
        }
        if method == "textDocument/documentHighlight" {
            let Some((file, byte)) = self.at(params) else {
                return Ok(json!([]));
            };
            let positions = view.positions(file).expect("project source");
            return Ok(Value::Array(folio_ide::document_highlights(view, file, byte).iter().filter_map(|span| {
                Some(json!({"range":range_json(positions.range(span.range, self.encoding)?),"kind":1}))
            }).collect()));
        }
        let Some((symbol, definition)) = self.occurrence(params) else {
            return Ok(Value::Null);
        };
        let result = match method {
            "textDocument/definition" | "textDocument/declaration" => definition
                .and_then(|at| self.source_location(at))
                .or_else(|| self.declaration_location(&symbol))
                .unwrap_or(Value::Null),
            "textDocument/references" => {
                let include = params["context"]["includeDeclaration"]
                    .as_bool()
                    .unwrap_or(false);
                let spans = if let Some((file, byte)) = self.at(params) {
                    folio_ide::references(view, file, byte, include)
                } else {
                    folio_ide::references_of(view, &symbol, include)
                };
                Value::Array(self.locations(&spans))
            },
            "textDocument/implementation" => Value::Array(self.implementation_locations(&symbol)),
            _ => Value::Null,
        };
        Ok(result)
    }

    fn declaration_prefix(&self, owner: &str) -> String {
        let origin =
            requests::symbol_origin(self.project.resolved.metadata(), owner).unwrap_or_default();
        format!(
            "; {owner} · {}\n; Read-only API of the selected provider.\n\n",
            origin.replace(['\r', '\n'], " "),
        )
    }

    pub(super) fn generated_source(
        &self,
        owner: &str,
    ) -> Option<folio_ide::ExternalSource<'static>> {
        let document = folio_ide::declaration_document(&self.project.view, owner)?;
        Some(folio_ide::ExternalSource::generated(
            self.declaration_prefix(owner),
            document,
        ))
    }

    pub(super) fn implementation_locations(&self, symbol: &Symbol) -> Vec<Value> {
        folio_ide::implementation_symbols(&self.project.view, symbol)
            .iter()
            .filter_map(|symbol| self.declaration_location(symbol))
            .collect()
    }

    pub(super) fn declaration_location(&self, symbol: &Symbol) -> Option<Value> {
        let view = &self.project.view;
        if let Some(span) = folio_ide::definition_of(view, symbol) {
            return self.source_location(span);
        }
        let owner = folio_ide::symbol_script(symbol)?;
        if let Some((path, text)) = self.project.declaration_source(owner)
            && let Some(range) = view
                .psc_document(owner, text, self.project.resolved.context().dialect)
                .declaration_range(symbol, self.encoding)
        {
            return Some(json!({"uri":self.opened.uri(&path)?,"range":range_json(range)}));
        }
        if !self.virtual_documents {
            return None;
        }
        let document = folio_ide::declaration_document(view, owner)?;
        let mut range = document.declaration_range(symbol, self.encoding)?;
        // The project-specific provenance ends on a line boundary, so it only
        // shifts line numbers in the shared API document.
        let lines = u32::try_from(self.declaration_prefix(owner).lines().count()).ok()?;
        range.start.line = range.start.line.checked_add(lines)?;
        range.end.line = range.end.line.checked_add(lines)?;
        Some(
            json!({"uri":presentation::virtual_uri(&self.project_id,owner),"range":range_json(range)}),
        )
    }

    fn hover(&self, params: &Value) -> Option<Value> {
        let view = &self.project.view;
        let dialect = self.project.resolved.context().dialect;
        let (item, range) = if let Some((file, byte)) = self.at(params) {
            let item = folio_ide::hover(view, file, byte)?;
            let range = view
                .positions(file)?
                .range(item.span?.range, self.encoding)?;
            (item, range)
        } else {
            let (source, byte) = self.external_at(params)?;
            let (item, range) = source.hover(view, byte, dialect)?;
            (item, folio_ide::range(source.text(), range, self.encoding)?)
        };
        let (origin, language) = self.hover_context(&item);
        let links = if self.settings.hover.details {
            item.symbol
                .as_ref()
                .map_or_else(Vec::new, |symbol| self.hover_links(params, symbol))
        } else {
            Vec::new()
        };
        Some(json!({
            "contents":{"kind":if self.markdown { "markdown" } else { "plaintext" },
                "value":presentation::hover_text(&item,origin.as_deref(),&self.settings,self.markdown,&links,language)},
            "range":range_json(range)
        }))
    }

    /// The provider belongs to the main script, but a displayed declaration can
    /// come from another physical impl or from a module with no runtime provider.
    pub(super) fn hover_context(
        &self,
        item: &folio_ide::Hover,
    ) -> (Option<String>, SourceLanguage) {
        let view = &self.project.view;
        let resolved = &self.project.resolved;
        if let Some(at) = item
            .symbol
            .as_ref()
            .and_then(|symbol| folio_ide::definition_of(view, symbol))
            && view.analysis().language(at.file) == Some(SourceLanguage::Folio)
        {
            let origin = self.project.documents.files.get(&at.file).map(|path| {
                let loaded = resolved.loaded();
                let manifest = &loaded.root.manifest;
                let name = std::path::Path::new(&loaded.root_key)
                    .parent()
                    .and_then(|base| path.strip_prefix(base).ok())
                    .unwrap_or(path);
                format!(
                    "{} {} (project) · {}",
                    manifest.name,
                    manifest.version,
                    name.display()
                )
            });
            return (origin, SourceLanguage::Folio);
        }
        let origin = item
            .owner_script
            .as_ref()
            .and_then(|owner| requests::symbol_origin(resolved.metadata(), owner));
        (origin, SourceLanguage::Papyrus(resolved.context().dialect))
    }

    fn hover_links(&self, params: &Value, symbol: &Symbol) -> Vec<String> {
        let mut links = Vec::new();
        if let Some(location) = self.declaration_location(symbol) {
            if self.commands {
                links.push(presentation::command_link(
                    "Go to declaration",
                    "folio.openLocation",
                    &json!([location["uri"], location["range"]]),
                ));
            } else if let (Some(uri), Some(line), Some(character)) = (
                location["uri"].as_str(),
                location["range"]["start"]["line"].as_u64(),
                location["range"]["start"]["character"].as_u64(),
            ) {
                links.push(format!(
                    "[Go to declaration]({uri}#L{},{})",
                    line + 1,
                    character + 1
                ));
            }
        }
        let view = &self.project.view;
        let module = self
            .commands
            .then(|| folio_ide::definition_of(view, symbol))
            .flatten()
            .filter(|at| view.analysis().language(at.file) == Some(SourceLanguage::Folio))
            .and_then(|at| view.analysis().script_at(at.file, at.range.start))
            .and_then(|owner| {
                let name = owner.name.as_ref()?;
                let runtime = view
                    .analysis()
                    .script(&name.text)
                    .is_some_and(|root| std::sync::Arc::ptr_eq(&owner, &root));
                (!runtime).then_some(name.span)
            });
        if self.commands
            && !matches!(symbol, Symbol::Script(_) | Symbol::SelfReceiver { .. })
            && let Some(location) = module.and_then(|at| self.source_location(at)).or_else(|| {
                let owner = folio_ide::symbol_script(symbol)?;
                self.declaration_location(&Symbol::Script(owner.into()))
            })
        {
            links.push(presentation::command_link(
                if module.is_some() {
                    "Owning module"
                } else {
                    "Owning script"
                },
                "folio.openLocation",
                &json!([location["uri"], location["range"]]),
            ));
        }
        if self.commands {
            // The command resolves the locations only after a click, against the
            // project and generation that produced this hover.
            let args = json!([
                params["textDocument"]["uri"],
                params["position"],
                self.project_id,
                self.generation
            ]);
            links.push(presentation::command_link(
                "Find project references",
                "folio.showReferences",
                &args,
            ));
            if module.is_none()
                && matches!(
                    symbol,
                    Symbol::Script(_)
                        | Symbol::SelfReceiver { .. }
                        | Symbol::Member {
                            namespace: MemberNamespace::Callable,
                            ..
                        }
                        | Symbol::StateMember { .. }
                )
            {
                links.push(presentation::command_link(
                    "Find implementations",
                    "folio.showImplementations",
                    &args,
                ));
            }
        }
        links
    }
}
