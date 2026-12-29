//! Human-readable output and JSON share resolved values and physical locations.
use std::{fmt::Write as _, io::Write};

use folio_format_pex::PexFile;
use folio_pex_tools::{
    input::{Input, Inventory},
    view::{self, Dump, Function, Operand, Summary},
};

use super::{CliError, Failure, Record, Reports, select::Selection};

pub(super) fn run(
    reports: &mut Reports<'_, impl Write>,
    inventory: &Inventory,
    selection: Option<&Selection>,
    tables: bool,
) -> Result<(), CliError> {
    reports.discover(inventory)?;
    for input in &inventory.inputs {
        let mut row = Record::from_input(input);
        if let Err(error) = describe(input, &mut row, selection, tables, reports.json()) {
            row.failed(error);
        }
        reports.push(&row)?;
    }
    Ok(())
}

fn describe(
    input: &Input,
    row: &mut Record,
    selection: Option<&Selection>,
    tables: bool,
    json: bool,
) -> Result<(), Failure> {
    let bytes = input.read()?;
    let inspection = PexFile::inspect_bytes(&bytes).map_err(|e| Failure::invalid(e.to_string()))?;
    row.note_input(&inspection);
    let file = &inspection.file;
    if let Some(filter) = selection {
        let objects = filter.objects(file);
        let members = filter.members(file);
        if filter.object.is_some() && objects.is_empty() {
            return Err(Failure::invalid("no matching object"));
        }
        if filter.member.is_some() && members.as_ref().is_none_or(Vec::is_empty) {
            return Err(Failure::invalid("no matching member"));
        }
        if let Some(state) = filter.state.as_ref()
            && !objects.iter().any(|&i| {
                file.objects[i].states.iter().any(|s| {
                    file.resolve_string(s.name)
                        .is_some_and(|name| name.eq_ignore_ascii_case(state))
                })
            })
        {
            return Err(Failure::invalid(format!("no matching state {state:?}")));
        }
        let dump = view::dump(
            &inspection,
            &bytes,
            &objects,
            members.as_deref(),
            tables || members.is_none(),
        );
        if json {
            row.result =
                serde_json::to_value(&dump).map_err(|e| Failure::invalid(e.to_string()))?;
        } else {
            print_dump(&mut row.text, &dump).expect("String writes are infallible");
        }
    } else {
        let info = view::summary(file, &bytes);
        if json {
            row.result =
                serde_json::to_value(&info).map_err(|e| Failure::invalid(e.to_string()))?;
        } else {
            print_summary(&mut row.text, &info).expect("String writes are infallible");
        }
    }
    Ok(())
}

fn print_summary(out: &mut String, info: &Summary<'_>) -> std::fmt::Result {
    let h = &info.header;
    writeln!(
        out,
        "  {} PEX {} (game {}, {:?} endian)  {} bytes  {} strings  {} debug entries{}",
        h.target,
        h.version,
        h.game_id,
        h.byte_order,
        info.bytes,
        info.string_count,
        info.debug_count,
        if info.complete { "" } else { "  INCOMPLETE" }
    )?;
    writeln!(
        out,
        "  source {:?}  compiled {}  user {:?}  host {:?}",
        h.source, h.compiled, h.user, h.computer
    )?;
    if let Some(t) = h.modified {
        writeln!(out, "  modified {t}")?;
    }
    writeln!(out, "  BLAKE3 {}", info.blake3)?;
    for flag in &info.user_flags {
        writeln!(out, "  flag {} bit {}", flag.name.escape_debug(), flag.bit)?;
    }
    for object in &info.objects {
        write!(
            out,
            "  object #{} {}",
            object.index,
            object.name.escape_debug()
        )?;
        if !object.parent.is_empty() {
            write!(out, " extends {}", object.parent.escape_debug())?;
        }
        writeln!(
            out,
            " flags=0x{:08X} auto={:?} doc={:?}",
            object.flags, object.auto_state, object.doc
        )?;
        writeln!(
            out,
            "    {} variables, {} properties, {} accessors",
            object.variables, object.properties, object.accessors
        )?;
        for state in &object.states {
            writeln!(
                out,
                "    state {:?}  {} functions",
                state.name, state.functions
            )?;
        }
    }
    Ok(())
}

fn print_dump(out: &mut String, dump: &Dump<'_>) -> std::fmt::Result {
    print_summary(out, &dump.summary)?;
    if let Some(tables) = &dump.tables {
        if !tables.layout.is_empty()
            && let Ok(layout) = serde_json::to_string(&tables.layout)
        {
            writeln!(out, "  layout {layout}")?;
        }
        for (i, s) in tables.strings.iter().enumerate() {
            writeln!(out, "  string #{i} {s:?}")?;
        }
        for (index, d) in tables.debug.iter().enumerate() {
            writeln!(
                out,
                "  debug #{index} {:?} state={:?} member={:?} kind={} lines={:?}",
                d.object, d.state, d.name, d.kind, d.lines
            )?;
        }
    }
    for script in &dump.declarations {
        writeln!(
            out,
            "  declarations #{} {}",
            script.index,
            script.object.escape_debug()
        )?;
        for v in &script.variables {
            write!(
                out,
                "    variable {} {} = ",
                v.ty.escape_debug(),
                v.name.escape_debug()
            )?;
            write_operand(out, &v.initial)?;
            writeln!(out, " flags=0x{:08X}", v.flags)?;
        }
        for p in &script.properties {
            write!(
                out,
                "    property {} {} flags=0x{:08X} readable={} writable={} auto={}",
                p.ty.escape_debug(),
                p.name.escape_debug(),
                p.flags,
                p.readable,
                p.writable,
                p.auto
            )?;
            if let Some(name) = p.backing {
                write!(out, " backing={name:?}")?;
            }
            writeln!(out, " doc={:?}", p.doc)?;
        }
    }
    for f in &dump.functions {
        print_function(out, f)?;
    }
    Ok(())
}

fn print_function(out: &mut String, f: &Function<'_>) -> std::fmt::Result {
    write!(
        out,
        "  {} #{} {} {}.{}(",
        f.kind,
        f.ordinal,
        f.returns.escape_debug(),
        f.object.escape_debug(),
        f.member.escape_debug()
    )?;
    for (i, arg) in f.parameters.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write!(out, "{} {}", arg.ty.escape_debug(), arg.name.escape_debug())?;
    }
    write!(out, ") flags=0x{:08X}", f.flags)?;
    if f.global {
        out.push_str(" Global");
    }
    if f.native {
        out.push_str(" Native");
    }
    if let Some(debug) = f.debug {
        write!(out, " debug=#{debug}")?;
    }
    writeln!(out, " doc={:?}", f.doc)?;
    for local in &f.locals {
        writeln!(
            out,
            "    local {} {}",
            local.ty.escape_debug(),
            local.name.escape_debug()
        )?;
    }
    for op in &f.instructions {
        if let Some(label) = &op.label {
            writeln!(out, "    {label}:")?;
        }
        write!(out, "    [{:04}]", op.index)?;
        if let Some(pos) = op.offset {
            write!(out, " @0x{pos:08X}")?;
        }
        write!(out, "  {:<17}", op.opcode)?;
        for arg in &op.arguments {
            out.push(' ');
            write_operand(out, arg)?;
        }
        if !op.variadic.is_empty() {
            out.push_str("  (");
            for (i, arg) in op.variadic.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_operand(out, arg)?;
            }
            out.push(')');
        }
        if let Some(target) = op.target {
            write!(out, " -> L{target:04}")?;
        }
        if let Some(line) = op.line {
            write!(out, "  line {line}")?;
        }
        out.push('\n');
    }
    if let Some(exit) = &f.exit_label {
        writeln!(out, "    {exit}:")?;
    }
    Ok(())
}

fn write_operand(out: &mut String, v: &Operand<'_>) -> std::fmt::Result {
    match v {
        Operand::None => write!(out, "None"),
        Operand::Identifier { id, value } => write!(out, "{}[#{id}]", value.escape_debug()),
        Operand::String { id, value } => write!(out, "{value:?}[#{id}]"),
        Operand::Float { value, bits } => write!(out, "{value:?}[0x{bits:08X}]"),
        Operand::Integer { value } => write!(out, "{value}"),
        Operand::Bool { value } => write!(out, "{value}"),
    }
}
