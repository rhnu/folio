//! Publish one selected replacement. The project, source text and PEX are all
//! rechecked immediately before writing the content-addressed loose artifact.
use std::{
    fmt::Write as _,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use clap::Args;
use folio_diagnostics::{Diagnostic, Severity};
use folio_format_pex::PexFile;
use folio_pex_tools::input::Input;
use folio_project_resolve::load_and_resolve;
use folio_source::LineIndex;

#[cfg(test)]
mod tests;
use serde_json::json;

use super::{
    CliError, Failure, Inputs, Record, Reports,
    recover::{SOURCE_DIGEST, SOURCE_MEMBER},
    select::Selection,
};

#[derive(Debug, Args)]
pub(super) struct Options {
    #[command(flatten)]
    inputs: Inputs,
    /// Original script, required when more than one object matches.
    #[arg(long)]
    object: Option<String>,
    /// `State.Function`, `.DefaultStateFunction`, `Property.Get` or `Property.Set`.
    #[arg(long)]
    member: String,
    /// Edited UTF-8 Papyrus function fragment or full PSC script.
    #[arg(long)]
    source: PathBuf,
    /// Require this original BLAKE3 digest (also checked automatically on exported fragments).
    #[arg(long)]
    expect: Option<String>,
}

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    options: Options,
    manifest: Option<&Path>,
) -> Result<(), CliError> {
    let inventory = options.inputs.scan();
    reports.discover(&inventory)?;
    if inventory.inputs.is_empty() {
        return Ok(());
    }
    if inventory.inputs.len() != 1 || inventory.issues.iter().any(|issue| !issue.warning) {
        for input in &inventory.inputs {
            let mut row = Record::from_input(input);
            row.failed(Failure::invalid(
                "patch requires one unambiguous input, use a file or select a BSA entry and index",
            ));
            reports.push(&row)?;
        }
        return Ok(());
    }
    let input = &inventory.inputs[0];
    let mut row = Record::from_input(input);
    if let Err(e) = compile(input, options, manifest, &mut row) {
        row.failed(e);
    }
    reports.push(&row)
}

fn check_source(
    text: &str,
    member: &str,
    digest: &str,
    expected: Option<&str>,
) -> Result<(), Failure> {
    for expected in expected.into_iter().chain(
        text.lines()
            .filter_map(|line| line.trim().strip_prefix(SOURCE_DIGEST)),
    ) {
        if !expected.eq_ignore_ascii_case(digest) {
            return Err(Failure::invalid(format!(
                "source PEX has changed, expected BLAKE3 {expected}, found {digest}"
            )));
        }
    }
    for name in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix(SOURCE_MEMBER))
    {
        if !member.eq_ignore_ascii_case(name) {
            return Err(Failure::invalid(format!(
                "the fragment was exported from {name}, selected {member}"
            )));
        }
    }
    Ok(())
}

fn diagnostics(row: &mut Record, issues: Vec<Diagnostic>, source: &Path, text: &str) {
    let lines = LineIndex::new(text);
    for issue in issues {
        let location = |offset| {
            lines
                .line_col(offset)
                .map_or_else(String::new, |(line, col)| {
                    format!(":{}:{}", line + 1, col + 1)
                })
        };
        let start = issue
            .primary
            .map_or_else(String::new, |span| location(span.range.start));
        let mut message = format!("{}{start}: {}", source.display(), issue.message);
        for related in issue.related {
            write!(
                message,
                "\n    {}{}: {}",
                source.display(),
                location(related.span.range.start),
                related.message
            )
            .expect("String writes are infallible");
        }
        if issue.severity == Severity::Error {
            row.errors.push(format!("[{}] {message}", issue.code));
        } else {
            row.warn(&issue.code, message);
        }
    }
}

fn read_patch_source(source: &Path) -> Result<String, Failure> {
    if source
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("folio"))
    {
        return Err(Failure::invalid(
            "pex patch requires Papyrus source. Compile .folio scripts with folio build.",
        ));
    }
    fs::read_to_string(source)
        .map_err(|error| Failure::io(format!("{}: {error}", source.display())))
}

fn compile(
    input: &Input,
    options: Options,
    manifest: Option<&Path>,
    row: &mut Record,
) -> Result<(), Failure> {
    let raw = input.read()?;
    let digest = blake3::hash(&raw).to_hex();
    let inspection = PexFile::inspect_bytes(&raw).map_err(|e| Failure::invalid(e.to_string()))?;
    row.note_input(&inspection);
    if !row.errors.is_empty() {
        return Ok(());
    }
    let file = &inspection.file;
    let selection = Selection {
        object: options.object,
        member: Some(options.member),
        state: None,
    };
    let (index, id) = selection.single(file)?;
    let id = id.ok_or_else(|| Failure::invalid("missing replacement target"))?;
    let member = file
        .member_name(id)
        .ok_or_else(|| Failure::invalid("invalid member name"))?;
    let object = file
        .resolve_string(file.objects[index].name)
        .ok_or_else(|| Failure::invalid("invalid object name"))?;
    let original_source = read_patch_source(&options.source)?;
    let text = original_source.trim_start_matches('\u{feff}');
    check_source(text, &member, digest.as_str(), options.expect.as_deref())?;
    let cwd = std::env::current_dir().map_err(|e| Failure::io(e.to_string()))?;
    let project = load_and_resolve(&cwd, manifest)
        .map_err(|e| Failure::invalid(CliError::Project(e).to_string()))?;
    let patched = match folio_build::patch::replace_member(&project, file, id, text) {
        Ok(patch) => patch,
        Err(issues) => {
            diagnostics(row, issues, &options.source, text);
            if row.errors.is_empty() {
                return Err(Failure::invalid("replacement compilation failed"));
            }
            return Ok(());
        },
    };
    diagnostics(row, patched.diagnostics, &options.source, text);
    if !row.errors.is_empty() {
        return Ok(());
    }
    let bytes = patched
        .file
        .write_preserving()
        .map_err(|e| Failure::invalid(e.to_string()))?;
    let updated = PexFile::inspect_bytes(&bytes)
        .map_err(|e| Failure::invalid(format!("cannot read the replacement PEX: {e}")))?;
    if let Some(error) = updated.errors.first() {
        return Err(Failure::invalid(format!(
            "invalid replacement PEX: {error}"
        )));
    }
    let result = &updated.file;
    folio_pex_tools::diff::verify_patch(file, result, id).map_err(Failure::invalid)?;
    let changes = folio_pex_tools::diff::compare(&inspection, &raw, &updated, &bytes, false, None);
    let previous = file
        .function(id)
        .ok_or_else(|| Failure::invalid("missing original function"))?;
    let next = result
        .function(id)
        .ok_or_else(|| Failure::invalid("missing replacement function"))?;
    let added = result
        .string_table()
        .len()
        .saturating_sub(file.string_table().len());
    if input.fresh_read()? != raw || read_patch_source(&options.source)? != original_source {
        return Err(Failure::invalid(
            "the PEX or the source changed during compilation",
        ));
    }
    project
        .confirmed_disk()
        .map_err(|e| Failure::invalid(CliError::Project(e).to_string()))?;
    let root = Path::new(&project.loaded().root_key)
        .parent()
        .ok_or_else(|| Failure::invalid("invalid project root"))?;
    row.output = Some(
        folio_build::output::save_patch(root, &format!("{object}.pex"), &bytes)
            .map_err(|e| Failure::io(e.to_string()))?,
    );
    row.text = format!(
        "  {object}.{member}: {} -> {} instructions, {} -> {} locals, {added} new strings",
        previous.instructions.len(),
        next.instructions.len(),
        previous.locals.len(),
        next.locals.len()
    );
    row.text.push('\n');
    for change in &changes {
        super::diff::render(&mut row.text, change);
    }
    row.result = json!({"object":object,"member":member,"source":options.source,"original_blake3":digest.as_str(),
        "blake3":blake3::hash(&bytes).to_hex().as_str(),"bytes":bytes.len(),"added_strings":added,
        "instructions":{"before":previous.instructions.len(),"after":next.instructions.len()},
        "locals":{"before":previous.locals.len(),"after":next.locals.len()},"changes":changes});
    Ok(())
}
