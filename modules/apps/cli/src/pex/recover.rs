use std::{fmt::Write as _, io::Write, path::Path};

use folio_format_pex::PexFile;
use folio_pex_tools::{
    decompile::{Declarations, DecompileOptions, decompile},
    input::{Input, Inventory},
};
use serde_json::json;

use super::{CliError, Failure, Record, Reports, catalog::Catalog, destination, select::Selection};

pub(super) const SOURCE_DIGEST: &str = "; Folio PEX BLAKE3 ";
pub(super) const SOURCE_MEMBER: &str = "; Folio PEX member ";

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    inventory: &Inventory,
    selection: &Selection,
    catalog: &Catalog,
    annotate: bool,
    target: Option<&Path>,
) -> Result<(), CliError> {
    reports.discover(inventory)?;
    let paths = destination::plan(&inventory.inputs, target, "psc");
    let declarations = catalog.declarations();
    for (input, path) in inventory.inputs.iter().zip(paths) {
        let mut row = Record::from_input(input);
        if let Err(error) = path.and_then(|path| {
            recover(
                input,
                &mut row,
                selection,
                &declarations,
                annotate,
                path.as_deref(),
            )
        }) {
            row.failed(error);
        }
        row.plain = target.is_none()
            && inventory.inputs.len() == 1
            && inventory.issues.is_empty()
            && !row.text.is_empty();
        reports.push(&row)?;
    }
    Ok(())
}

fn recover(
    input: &Input,
    row: &mut Record,
    selection: &Selection,
    declarations: &Declarations<'_>,
    annotate: bool,
    path: Option<&Path>,
) -> Result<(), Failure> {
    let bytes = input.read()?;
    let inspection = PexFile::inspect_bytes(&bytes).map_err(|e| Failure::invalid(e.to_string()))?;
    row.note_input(&inspection);
    let file = &inspection.file;
    let (object, member) = selection.single(file)?;
    let mut result = decompile(
        file,
        &DecompileOptions {
            object,
            member,
            annotate,
            declarations: Some(declarations),
        },
    )
    .map_err(Failure::invalid)?;
    let digest = blake3::hash(&bytes).to_hex();
    if let Some(id) = member
        && let Some(name) = file.member_name(id)
        && !name.contains(char::is_control)
    {
        writeln!(
            result.source,
            "\n{SOURCE_DIGEST}{digest}\n{SOURCE_MEMBER}{name}"
        )
        .expect("String writes are infallible");
    }
    for warning in result.warnings {
        row.warn("decompile", warning);
    }
    if !result.complete {
        row.errors
            .push("incomplete source recovery, use this output for reading only".into());
    }
    row.result =
        json!({"complete":result.complete,"blake3":digest.as_str(),"mappings":result.mappings});
    if let Some(path) = path {
        let output = if result.complete {
            path.to_owned()
        } else {
            path.with_extension("psc.partial")
        };
        destination::save(&output, result.source.as_bytes())?;
        row.output = Some(output);
    } else {
        row.text = result.source;
        row.result["source"] = json!(row.text);
    }
    Ok(())
}
