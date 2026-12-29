//! Search flags and presentation. The same member selection and query engine
//! serve loose files and archive entries.
use std::{fmt::Write as _, io::Write, path::Path};

use clap::{Args, ValueEnum};
use folio_format_pex::PexFile;
use folio_pex_tools::{
    input::Input,
    query::{Candidate, DependencyIndex, FindKind, Hit, Query, RefFilter, RefKind},
};
use serde_json::json;

use super::{CliError, Failure, Inputs, Record, Reports, catalog::Context, select::Selection};

#[derive(Debug, Args)]
pub(super) struct Scope {
    #[command(flatten)]
    inputs: Inputs,
    #[command(flatten)]
    selection: Selection,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false)]
pub(super) struct Pattern {
    /// Match any declaration, instruction or constant (case-insensitive substring).
    #[arg(long)]
    text: Option<String>,
    /// Script declaration.
    #[arg(long)]
    script: Option<String>,
    /// Names of states.
    #[arg(long)]
    state_name: Option<String>,
    /// Names of methods or properties.
    #[arg(long)]
    member_name: Option<String>,
    /// Opcode in CK or PEX spelling.
    #[arg(long)]
    opcode: Option<String>,
    /// String table entries and string operands.
    #[arg(long)]
    string: Option<String>,
    /// Constant, including hexadecimal integers.
    #[arg(long, allow_negative_numbers = true)]
    constant: Option<String>,
    /// Property declarations and get/set instructions.
    #[arg(long)]
    property: Option<String>,
    /// Calls to a method or global function.
    #[arg(long)]
    call: Option<String>,
}

impl Pattern {
    fn selector(&self) -> (FindKind, &str) {
        [
            (FindKind::Script, &self.script),
            (FindKind::State, &self.state_name),
            (FindKind::Member, &self.member_name),
            (FindKind::Opcode, &self.opcode),
            (FindKind::String, &self.string),
            (FindKind::Constant, &self.constant),
            (FindKind::Property, &self.property),
            (FindKind::Call, &self.call),
        ]
        .into_iter()
        .find_map(|(kind, pattern)| Some((kind, pattern.as_deref()?)))
        .unwrap_or((FindKind::Any, self.text.as_deref().unwrap_or_default()))
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Kind {
    Any,
    Call,
    Read,
    Write,
    Event,
    Form,
}

#[derive(Debug, Args)]
pub(super) struct References {
    #[arg(long,value_enum,default_value_t=Kind::Any)]
    kind: Kind,
    /// Symbol or event name (case-insensitive substring).
    #[arg(long)]
    name: Option<String>,
    /// Exact plugin filename, ignoring case.
    #[arg(long)]
    plugin: Option<String>,
    /// Unsigned decimal or 0x-prefixed hexadecimal `FormID`.
    #[arg(long,value_parser=parse_id)]
    form_id: Option<u32>,
}

fn parse_id(value: &str) -> Result<u32, String> {
    if let Some(digits) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        u32::from_str_radix(digits, 16)
    } else {
        value.parse()
    }
    .map_err(|e| format!("invalid 32-bit FormID {value}: {e}"))
}

impl References {
    fn filter(&self) -> RefFilter<'_> {
        RefFilter {
            kind: match self.kind {
                Kind::Any => RefKind::Any,
                Kind::Call => RefKind::Call,
                Kind::Read => RefKind::Read,
                Kind::Write => RefKind::Write,
                Kind::Event => RefKind::Event,
                Kind::Form => RefKind::Form,
            },
            name: self.name.as_deref(),
            plugin: self.plugin.as_deref(),
            form_id: self.form_id,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Operation<'a> {
    Find(&'a Pattern),
    References(&'a References),
    Dependencies(&'a DependencyIndex<'a>),
    Check(&'a DependencyIndex<'a>),
}

pub(super) fn dependencies(
    reports: &mut Reports<'_, impl Write>,
    scope: &Scope,
    context: &Context,
    manifest: Option<&Path>,
    check: bool,
) -> Result<(), CliError> {
    let catalog = context.load(reports, manifest)?;
    let candidates = catalog
        .iter()
        .flat_map(|catalog| &catalog.scripts)
        .map(|(source, script)| Candidate { source, script })
        .collect::<Vec<_>>();
    let index = DependencyIndex::new(
        (catalog.is_some() && context.supplied(manifest)).then_some(candidates.as_slice()),
    );
    run(
        reports,
        scope,
        if check {
            Operation::Check(&index)
        } else {
            Operation::Dependencies(&index)
        },
    )
}

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    scope: &Scope,
    op: Operation<'_>,
) -> Result<(), CliError> {
    let inventory = scope.inputs.scan();
    reports.discover(&inventory)?;
    for input in &inventory.inputs {
        let mut row = Record::from_input(input);
        if let Err(error) = search(input, &mut row, &scope.selection, &op, reports.json()) {
            row.failed(error);
        }
        reports.push(&row)?;
    }
    Ok(())
}

fn search(
    input: &Input,
    row: &mut Record,
    selection: &Selection,
    op: &Operation<'_>,
    json: bool,
) -> Result<(), Failure> {
    let inspection =
        PexFile::inspect_bytes(&input.read()?).map_err(|e| Failure::invalid(e.to_string()))?;
    row.note_input(&inspection);
    let members = selection.members(&inspection.file);
    let mut query = Query::new(&inspection, members.as_deref());
    if let Some(name) = &selection.object {
        query = query.object(name);
    }
    let hits = match op {
        Operation::Find(pattern) => {
            let (kind, text) = pattern.selector();
            query.find(kind, text)
        },
        Operation::References(filter) => query.refs(&filter.filter()),
        Operation::Dependencies(index) => query.deps(index),
        Operation::Check(index) => {
            let mut issues = query.check();
            let dependencies = query.deps(index);
            let unverified = dependencies
                .iter()
                .filter(|hit| matches!(hit.status, Some("unprovided" | "unknown")))
                .count();
            issues.extend(dependencies.into_iter().filter(|hit| {
                matches!(
                    hit.status,
                    Some("missing" | "ambiguous" | "signature-mismatch")
                )
            }));
            for hit in &issues {
                let mut message = String::new();
                render(&mut message, hit).expect("String writes are infallible");
                row.warn(hit.status.unwrap_or(hit.kind), message.trim());
            }
            if json {
                row.result = json!({"findings":issues,"unverified":unverified});
            } else {
                writeln!(
                    row.text,
                    "  {} findings, {unverified} dependency sites unverified",
                    issues.len()
                )
                .expect("String writes are infallible");
            }
            return Ok(());
        },
    };
    row.matches = Some(hits.len());
    if json {
        row.result = json!({"count":hits.len(),"matches":hits});
    } else {
        for hit in &hits {
            render(&mut row.text, hit).expect("String writes are infallible");
        }
    }
    Ok(())
}

fn render(out: &mut String, hit: &Hit) -> std::fmt::Result {
    write!(out, "  {}", hit.object.as_deref().unwrap_or("<file>"))?;
    for part in [&hit.state, &hit.member]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
    {
        write!(out, ".{part}")?;
    }
    if let Some(pc) = hit.instruction {
        write!(out, " [{pc}]")?;
    }
    if let Some(pos) = hit.offset {
        write!(out, " @0x{pos:x}")?;
    }
    write!(out, "  {} {}", hit.kind, hit.value.escape_debug())?;
    if let Some(status) = hit.status.or(hit.evidence) {
        write!(out, " ({status})")?;
    }
    if let Some(plugin) = &hit.plugin {
        write!(out, " {plugin:?}")?;
    }
    if let Some(evidence) = hit.plugin_evidence {
        write!(out, " plugin={evidence}")?;
    }
    if let Some(id) = hit.form_id {
        write!(out, " 0x{id:X}")?;
    }
    if let Some(evidence) = hit.form_evidence {
        write!(out, " form={evidence}")?;
    }
    if let Some(pc) = hit.origin_instruction {
        write!(out, " from [{pc}]")?;
    }
    if let Some(detail) = &hit.detail {
        write!(out, "  {detail}")?;
    }
    if !hit.candidates.is_empty() {
        write!(out, "  {}", hit.candidates.join(", "))?;
    }
    out.push('\n');
    Ok(())
}
