//! Rich hover, definition locations, and project-wide navigation.
use folio_hir::SourceLanguage;

use super::{
    ExternalDocument, QueryContext, QueryResult, Symbol, Value, json, presentation, range_json,
    requests,
};

impl QueryContext {
    pub(super) fn navigation(&self, method: &str, params: &Value) -> QueryResult {
        let view = &self.project.view;
        if method == "folio/declarationContent" {
            let uri = params["uri"].as_str().unwrap_or("");
            let Some((owner, language)) = presentation::virtual_owner(uri) else {
                return Err((-32602, "invalid declaration document URI".into()));
            };
            if language == SourceLanguage::Reed {
                return Ok(self
                    .file(uri)
                    .and_then(|file| view.analysis().text(file))
                    .map_or(Value::Null, |text| json!({"text":text,"languageId":"reed"})));
            }
            return Ok(self.generated_source(&owner).map_or(
                Value::Null,
                |source| json!({"text":source.into_text(),"languageId":"papyrus"}),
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
            "; {owner}  /  {}\n; Read-only API of the selected provider.\n\n",
            origin.replace(['\r', '\n'], " "),
        )
    }

    pub(super) fn generated_source(&self, owner: &str) -> Option<ExternalDocument> {
        Some(ExternalDocument {
            body: self
                .project
                .view
                .declaration_document(owner, self.project.resolved.context().dialect())?,
            header: self.declaration_prefix(owner),
        })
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
        if let Some((path, document)) = self.psc_source(owner)
            && let Some(range) = document.declaration_range(symbol, self.encoding)
        {
            return Some(json!({"uri":self.opened.uri(&path)?,"range":range_json(range)}));
        }
        if !self.virtual_documents {
            return None;
        }
        let document = self.generated_source(owner)?;
        let range = document.declaration_range(symbol, self.encoding)?;
        Some(
            json!({"uri":presentation::virtual_uri(&self.project_id,owner),"range":range_json(range)}),
        )
    }

    fn hover(&self, params: &Value) -> Option<Value> {
        let view = &self.project.view;
        let (item, range) = if let Some((file, byte)) = self.at(params) {
            let item = folio_ide::hover(view, file, byte)?;
            let range = view
                .positions(file)?
                .range(item.span?.range, self.encoding)?;
            (item, range)
        } else {
            let (source, byte) = self.external_at(params)?;
            let (item, range) = source.body.hover(view, byte)?;
            (item, source.range(range, self.encoding)?)
        };
        let origin = if self.settings.hover.details {
            self.hover_origin(&item)
        } else {
            None
        };
        let links = if self.settings.hover.details {
            item.symbol
                .as_ref()
                .map_or_else(Vec::new, |symbol| self.hover_links(params, symbol))
        } else {
            Vec::new()
        };
        Some(json!({
            "contents":{"kind":if self.markdown { "markdown" } else { "plaintext" },
                "value":presentation::hover_text(&item,origin.as_deref(),&self.settings,self.markdown,&links)},
            "range":range_json(range)
        }))
    }

    /// The provider belongs to the main script, but a displayed declaration can
    /// come from another physical impl or from a module with no runtime provider.
    fn hover_origin(&self, item: &folio_ide::Hover) -> Option<String> {
        let view = &self.project.view;
        let resolved = &self.project.resolved;
        if let Some(at) = item
            .symbol
            .as_ref()
            .and_then(|symbol| folio_ide::definition_of(view, symbol))
            && view.analysis().language(at.file) == Some(SourceLanguage::Reed)
        {
            if let Some(module) = view.analysis().reed_module(at.file) {
                return Some(format!("Folio Reed library  /  {}.reed", module.name));
            }
            let origin = self.project.documents.files.get(&at.file).map(|path| {
                let loaded = resolved.loaded();
                if let Some(source) = resolved.disk_source(path)
                    && let Some(dependency) = loaded
                        .dependencies
                        .iter()
                        .find(|dep| dep.source_key == source.package_key)
                {
                    return format!(
                        "{} (Reed module)  /  {}",
                        dependency.name, source.display_path
                    );
                }
                let manifest = &loaded.root.manifest;
                let name = std::path::Path::new(&loaded.root_key)
                    .parent()
                    .and_then(|base| path.strip_prefix(base).ok())
                    .unwrap_or(path);
                format!(
                    "{} {} (project)  /  {}",
                    manifest.name,
                    manifest.version,
                    name.display()
                )
            });
            return origin;
        }
        item.owner_script
            .as_ref()
            .and_then(|owner| requests::symbol_origin(resolved.metadata(), owner))
    }

    fn owner_location(&self, symbol: &Symbol) -> Option<(&'static str, Value)> {
        if !matches!(
            symbol,
            Symbol::Member { .. }
                | Symbol::StateMember { .. }
                | Symbol::State { .. }
                | Symbol::PropertyAccessor { .. }
                | Symbol::Enum { .. }
                | Symbol::Variant { .. }
                | Symbol::Form { .. }
                | Symbol::ModEvent { .. }
        ) {
            return None;
        }
        let view = &self.project.view;
        if let Some(at) = folio_ide::definition_of(view, symbol) {
            let owner = view.analysis().script_at(at.file, at.range.start)?;
            let name = owner.name.as_ref()?;
            let runtime = view
                .analysis()
                .script(&name.text)
                .is_some_and(|root| std::sync::Arc::ptr_eq(&owner, &root));
            let title = if runtime {
                "Owning script"
            } else {
                "Owning module"
            };
            return Some((title, self.source_location(name.span)?));
        }
        let owner = folio_ide::symbol_script(symbol)?;
        Some((
            "Owning script",
            self.declaration_location(&Symbol::Script(owner.into()))?,
        ))
    }

    fn hover_links(&self, params: &Value, symbol: &Symbol) -> Vec<String> {
        let mut links = Vec::new();
        if let Some(location) = self.declaration_location(symbol)
            && !at_location(params, &location)
        {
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
        if self.commands
            && let Some((title, location)) = self.owner_location(symbol)
            && !at_location(params, &location)
        {
            links.push(presentation::command_link(
                title,
                "folio.openLocation",
                &json!([location["uri"], location["range"]]),
            ));
        }
        if self.commands && !matches!(symbol, Symbol::Intrinsic { .. }) {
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
            if self.project.view.can_have_implementations(symbol) {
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

/// A declaration hover anywhere inside its name must not link back to itself.
fn at_location(params: &Value, location: &Value) -> bool {
    let Some(position) = crate::protocol::parse_position(&params["position"]) else {
        return false;
    };
    let Some(range) = crate::protocol::parse_range(&location["range"]) else {
        return false;
    };
    let key = |pos: folio_ide::Position| (pos.line, pos.character);
    location["uri"] == params["textDocument"]["uri"]
        && (key(range.start)..key(range.end)).contains(&key(position))
}
