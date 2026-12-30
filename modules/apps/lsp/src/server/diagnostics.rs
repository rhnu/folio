//! Group diagnostics by physical source. The workspace selects a single publisher per URI.
use folio_diagnostics::{Diagnostic, Severity};
use folio_ide::{Position, Range};

use super::{
    Arc, BTreeMap, Instant, LspError, Server, Value, json, loading, project::EditorProject,
};
use crate::protocol::range_json;

impl Server {
    pub(super) fn clear_view(&mut self) -> Result<(), LspError> {
        self.updates.routes |= self.project.take().is_some();
        self.diagnostics.clear();
        self.diagnostics_generation = 0;
        self.refresh_editor(true)?;
        Ok(())
    }

    pub(super) fn publish_failure(&mut self, generation: u64, issue: &loading::ManifestIssue) {
        let manifest = self
            .manifest_path
            .as_ref()
            .expect("active project manifest");
        let diagnostic = Diagnostic::new("project.load", Severity::Error, &issue.message);
        self.diagnostics.insert(
            manifest.clone(),
            Arc::from([item(&diagnostic, issue.range)]),
        );
        self.diagnostics_generation = generation;
    }

    pub(super) fn publish(
        &mut self,
        project: &EditorProject,
        generation: u64,
        report: loading::Report,
    ) -> (usize, usize) {
        let started = Instant::now();
        let manifest = self
            .manifest_path
            .as_ref()
            .expect("active project manifest");
        let mut grouped = BTreeMap::new();
        let (mut errors, mut warnings) = (0, 0);
        if let Some(issue) = report.configuration {
            let diagnostic = Diagnostic::new("lint.configuration", Severity::Error, issue.message);
            grouped.insert(manifest, vec![item(&diagnostic, issue.range)]);
            errors += 1;
        }
        for diagnostic in report.diagnostics {
            let (path, range) = if let Some(span) = diagnostic.primary {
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
                (path, Some(range))
            } else {
                // Target planning and other project errors may have no physical source.
                (manifest, None)
            };
            match diagnostic.severity {
                Severity::Error => errors += 1,
                Severity::Warning => warnings += 1,
                Severity::Info => {},
            }
            let mut item = item(&diagnostic, range);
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
        tracing::debug!(
            generation,
            elapsed_us = started.elapsed().as_micros(),
            phase = "publish",
            "LSP project phase complete"
        );
        (errors, warnings)
    }
}

fn item(diagnostic: &Diagnostic, range: Option<Range>) -> Value {
    let start = Position {
        line: 0,
        character: 0,
    };
    let range = range.unwrap_or(Range { start, end: start });
    let severity = match diagnostic.severity {
        Severity::Error => 1,
        Severity::Warning => 2,
        Severity::Info => 3,
    };
    json!({"range": range_json(range), "severity":severity,
        "code":diagnostic.code,"source":"folio","message":diagnostic.message})
}

#[cfg(test)]
mod tests;
