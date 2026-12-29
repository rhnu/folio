//! Match versions by artifact name in collections. A pair of explicit files
//! can also be compared after renaming. Duplicates always require selection.
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::Write,
    path::{Path, PathBuf},
};

use clap::Args;
use folio_format_pex::{PexFile, PexInspection};
use folio_pex_tools::{
    decompile::Declarations,
    diff::{self, Change},
    input::{self, Input, InputKind},
};
use serde_json::json;

use super::{CliError, Failure, Record, Reports, catalog::Context};

#[derive(Debug, Args)]
pub(super) struct Options {
    /// Earlier PEX, directory or BSA.
    left: PathBuf,
    /// Later PEX, directory or BSA.
    right: PathBuf,
    /// Path in the earlier BSA.
    #[arg(long)]
    left_entry: Option<String>,
    /// Zero-based ordinal in the earlier BSA.
    #[arg(long)]
    left_index: Option<usize>,
    /// Path in the later BSA.
    #[arg(long)]
    right_entry: Option<String>,
    /// Zero-based ordinal in the later BSA.
    #[arg(long)]
    right_index: Option<usize>,
    /// Also compare recoverable PSC for modified bodies.
    #[arg(long)]
    source: bool,
    #[command(flatten)]
    context: Context,
}

#[derive(Default)]
struct Pair<'a> {
    left: Vec<&'a Input>,
    right: Vec<&'a Input>,
}

fn pairs<'a>(left: &'a [Input], right: &'a [Input]) -> Vec<Pair<'a>> {
    if let ([before], [after]) = (left, right) {
        return vec![Pair {
            left: vec![before],
            right: vec![after],
        }];
    }
    let mut pairs: BTreeMap<String, Pair<'_>> = BTreeMap::new();
    for (side, inputs) in [(false, left), (true, right)] {
        for input in inputs {
            let name = input
                .relative
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            let pair = pairs.entry(name).or_default();
            if side {
                pair.right.push(input);
            } else {
                pair.left.push(input);
            }
        }
    }
    pairs.into_values().collect()
}

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    options: &Options,
    manifest: Option<&Path>,
) -> Result<(), CliError> {
    let left = input::discover(
        std::slice::from_ref(&options.left),
        InputKind::Pex,
        options.left_entry.as_deref(),
        options.left_index,
    );
    let right = input::discover(
        std::slice::from_ref(&options.right),
        InputKind::Pex,
        options.right_entry.as_deref(),
        options.right_index,
    );
    reports.discover(&left)?;
    reports.discover(&right)?;
    if left.inputs.is_empty() || right.inputs.is_empty() {
        return Ok(());
    }
    let catalog = options.context.load(reports, manifest)?.unwrap_or_default();
    let declarations = catalog.declarations();
    for pair in pairs(&left.inputs, &right.inputs) {
        let mut row = match (pair.left.as_slice(), pair.right.as_slice()) {
            ([a], [b]) => {
                let mut row = Record::from_input(a);
                row.source = format!("{}  ->  {}", a.label(), b.label());
                if let Err(e) = compare(&mut row, a, b, options.source, &declarations) {
                    row.failed(e);
                }
                row
            },
            ([input], []) => unpaired(input, "removed"),
            ([], [input]) => unpaired(input, "added"),
            _ => {
                let names = |items: &[&Input]| items.iter().map(|i| i.label()).collect::<Vec<_>>();
                let mut row = Record {
                    source: pair
                        .left
                        .iter()
                        .chain(&pair.right)
                        .map(|i| i.label())
                        .collect::<Vec<_>>()
                        .join(", "),
                    result: json!({"status":"ambiguous","left":names(&pair.left),"right":names(&pair.right)}),
                    ..Record::default()
                };
                row.failed(Failure::invalid("multiple copies match, specify a file or select a BSA path and ordinal on each side"));
                row
            },
        };
        if (!left.issues.is_empty() || !right.issues.is_empty())
            && row
                .result
                .get("status")
                .and_then(|v| v.as_str())
                .is_some_and(|status| matches!(status, "added" | "removed"))
        {
            row.warn(
                "partial_inventory",
                "enumeration had issues, the counterpart may be unavailable",
            );
        }
        reports.push(&row)?;
    }
    Ok(())
}

fn unpaired(input: &Input, status: &str) -> Record {
    let mut row = Record::from_input(input);
    row.text = format!("  {status}");
    row.result = json!({"status":status});
    if let Err(error) = read(&mut row, input) {
        row.failed(error);
    }
    row
}

fn read(row: &mut Record, input: &Input) -> Result<(Vec<u8>, PexInspection), Failure> {
    let bytes = input
        .read()
        .map_err(|e| Failure::from(e).at(&input.label()))?;
    let decoded = PexFile::inspect_bytes(&bytes)
        .map_err(|e| Failure::invalid(format!("{}: {e}", input.label())))?;
    let old = row.errors.len();
    let warnings = row.warnings.len();
    row.note_input(&decoded);
    for error in &mut row.errors[old..] {
        *error = format!("{}: {error}", input.label());
    }
    for warning in &mut row.warnings[warnings..] {
        warning["source"] = json!(input.label());
    }
    Ok((bytes, decoded))
}

fn compare(
    row: &mut Record,
    a: &Input,
    b: &Input,
    source: bool,
    declarations: &Declarations<'_>,
) -> Result<(), Failure> {
    let (raw_left, left) = read(row, a)?;
    let (raw_right, right) = read(row, b)?;
    let changes = diff::compare(
        &left,
        &raw_left,
        &right,
        &raw_right,
        source,
        Some(declarations),
    );
    let mut counts = BTreeMap::new();
    for change in &changes {
        *counts.entry(change.category).or_insert(0usize) += 1;
    }
    let equal = raw_left == raw_right;
    let status = if equal { "identical" } else { "changed" };
    let first = raw_left
        .iter()
        .zip(&raw_right)
        .take_while(|(l, r)| l == r)
        .count();
    let describe = |input: &Input, raw: &[u8]| json!({"source":input.label(),"path":input.path,"entry":input.entry,"entry_index":input.entry_index,"bytes":raw.len(),"blake3":blake3::hash(raw).to_hex().as_str()});
    row.result = json!({"status":status,"left":describe(a,&raw_left),"right":describe(b,&raw_right),
        "first_different_byte":(!equal).then_some(first),"counts":counts,"changes":changes});
    if equal {
        row.text = "  identical bytes".into();
    } else {
        writeln!(
            row.text,
            "  {} -> {} bytes, first difference @0x{first:X}",
            raw_left.len(),
            raw_right.len()
        )
        .expect("String writes are infallible");
        for change in &changes {
            render(&mut row.text, change);
        }
    }
    Ok(())
}

pub(super) fn render(out: &mut String, change: &Change) {
    write!(
        out,
        "  [{}] {}",
        change.category,
        change.path.escape_debug()
    )
    .expect("String writes are infallible");
    if let Some(index) = change.instruction {
        write!(out, " [{index}]").expect("String writes are infallible");
    }
    if let Some(detail) = &change.detail {
        write!(out, "  {detail}").expect("String writes are infallible");
    }
    out.push('\n');
    for (prefix, part, offset) in [
        ('-', &change.before, change.before_offset),
        ('+', &change.after, change.after_offset),
    ] {
        if let Some(value) = part {
            for line in value.lines() {
                write!(out, "    {prefix} ").expect("String writes are infallible");
                if let Some(addr) = offset {
                    write!(out, "@0x{addr:X} ").expect("String writes are infallible");
                }
                writeln!(out, "{line}").expect("String writes are infallible");
            }
        }
    }
}
