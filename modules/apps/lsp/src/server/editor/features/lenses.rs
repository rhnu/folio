//! Only advertise actionable counts. The navigation command still resolves the
//! locations against the project generation that produced the lens.
use folio_hir::Symbol;
use folio_source::SourceSpan;

use super::{FileId, PositionIndex, QueryContext, QueryResult, Value, json, range_json, requests};

impl QueryContext {
    fn implementation_count(&self, symbol: &Symbol) -> usize {
        let view = &self.project.view;
        if !view.can_have_implementations(symbol) {
            return 0;
        }
        let implementations = folio_ide::implementation_symbols(view, symbol);
        if self.virtual_documents {
            return implementations.len();
        }
        implementations
            .iter()
            .filter(|item| self.declaration_location(item).is_some())
            .count()
    }

    pub(super) fn lenses(&self, file: FileId, uri: &str, positions: &PositionIndex<'_>) -> Value {
        if !self.settings.lenses.enabled || !self.commands {
            return json!([]);
        }
        let view = &self.project.view;
        let kinds = &self.settings.lenses.kinds;
        let mut lenses = Vec::new();
        let mut add = |span: SourceSpan, symbol: &Symbol, implementation_header: bool| {
            let Some(range) = positions.range(span.range, self.encoding) else {
                return;
            };
            let mut push = |kind: &str| {
                lenses.push(json!({"range":range_json(range),"data":{"uri":uri,
                    "position":{"line":range.start.line,"character":range.start.character},
                    "project":self.project_id,"generation":self.generation,"kind":kind}}));
            };
            if implementation_header {
                push("source");
                return;
            }
            if kinds.references && view.reference_count(symbol) != 0 {
                push("references");
            }
            if kinds.implementations && self.implementation_count(symbol) != 0 {
                push("implementations");
            }
            if let Symbol::Script(owner) = symbol
                && let Some(script) = view.analysis().script(owner)
            {
                if kinds.source {
                    push("source");
                }
                if kinds.implementations
                    && let Some(parent) = &script.parent
                    && self
                        .declaration_location(&Symbol::Script(parent.text.clone()))
                        .is_some()
                {
                    push("parent");
                }
            }
        };

        // Reed records physical declarations, including names erased before
        // lowering. The same owner can have several impl headers in one file.
        if let Some(parse) = view.analysis().reed_parse(file) {
            let occurrences = view.analysis().reed_occurrences(file);
            for item in occurrences {
                if view.is_cancelled() {
                    return json!([]);
                }
                if item.declaration
                    && matches!(
                        item.symbol,
                        Symbol::Script(_)
                            | Symbol::Member { .. }
                            | Symbol::StateMember { .. }
                            | Symbol::State { .. }
                            | Symbol::Enum { .. }
                            | Symbol::Variant { .. }
                            | Symbol::Form { .. }
                    )
                {
                    add(item.span, &item.symbol, false);
                }
            }
            if kinds.source {
                for fragment in &parse.fragments {
                    let start = fragment.name.range.start;
                    let i = occurrences.partition_point(|item| item.span.range.start < start);
                    if let Some(item) = occurrences.get(i)
                        && item.span.range == fragment.name.range
                        && !item.declaration
                        && item.definition.is_some()
                        && matches!(item.symbol, Symbol::Script(_))
                    {
                        add(item.span, &item.symbol, true);
                    }
                }
            }
        } else if let Some(script) = view.analysis().hir(file) {
            if let Some(name) = &script.name {
                add(name.span, &Symbol::Script(name.text.clone()), false);
            }
            for member in script.members.iter() {
                if view.is_cancelled() {
                    return json!([]);
                }
                if matches!(
                    member.symbol,
                    Symbol::Member { .. } | Symbol::StateMember { .. }
                ) {
                    add(member.span, &member.symbol, false);
                }
            }
        }
        Value::Array(lenses)
    }

    pub(super) fn resolve_lens(&self, params: &Value) -> QueryResult {
        let data = &params["data"];
        if data["project"].as_str() != Some(&self.project_id)
            || data["generation"].as_u64() != Some(self.generation)
        {
            return Err((-32801, "CodeLens snapshot changed".into()));
        }
        let query = json!({"textDocument":{"uri":data["uri"]},"position":data["position"]});
        let (symbol, definition) = self
            .occurrence(&query)
            .ok_or((-32801, "CodeLens symbol changed".into()))?;
        let view = &self.project.view;
        let mut lens = params.clone();
        lens["command"] = match data["kind"].as_str() {
            Some("parent") => {
                let (file, byte) = self
                    .at(&query)
                    .ok_or((-32602, "invalid parent lens".into()))?;
                let parent = view
                    .analysis()
                    .script_at(file, byte)
                    .and_then(|script| script.parent.clone())
                    .ok_or((-32801, "parent declaration changed".into()))?;
                let location = self
                    .declaration_location(&Symbol::Script(parent.text.clone()))
                    .ok_or((-32602, "parent declaration unavailable".into()))?;
                json!({"title":format!("extends {}",parent.text),"command":"folio.openLocation","arguments":[location["uri"],location["range"]]})
            },
            Some("source") => {
                let owner = folio_ide::symbol_script(&symbol)
                    .ok_or((-32602, "invalid source lens".into()))?;
                let title = requests::symbol_origin(self.project.resolved.metadata(), owner)
                    .unwrap_or_else(|| owner.to_owned());
                let location = definition
                    .and_then(|at| self.source_location(at))
                    .ok_or((-32602, "source unavailable".into()))?;
                if location["uri"] == data["uri"] && location["range"]["start"] == data["position"]
                {
                    // VS Code renders a command with an empty identifier as a label.
                    json!({"title":title,"command":""})
                } else {
                    json!({"title":title,"command":"folio.openLocation","arguments":[location["uri"],location["range"]]})
                }
            },
            Some(kind @ ("references" | "implementations")) => {
                let (count, noun, command) = if kind == "references" {
                    (
                        view.reference_count(&symbol),
                        "project reference",
                        "folio.showReferences",
                    )
                } else {
                    let noun = if matches!(symbol, Symbol::Script(_)) {
                        "derived script"
                    } else {
                        "override"
                    };
                    (
                        self.implementation_count(&symbol),
                        noun,
                        "folio.showImplementations",
                    )
                };
                if count == 0 {
                    return Err((-32801, "CodeLens target unavailable".into()));
                }
                let title = format!("{count} {noun}{}", if count == 1 { "" } else { "s" });
                json!({"title":title,"command":command,
                    "arguments":[data["uri"],data["position"],self.project_id,self.generation]})
            },
            _ => return Err((-32602, "invalid CodeLens kind".into())),
        };
        Ok(lens)
    }
}
