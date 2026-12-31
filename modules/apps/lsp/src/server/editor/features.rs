//! Completion, signatures, lenses, hints, and verified workspace edits.
use folio_ide::PositionIndex;

use super::{
    Arc, BTreeMap, FileId, Instant, QueryContext, QueryResult, TextRange, Value, empty_answer,
    json, presentation, range_json, requests,
};

mod lenses;

impl QueryContext {
    pub(super) fn features(&self, method: &str, params: &Value) -> QueryResult {
        let view = &self.project.view;
        if method == "codeLens/resolve" {
            return self.resolve_lens(params);
        }
        if method == "completionItem/resolve" {
            return self.resolve_completion(params);
        }
        let uri = params["textDocument"]["uri"].as_str().unwrap_or("");
        let Some(file) = self.file(uri) else {
            if matches!(method, "textDocument/prepareRename" | "textDocument/rename") {
                return Err((
                    -32602,
                    "only verified project sources can be renamed".into(),
                ));
            }
            return Ok(empty_answer(method));
        };
        let positions = view.positions(file).expect("project source");
        if view.analysis().reed_module(file).is_some()
            && matches!(method, "textDocument/completion" | "textDocument/codeLens")
        {
            return Ok(empty_answer(method));
        }
        let result = match method {
            "textDocument/codeAction" => return self.callback_actions(params, file, &positions),
            "textDocument/completion" => return self.completion(params, file, &positions),
            "textDocument/signatureHelp" => {
                let Some((_, byte)) = self.at(params) else {
                    return Ok(Value::Null);
                };
                let Some(info) = folio_ide::signature_help(view, file, byte) else {
                    return Ok(Value::Null);
                };
                let parameters = info
                    .parameters
                    .iter()
                    .map(|label| json!({"label":label}))
                    .collect::<Vec<_>>();
                let mut signature = json!({"label":info.label,"parameters":parameters});
                let mut notes = Vec::new();
                if let Some(ty) = info.type_info {
                    notes.push(format!("{}  {}", ty.label(), ty.value()));
                }
                if self.settings.hover.documentation {
                    notes.extend(info.documentation);
                }
                if !notes.is_empty() {
                    signature["documentation"] =
                        json!({"kind":"plaintext","value":notes.join("\n\n")});
                }
                json!({"signatures":[signature],"activeSignature":0,"activeParameter":info.active_parameter})
            },
            "textDocument/documentSymbol" => {
                json!(
                    folio_ide::document_symbols(view, file)
                        .iter()
                        .filter_map(|item| requests::document_symbol_json(
                            &positions,
                            item,
                            self.encoding
                        ))
                        .collect::<Vec<_>>()
                )
            },
            "textDocument/semanticTokens/full" => {
                json!({"data":requests::encode_semantic_tokens(&positions,&folio_ide::semantic_tokens(view,file),self.encoding)})
            },
            "textDocument/codeLens" => self.lenses(file, uri, &positions),
            "textDocument/inlayHint" => return self.inlay_hints(params, file, &positions),
            "textDocument/prepareRename" => {
                let Some((_, byte)) = self.at(params) else {
                    return Err((-32602, "no editable symbol at position".into()));
                };
                let target = folio_ide::prepare_rename(view, file, byte)
                    .map_err(|error| (-32602, error.to_string()))?;
                self.check_rename_owner(target.definition.file)?;
                json!({"range":range_json(positions.range(target.span.range,self.encoding).ok_or((-32602,"invalid rename range".into()))?),
                    "placeholder":target.placeholder})
            },
            "textDocument/rename" => return self.rename(params, file),
            _ => Value::Null,
        };
        Ok(result)
    }

    fn callback_actions(
        &self,
        params: &Value,
        file: FileId,
        positions: &PositionIndex<'_>,
    ) -> QueryResult {
        if let Some(kinds) = params["context"]["only"].as_array()
            && !kinds.iter().any(|kind| kind == "quickfix")
        {
            return Ok(json!([]));
        }
        let range = crate::protocol::parse_range(&params["range"])
            .ok_or((-32602, "invalid code action range".into()))?;
        let (Some(start), Some(end)) = (
            positions.offset(range.start, self.encoding),
            positions.offset(range.end, self.encoding),
        ) else {
            return Err((-32602, "invalid code action position".into()));
        };
        if start > end {
            return Err((-32602, "reversed code action range".into()));
        }
        let Some(path) = self.project.documents.files.get(&file) else {
            return Ok(json!([]));
        };
        let Some(uri) = self.opened.uri(path) else {
            return Ok(json!([]));
        };
        let mut actions = Vec::new();
        for action in
            folio_ide::reed_callback_actions(&self.project.view, file, TextRange { start, end })
        {
            let offset = action.offset;
            let Some(range) = positions.range(
                TextRange {
                    start: offset,
                    end: offset,
                },
                self.encoding,
            ) else {
                continue;
            };
            actions.push(json!({
                "title":action.title, "kind":"quickfix",
                "edit":{"documentChanges":[{
                    "textDocument":{"uri":uri,"version":self.versions.get(path)},
                    "edits":[{"range":range_json(range),"newText":action.text}]
                }]}
            }));
        }
        Ok(Value::Array(actions))
    }

    /// Translate the completion query using the captured project view.
    fn completion(
        &self,
        params: &Value,
        file: FileId,
        positions: &PositionIndex<'_>,
    ) -> QueryResult {
        let view = &self.project.view;
        let Some((_, byte)) = self.at(params) else {
            return Ok(json!([]));
        };
        let started = Instant::now();
        let candidates = Arc::new(
            folio_ide::completion(view.analysis(), file, byte, &|| view.is_cancelled()).map_err(
                |cancelled| {
                    tracing::debug!(?cancelled, "completion query cancelled");
                    (-32800, "completion cancelled".into())
                },
            )?,
        );
        let candidates_us = started.elapsed().as_micros();
        let response_started = Instant::now();
        let completion_id = self
            .completions
            .insert(self.generation, file, Arc::clone(&candidates));
        let mut items = Vec::with_capacity(candidates.len());
        let mut cached_range: Option<(TextRange, Option<folio_ide::Range>)> = None;
        for (index, item) in candidates.iter().enumerate() {
            if index % 128 == 0 && view.is_cancelled() {
                return Err((-32800, "completion cancelled".into()));
            }
            // Most candidates share one edit range; avoid rescanning its UTF-16 line.
            if cached_range
                .as_ref()
                .is_none_or(|(range, _)| *range != item.replacement)
            {
                cached_range = Some((
                    item.replacement,
                    positions.range(item.replacement, self.encoding),
                ));
            }
            let Some(range) = cached_range.as_ref().and_then(|(_, range)| *range) else {
                continue;
            };
            items.push(json!({"label":item.label,"detail":item.detail,"kind":item.kind,
                        "textEdit":{"range":range_json(range),"newText":item.insert_text},
                        "data":{"project":self.project_id,"generation":self.generation,"completion":completion_id,"index":index}}));
        }
        tracing::debug!(
            ?file,
            count = items.len(),
            candidates_us,
            response_us = response_started.elapsed().as_micros(),
            "collected completion candidates"
        );
        let mut result = json!({"isIncomplete":false});
        result["items"] = Value::Array(items);
        Ok(result)
    }

    /// Translate the inlay hints query using the captured project view.
    fn inlay_hints(
        &self,
        params: &Value,
        file: FileId,
        positions: &PositionIndex<'_>,
    ) -> QueryResult {
        let view = &self.project.view;
        if !self.settings.parameter_names && !self.settings.inferred_types {
            return Ok(json!([]));
        }
        let Some(range) = crate::protocol::parse_range(&params["range"]) else {
            return Err((-32602, "invalid inlay hint range".into()));
        };
        let Some(start) = positions.offset(range.start, self.encoding) else {
            return Err((-32602, "invalid range start".into()));
        };
        let Some(end) = positions.offset(range.end, self.encoding) else {
            return Err((-32602, "invalid range end".into()));
        };
        if start > end {
            return Err((-32602, "reversed inlay hint range".into()));
        }
        let range = TextRange { start, end };
        let mut hints = Vec::new();
        if self.settings.parameter_names {
            hints = folio_ide::parameter_hints(view.analysis(), file, range);
        }
        if self.settings.inferred_types {
            hints.extend(folio_ide::inferred_type_hints(view.analysis(), file, range));
            hints.sort_by_key(|hint| hint.byte);
        }
        Ok(Value::Array(
            hints
                .into_iter()
                .filter_map(|hint| {
                    let position = positions.position(hint.byte, self.encoding)?;
                    let mut label = json!({"value":hint.label});
                    let kind = match hint.kind {
                        folio_ide::InlayKind::Type => 1,
                        folio_ide::InlayKind::Parameter(symbol) => {
                            if let Some(location) = self.declaration_location(&symbol) {
                                label["location"] = location;
                            }
                            2
                        },
                    };
                    Some(
                        json!({"position":{"line":position.line,"character":position.character},
                "label":[label],"kind":kind,"paddingRight":kind==2}),
                    )
                })
                .collect(),
        ))
    }

    fn check_rename_owner(&self, file: FileId) -> Result<(), (i32, String)> {
        if self.project.documents.shared_modules.contains(&file) {
            return Err((
                -32602,
                "This project cannot verify a rename across all consumers of a shared Reed module"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Translate the rename query using the captured project view.
    fn rename(&self, params: &Value, file: FileId) -> QueryResult {
        let view = &self.project.view;
        let Some((_, byte)) = self.at(params) else {
            return Err((-32602, "no editable symbol at position".into()));
        };
        let name = params["newName"]
            .as_str()
            .ok_or((-32602, "missing new name".into()))?;
        let edits = folio_ide::rename(view, file, byte, name)
            .map_err(|error| (-32602, error.to_string()))?;
        let mut grouped = BTreeMap::<FileId, Vec<Value>>::new();
        for edit in edits {
            let range = view
                .positions(edit.span.file)
                .and_then(|positions| positions.range(edit.span.range, self.encoding))
                .ok_or_else(|| (-32602, String::from("invalid rename range")))?;
            grouped
                .entry(edit.span.file)
                .or_default()
                .push(json!({"range":range_json(range),"newText":edit.replacement}));
        }
        let mut documents = Vec::with_capacity(grouped.len());
        for (file, edits) in grouped {
            self.check_rename_owner(file)?;
            let path = &self.project.documents.files[&file];
            let uri = self.opened.uri(path).ok_or_else(|| {
                (
                    -32801,
                    String::from("rename target URI belongs to another open document"),
                )
            })?;
            documents.push(json!({
                "textDocument":{"uri":uri,"version":self.versions.get(path)},
                "edits":edits
            }));
        }
        Ok(json!({"documentChanges":documents}))
    }

    fn resolve_completion(&self, params: &Value) -> QueryResult {
        let data = &params["data"];
        if data["project"].as_str() != Some(&self.project_id)
            || data["generation"].as_u64() != Some(self.generation)
        {
            return Err((-32801, "completion snapshot changed".into()));
        }
        let item = data["completion"]
            .as_u64()
            .zip(data["index"].as_u64())
            .and_then(|(id, index)| {
                self.completions
                    .get(id, self.generation, usize::try_from(index).ok()?)
            })
            .filter(|item| params["label"].as_str() == Some(item.label.as_str()))
            .ok_or((-32801, "completion candidate expired".into()))?;
        let mut result = params.clone();
        if let Some(hover) = folio_ide::completion_hover(&self.project.view, &item) {
            result["detail"] = json!(hover.declaration);
            if let Some(text) = presentation::completion_documentation(&hover, &self.settings.hover)
            {
                result["documentation"] = json!({"kind":"plaintext","value":text});
            }
        } else if self.settings.hover.documentation
            && let Some(documentation) = &item.documentation
        {
            result["documentation"] = json!({"kind":"plaintext","value":documentation});
        }
        Ok(result)
    }
}
