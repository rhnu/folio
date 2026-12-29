//! Artifact operations load a project for PSC patch compilation or explicit declaration context.
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Args, Subcommand, ValueEnum};
use folio_pex_tools::{
    assembly::Syntax,
    input::{self, InputKind, Inventory},
};

use super::{CliError, OutputFormat};

mod catalog;
mod convert;
mod destination;
mod diff;
mod patch;
mod query;
mod recover;
mod report;
mod select;
#[cfg(test)]
mod tests;
mod view;
use report::{Failure, Record, Reports};

#[derive(Debug, Args)]
pub(super) struct Options {
    /// Report format. Generated .pex, .pas and .psc files are independent of this option.
    #[arg(long,global=true,value_enum,default_value_t=OutputFormat::Text)]
    format: OutputFormat,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Compare bytes, metadata, declarations, storage, instructions and optional source.
    Diff(diff::Options),
    /// Display version, compiler metadata, script objects, states and diagnostics.
    Info(Inputs),
    /// Show declarations, operands, labels, debug lines and absolute byte offsets.
    Dump {
        #[command(flatten)]
        inputs: Inputs,
        #[command(flatten)]
        selection: select::Selection,
        /// Include file-wide string and debug tables when selecting members.
        #[arg(long)]
        tables: bool,
    },
    /// Find declarations, strings, constants, calls, opcodes or property accesses.
    Find {
        #[command(flatten)]
        scope: query::Scope,
        #[command(flatten)]
        pattern: query::Pattern,
    },
    /// Trace calls, reads, writes, events and plugin `FormIDs`.
    Refs {
        #[command(flatten)]
        scope: query::Scope,
        #[command(flatten)]
        filter: query::References,
    },
    /// Locate parents, types and external calls. Optionally resolve against selected declarations.
    Deps {
        #[command(flatten)]
        scope: query::Scope,
        #[command(flatten)]
        context: catalog::Context,
    },
    /// Diagnose structural, declaration and control-flow issues.
    Check {
        #[command(flatten)]
        scope: query::Scope,
        #[command(flatten)]
        context: catalog::Context,
    },
    /// Compile one compatible body and write a loose PEX under .folio/patches.
    Patch(patch::Options),
    /// Recover a .psc script or a single editable member. Incomplete readings use .psc.partial.
    Decompile {
        #[command(flatten)]
        inputs: Inputs,
        #[command(flatten)]
        selection: select::Selection,
        #[command(flatten)]
        context: catalog::Context,
        /// Include the original instructions beside recovered statements.
        #[arg(long)]
        annotate: bool,
        /// New file or directory. Omit to display the source.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Produce editable assembly. Folio syntax preserves binary layout.
    Disasm {
        #[command(flatten)]
        inputs: Inputs,
        #[arg(long,value_enum,default_value_t=Dialect::Folio)]
        syntax: Dialect,
        /// File or directory. Omit to display the listing.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Assemble .fpas or CK .pas without invoking an external assembler.
    Asm {
        #[arg(required = true, value_name = "INPUT")]
        paths: Vec<PathBuf>,
        /// Override syntax detection by file extension.
        #[arg(long, value_enum)]
        syntax: Option<Dialect>,
        /// New .pex file or output directory.
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Rebuild a compact string table and canonicalize known encodings.
    Normalize {
        #[command(flatten)]
        inputs: Inputs,
        /// New .pex file or output directory.
        #[arg(short, long)]
        output: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Dialect {
    Folio,
    Ck,
}

impl From<Dialect> for Syntax {
    fn from(value: Dialect) -> Self {
        match value {
            Dialect::Folio => Self::Folio,
            Dialect::Ck => Self::Ck,
        }
    }
}

#[derive(Debug, Args)]
struct Inputs {
    /// One or more files, directories or Skyrim BSA archives.
    #[arg(required = true, value_name = "INPUT")]
    paths: Vec<PathBuf>,
    /// Select a path within an archive, e.g. Scripts/Example.pex.
    #[arg(long)]
    entry: Option<String>,
    /// Select a specific zero-based archive member.
    #[arg(long)]
    entry_index: Option<usize>,
}

impl Inputs {
    fn scan(&self) -> Inventory {
        input::discover(
            &self.paths,
            InputKind::Pex,
            self.entry.as_deref(),
            self.entry_index,
        )
    }
}

pub(super) fn run(
    out: &mut impl Write,
    options: Options,
    manifest: Option<&Path>,
) -> Result<ExitCode, CliError> {
    use convert::Conversion;
    let mut reports = Reports::new(out, options.format);
    match options.action {
        Action::Diff(options) => diff::run(&mut reports, &options, manifest)?,
        Action::Info(inputs) => view::run(&mut reports, &inputs.scan(), None, false)?,
        Action::Dump {
            inputs,
            selection,
            tables,
        } => view::run(&mut reports, &inputs.scan(), Some(&selection), tables)?,
        Action::Find { scope, pattern } => {
            query::run(&mut reports, &scope, query::Operation::Find(&pattern))?;
        },
        Action::Refs { scope, filter } => {
            query::run(&mut reports, &scope, query::Operation::References(&filter))?;
        },
        Action::Deps { scope, context } => {
            query::dependencies(&mut reports, &scope, &context, manifest, false)?;
        },
        Action::Check { scope, context } => {
            query::dependencies(&mut reports, &scope, &context, manifest, true)?;
        },
        Action::Patch(options) => patch::run(&mut reports, options, manifest)?,
        Action::Decompile {
            inputs,
            selection,
            context,
            annotate,
            output,
        } => {
            let inventory = inputs.scan();
            reports.listing(&inventory, output.as_deref());
            if let Some(catalog) = context.load(&mut reports, manifest)? {
                recover::run(
                    &mut reports,
                    &inventory,
                    &selection,
                    &catalog,
                    annotate,
                    output.as_deref(),
                )?;
            } else {
                reports.discover(&inventory)?;
            }
        },
        Action::Disasm {
            inputs,
            syntax,
            output,
        } => convert::run(
            &mut reports,
            &inputs.scan(),
            Conversion::Disassemble(syntax.into()),
            output.as_deref(),
        )?,
        Action::Asm {
            paths,
            syntax,
            output,
        } => convert::run(
            &mut reports,
            &input::discover(&paths, InputKind::Assembly, None, None),
            Conversion::Assemble(syntax.map(Into::into)),
            Some(&output),
        )?,
        Action::Normalize { inputs, output } => convert::run(
            &mut reports,
            &inputs.scan(),
            Conversion::Normalize,
            Some(&output),
        )?,
    }
    reports.finish()
}
