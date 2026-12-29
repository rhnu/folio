//! Stream a single versioned JSON document or a readable record per artifact.
use std::{io::Write, path::PathBuf, process::ExitCode};

use folio_format_pex::{PexDebugIssue, PexInspection};
use folio_pex_tools::input::{Input, InputIssue, Inventory};
use serde::Serialize;
use serde_json::{Value, json};

use super::{CliError, OutputFormat};

#[derive(Debug)]
pub(super) struct Failure {
    message: String,
    io: bool,
}

impl Failure {
    pub(super) fn at(mut self, location: &str) -> Self {
        self.message = format!("{location}: {}", self.message);
        self
    }

    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            io: false,
        }
    }

    pub(super) fn io(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            io: true,
        }
    }
}

impl From<InputIssue> for Failure {
    fn from(value: InputIssue) -> Self {
        Self {
            message: value.message,
            io: value.io,
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Record {
    pub(super) source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) entry_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) output: Option<PathBuf>,
    pub(super) warnings: Vec<Value>,
    pub(super) errors: Vec<String>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub(super) result: Value,
    #[serde(skip)]
    pub(super) text: String,
    #[serde(skip)]
    pub(super) io: bool,
    #[serde(skip)]
    pub(super) matches: Option<usize>,
}

impl Record {
    pub(super) fn from_input(input: &Input) -> Self {
        Self {
            source: input.label(),
            source_index: Some(input.source_index),
            path: Some(input.path.clone()),
            entry: input.entry.clone(),
            entry_index: input.entry_index,
            ..Self::default()
        }
    }

    pub(super) fn warn(&mut self, code: &str, message: impl Into<String>) {
        self.warnings
            .push(json!({"code":code,"message":message.into()}));
    }

    pub(super) fn failed(&mut self, err: Failure) {
        self.io |= err.io;
        self.errors.push(err.message);
    }

    pub(super) fn note_input(&mut self, inspection: &PexInspection) {
        let file = &inspection.file;
        self.warnings
            .extend(inspection.warnings.iter().map(|warning| json!(warning)));
        self.errors
            .extend(inspection.errors.iter().map(ToString::to_string));
        for (debug, issue) in file.debug_warnings() {
            let (code, count) = match issue {
                PexDebugIssue::UnresolvedFunction => ("unresolved_debug_function", None),
                PexDebugIssue::LineMapLengthMismatch { instruction_count } => {
                    ("debug_line_count_mismatch", Some(instruction_count))
                },
            };
            let object = file.resolve_string(debug.object_name);
            let state = file.resolve_string(debug.state_name);
            let function = file.resolve_string(debug.function_name);
            let state_label = match state {
                Some("") => "<default>",
                Some(name) => name,
                None => "?",
            };
            let lines = debug.instruction_line_map.len();
            let reason = count.map_or_else(
                || "no unique matching body".to_owned(),
                |instructions| format!("{lines} line entries for {instructions} instructions"),
            );
            let message = format!(
                "{}.{}.{} ({:?}): {reason}",
                object.unwrap_or("?"),
                state_label,
                function.unwrap_or("?"),
                debug.function_type
            );
            self.warnings.push(json!({"code":code, "message":message, "object":object,"state":state,"function":function,
                "kind":format!("{:?}",debug.function_type),"line_count":debug.instruction_line_map.len(),"instruction_count":count}));
        }
    }
}

pub(super) struct Reports<'a, W> {
    out: &'a mut W,
    format: OutputFormat,
    total: usize,
    failed: usize,
    warned: usize,
    io: bool,
    listing: bool,
    matches: Option<usize>,
    matched_items: usize,
}

impl<'a, W: Write> Reports<'a, W> {
    pub(super) fn json(&self) -> bool { matches!(self.format, OutputFormat::Json) }

    pub(super) fn failures(&self) -> usize { self.failed }

    /// Keep redirects of a single listing usable even if discovery or
    /// declaration loading emits a separate diagnostic before the listing.
    pub(super) fn listing(&mut self, inventory: &Inventory, target: Option<&std::path::Path>) {
        self.listing = target.is_none() && inventory.inputs.len() <= 1;
    }

    pub(super) fn new(out: &'a mut W, format: OutputFormat) -> Self {
        Self {
            out,
            format,
            total: 0,
            failed: 0,
            warned: 0,
            io: false,
            listing: false,
            matches: None,
            matched_items: 0,
        }
    }

    pub(super) fn issue(&mut self, path: &std::path::Path, err: Failure) -> Result<(), CliError> {
        let mut row = Record {
            source: path.display().to_string(),
            ..Record::default()
        };
        row.failed(err);
        self.push(&row)
    }

    pub(super) fn discover(&mut self, inventory: &Inventory) -> Result<(), CliError> {
        for issue in &inventory.issues {
            let mut row = Record {
                source: issue.path.display().to_string(),
                ..Record::default()
            };
            if issue.warning {
                row.warn("input", issue.message.clone());
            } else {
                row.errors.push(issue.message.clone());
                row.io = issue.io;
            }
            self.push(&row)?;
        }
        if inventory.inputs.is_empty() && !inventory.issues.iter().any(|issue| !issue.warning) {
            self.push(&Record {
                source: "input".to_owned(),
                errors: vec!["no matching input files".to_owned()],
                ..Record::default()
            })?;
        }
        Ok(())
    }

    pub(super) fn push(&mut self, row: &Record) -> Result<(), CliError> {
        match self.format {
            OutputFormat::Json => {
                let prefix = if self.total == 0 {
                    b"{\"schema\":1,\"items\":[".as_slice()
                } else {
                    b","
                };
                self.out.write_all(prefix).map_err(CliError::Output)?;
                serde_json::to_writer(&mut *self.out, row).map_err(CliError::Json)?;
            },
            OutputFormat::Text => self.print(row).map_err(CliError::Output)?,
        }
        self.total += 1;
        self.io |= row.io;
        self.failed += usize::from(!row.errors.is_empty());
        self.warned += row.warnings.len();
        if let Some(count) = row.matches {
            *self.matches.get_or_insert(0) += count;
            self.matched_items += usize::from(count > 0);
        }
        Ok(())
    }

    fn print(&mut self, row: &Record) -> std::io::Result<()> {
        // A search across a BSA can skip thousands of clean, empty rows.
        // Keep diagnostics and all per-source records in the JSON stream.
        if row.matches == Some(0) && row.warnings.is_empty() && row.errors.is_empty() {
            return Ok(());
        }
        if !self.listing {
            if let Some(path) = &row.output {
                writeln!(self.out, "{} -> {}", row.source, path.display())?;
            } else {
                writeln!(self.out, "{}", row.source)?;
            }
        }
        if !row.text.is_empty() {
            self.out.write_all(row.text.as_bytes())?;
            if !row.text.ends_with('\n') {
                writeln!(self.out)?;
            }
        }
        for warning in &row.warnings {
            let detail = warning["message"].as_str().unwrap_or_default();
            let code = warning["code"].as_str().unwrap_or_default();
            let source = warning["source"].as_str();
            let offset = warning["offset"]
                .as_u64()
                .map_or_default(|value| format!(" @0x{value:X}"));
            if self.listing {
                eprintln!(
                    "{}: warning[{code}]{offset}: {detail}",
                    source.unwrap_or(&row.source)
                );
            } else {
                write!(self.out, "  ")?;
                if let Some(name) = source {
                    write!(self.out, "{name}: ")?;
                }
                writeln!(self.out, "warning[{code}]{offset}: {detail}")?;
            }
        }
        for error in &row.errors {
            if self.listing {
                eprintln!("{}: error: {error}", row.source);
            } else {
                writeln!(self.out, "  error: {error}")?;
            }
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<ExitCode, CliError> {
        if self.total == 0 {
            self.push(&Record {
                source: "input".into(),
                errors: vec!["no matching input files".into()],
                ..Record::default()
            })?;
        }
        match (self.format, self.matches) {
            (OutputFormat::Json, hits) => {
                let mut summary =
                    json!({"items":self.total,"failed":self.failed,"warnings":self.warned});
                if let Some(count) = hits {
                    summary["matches"] = json!(count);
                    summary["matched_items"] = json!(self.matched_items);
                }
                writeln!(self.out, "],\"summary\":{summary}}}").map_err(CliError::Output)?;
            },
            (OutputFormat::Text, Some(count)) => writeln!(
                self.out,
                "{count} {} in {} of {} {}, {} failed, {} warnings",
                if count == 1 { "match" } else { "matches" },
                self.matched_items,
                self.total,
                if self.total == 1 { "item" } else { "items" },
                self.failed,
                self.warned
            )
            .map_err(CliError::Output)?,
            (OutputFormat::Text, None) if !self.listing && self.total > 1 => writeln!(
                self.out,
                "{} items, {} failed, {} warnings",
                self.total, self.failed, self.warned
            )
            .map_err(CliError::Output)?,
            (OutputFormat::Text, None) => {},
        }
        Ok(if self.io {
            ExitCode::FAILURE
        } else if self.failed != 0 {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        })
    }
}
