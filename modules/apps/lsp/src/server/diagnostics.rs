//! Group diagnostics by physical source. The workspace selects a single publisher per URI.
use folio_diagnostics::Severity;

use super::{Arc, BTreeMap, Instant, LspError, Server, Value, json, project::EditorProject, send};
use crate::protocol::range_json;

impl Server {
    pub(super) fn clear_view(&mut self) -> Result<(), LspError> {
        self.updates.routes |= self.project.take().is_some();
        self.project_message = None;
        self.diagnostics.clear();
        self.diagnostics_generation = 0;
        self.refresh_editor(true)?;
        Ok(())
    }

    pub(super) fn publish(
        &mut self,
        project: &EditorProject,
        generation: u64,
        diagnostics: Vec<folio_diagnostics::Diagnostic>,
    ) -> Result<(), LspError> {
        let started = Instant::now();
        let mut project_messages = Vec::new();
        let mut grouped = BTreeMap::new();
        for diagnostic in diagnostics {
            let Some(span) = diagnostic.primary else {
                project_messages.push(format!("{}: {}", diagnostic.code, diagnostic.message));
                continue;
            };
            let Some(path) = project.documents.files.get(&span.file) else {
                continue;
            };
            let Some(range) = project
                .view
                .positions(span.file)
                .and_then(|positions| positions.range(span.range, self.encoding))
            else {
                continue;
            };
            let severity = match diagnostic.severity {
                Severity::Error => 1,
                Severity::Warning => 2,
                Severity::Info => 3,
            };
            let mut item = json!({"range": range_json(range), "severity":severity,
                "code":diagnostic.code,"source":"folio","message":diagnostic.message});
            // A duplicate impl or an override mismatch can point at another
            // physical file in the same project. Use that file's line index.
            if self.client.related_information && !diagnostic.related.is_empty() {
                let related = diagnostic
                    .related
                    .iter()
                    .filter_map(|location| {
                        let at = location.span;
                        let path = project.documents.files.get(&at.file)?;
                        let uri = self.documents.opened.uri(path)?;
                        let range = project
                            .view
                            .positions(at.file)?
                            .range(at.range, self.encoding)?;
                        Some(json!({
                            "location": {"uri": uri, "range": range_json(range)},
                            "message": location.message,
                        }))
                    })
                    .collect::<Vec<_>>();
                if !related.is_empty() {
                    item["relatedInformation"] = Value::Array(related);
                }
            }
            grouped
                .entry(path)
                .or_insert_with(Vec::<Value>::new)
                .push(item);
        }
        self.diagnostics = grouped
            .into_iter()
            .map(|(path, values)| (path.clone(), Arc::from(values)))
            .collect();
        self.diagnostics_generation = generation;
        let project_message = (!project_messages.is_empty()).then(|| project_messages.join("\n"));
        if project_message != self.project_message {
            if let Some(message) = &project_message {
                send(
                    &self.output,
                    &json!({"jsonrpc":"2.0","method":"window/showMessage","params":{"type":1,"message":message}}),
                )?;
            }
            self.project_message = project_message;
        }
        tracing::debug!(
            generation,
            elapsed_us = started.elapsed().as_micros(),
            phase = "publish",
            "LSP project phase complete"
        );
        Ok(())
    }
}
