use std::{io::Write, path::Path};

use folio_format_pex::PexFile;
use folio_pex_tools::{
    assembly::{self, Syntax},
    input::{Input, Inventory},
};
use serde_json::json;

use super::{CliError, Failure, Record, Reports, destination};

#[derive(Clone, Copy)]
pub(super) enum Conversion {
    Disassemble(Syntax),
    Assemble(Option<Syntax>),
    Normalize,
}

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    inventory: &Inventory,
    conversion: Conversion,
    target: Option<&Path>,
) -> Result<(), CliError> {
    reports.discover(inventory)?;
    let extension = match conversion {
        Conversion::Disassemble(Syntax::Folio) => "fpas",
        Conversion::Disassemble(Syntax::Ck) => "pas",
        _ => "pex",
    };
    let paths = destination::plan(&inventory.inputs, target, extension);
    for (input, path) in inventory.inputs.iter().zip(paths) {
        let mut row = Record::from_input(input);
        if let Err(error) =
            path.and_then(|path| convert(input, &mut row, conversion, path.as_deref()))
        {
            row.failed(error);
        }
        row.plain = target.is_none()
            && inventory.inputs.len() == 1
            && inventory.issues.is_empty()
            && row.errors.is_empty();
        reports.push(&row)?;
    }
    Ok(())
}

fn convert(
    input: &Input,
    row: &mut Record,
    conversion: Conversion,
    path: Option<&Path>,
) -> Result<(), Failure> {
    let bytes = input.read()?;
    let output = if let Conversion::Assemble(syntax) = conversion {
        let syntax = syntax.unwrap_or_else(|| {
            if input
                .relative
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pas"))
            {
                Syntax::Ck
            } else {
                Syntax::Folio
            }
        });
        let file = assembly::assemble_bytes(&bytes, syntax)
            .map_err(|e| Failure::invalid(e.to_string()))?;
        file.write_preserving()
            .map_err(|e| Failure::invalid(e.to_string()))?
    } else {
        let inspection =
            PexFile::inspect_bytes(&bytes).map_err(|e| Failure::invalid(e.to_string()))?;
        row.note_input(&inspection);
        if !row.errors.is_empty() {
            return Ok(());
        }
        let file = &inspection.file;
        if let Conversion::Disassemble(syntax) = conversion {
            let listing =
                assembly::disassemble(file, syntax).map_err(|e| Failure::invalid(e.to_string()))?;
            for warning in &listing.warnings {
                row.warn("assembly", warning);
            }
            if path.is_none() {
                row.text = listing.text;
                row.result = json!({"listing":row.text});
                return Ok(());
            }
            listing.into_bytes()
        } else {
            file.normalized()
                .and_then(|file| file.write_preserving())
                .map_err(|e| Failure::invalid(e.to_string()))?
        }
    };
    let output_path = path.ok_or_else(|| Failure::invalid("missing output path"))?;
    destination::save(output_path, &output)?;
    row.output = Some(output_path.to_owned());
    row.result = json!({"bytes":output.len(),"blake3":blake3::hash(&output).to_hex().as_str()});
    Ok(())
}
