//! Resolved, read-only views for complete and partially decoded scripts.
//! An instruction's physical index, byte offset and source line are distinct.
use std::collections::HashSet;

use folio_format_pex::{
    PexFile, PexInspection, PexLayout, PexMemberId, PexMemberKind, PexStringId, PexValue,
};
use serde::Serialize;

use crate::lines::debug_slots;

#[cfg(test)]
mod tests;

#[derive(Debug, Serialize)]
pub struct Header<'a> {
    pub target: &'static str,
    pub game_id: u16,
    pub version: String,
    pub byte_order: folio_format_pex::Endianness,
    pub compiled: u64,
    pub source: &'a str,
    pub user: &'a str,
    pub computer: &'a str,
    pub modified: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct Summary<'a> {
    pub header: Header<'a>,
    pub bytes: usize,
    pub blake3: String,
    pub complete: bool,
    pub string_count: usize,
    pub debug_count: usize,
    pub user_flags: Vec<UserFlag<'a>>,
    pub objects: Vec<Script<'a>>,
}

#[derive(Debug, Serialize)]
pub struct UserFlag<'a> {
    pub name: &'a str,
    pub bit: u8,
}

#[derive(Debug, Serialize)]
pub struct Script<'a> {
    pub index: usize,
    pub name: &'a str,
    pub parent: &'a str,
    pub doc: &'a str,
    pub flags: u32,
    pub auto_state: &'a str,
    pub variables: usize,
    pub properties: usize,
    pub accessors: usize,
    pub states: Vec<State<'a>>,
}

#[derive(Debug, Serialize)]
pub struct State<'a> {
    pub name: &'a str,
    pub functions: usize,
}

fn text(file: &PexFile, id: PexStringId) -> &str {
    file.resolve_string(id).unwrap_or("<invalid string ID>")
}

/// Show all objects in physical order. A damaged reference cannot hide a valid object.
pub fn summary<'a>(file: &'a PexFile, bytes: &[u8]) -> Summary<'a> {
    let header = file.header();
    let version = header.pex_version();
    Summary {
        header: Header {
            target: file.target().id(),
            game_id: file.target().pex_game_id(),
            version: format!("{}.{}", version.major(), version.minor()),
            byte_order: file.layout.endianness(),
            compiled: header.compilation_time(),
            source: header.source_file_name(),
            user: header.user_name(),
            computer: header.computer_name(),
            modified: file.debug_info.as_ref().map(|d| d.modification_time),
        },
        complete: file.is_complete(),
        bytes: bytes.len(),
        blake3: blake3::hash(bytes).to_hex().to_string(),
        string_count: file.string_table().len(),
        debug_count: file.debug_info.as_ref().map_or(0, |d| d.functions.len()),
        user_flags: file
            .user_flags
            .iter()
            .map(|f| UserFlag {
                name: text(file, f.name),
                bit: f.bit_index,
            })
            .collect(),
        objects: file
            .objects
            .iter()
            .enumerate()
            .map(|(index, o)| Script {
                index,
                name: text(file, o.name),
                parent: text(file, o.parent_class_name),
                doc: text(file, o.documentation_string),
                flags: o.user_flags,
                auto_state: text(file, o.auto_state_name),
                variables: o.variables.len(),
                properties: o.properties.len(),
                accessors: o
                    .properties
                    .iter()
                    .map(|p| {
                        usize::from(p.read_function.is_some())
                            + usize::from(p.write_function.is_some())
                    })
                    .sum(),
                states: o
                    .states
                    .iter()
                    .map(|s| State {
                        name: text(file, s.name),
                        functions: s.functions.len(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

#[derive(Debug, Serialize)]
pub struct Dump<'a> {
    #[serde(flatten)]
    pub summary: Summary<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tables: Option<Tables<'a>>,
    pub declarations: Vec<Declarations<'a>>,
    pub functions: Vec<Function<'a>>,
}

#[derive(Debug, Serialize)]
pub struct Tables<'a> {
    pub strings: &'a [String],
    pub layout: &'a PexLayout,
    pub debug: Vec<DebugEntry<'a>>,
}

#[derive(Debug, Serialize)]
pub struct DebugEntry<'a> {
    pub object: &'a str,
    pub state: &'a str,
    pub name: &'a str,
    pub kind: u8,
    pub lines: &'a [u16],
}

#[derive(Debug, Serialize)]
pub struct Declarations<'a> {
    pub index: usize,
    pub object: &'a str,
    pub variables: Vec<Variable<'a>>,
    pub properties: Vec<Property<'a>>,
}

#[derive(Debug, Serialize)]
pub struct Variable<'a> {
    pub name: &'a str,
    pub ty: &'a str,
    pub flags: u32,
    pub initial: Operand<'a>,
}

#[derive(Debug, Serialize)]
pub struct Property<'a> {
    pub name: &'a str,
    pub ty: &'a str,
    pub flags: u32,
    pub doc: &'a str,
    pub readable: bool,
    pub writable: bool,
    pub auto: bool,
    pub backing: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct Slot<'a> {
    pub name: &'a str,
    pub ty: &'a str,
}

#[derive(Debug, Serialize)]
pub struct Function<'a> {
    pub ordinal: usize,
    pub object: &'a str,
    pub state: Option<&'a str>,
    pub member: String,
    pub kind: &'static str,
    pub flags: u32,
    pub global: bool,
    pub native: bool,
    pub doc: &'a str,
    pub returns: &'a str,
    pub parameters: Vec<Slot<'a>>,
    pub locals: Vec<Slot<'a>>,
    pub debug: Option<usize>,
    pub instructions: Vec<Instruction<'a>>,
    pub exit_label: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Instruction<'a> {
    pub index: usize,
    pub offset: Option<usize>,
    pub line: Option<u16>,
    pub opcode: &'static str,
    pub arguments: Vec<Operand<'a>>,
    pub variadic: Vec<Operand<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// Keep string IDs for exact editing and raw float bits for NaNs and signed zero.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Operand<'a> {
    None,
    Identifier { id: u16, value: &'a str },
    String { id: u16, value: &'a str },
    Integer { value: i32 },
    Float { value: f32, bits: u32 },
    Bool { value: bool },
}

fn operand(file: &PexFile, value: PexValue) -> Operand<'_> {
    match value {
        PexValue::None => Operand::None,
        PexValue::Identifier(id) => Operand::Identifier {
            id: id.index(),
            value: text(file, id),
        },
        PexValue::String(id) => Operand::String {
            id: id.index(),
            value: text(file, id),
        },
        PexValue::Integer(value) => Operand::Integer { value },
        PexValue::Float(value) => Operand::Float {
            value,
            bits: value.to_bits(),
        },
        PexValue::Bool(value) => Operand::Bool { value },
    }
}

fn tables(file: &PexFile) -> Tables<'_> {
    Tables {
        strings: file.string_table(),
        layout: &file.layout,
        debug: file
            .debug_info
            .iter()
            .flat_map(|d| &d.functions)
            .map(|f| DebugEntry {
                object: text(file, f.object_name),
                state: text(file, f.state_name),
                name: text(file, f.function_name),
                kind: f.function_type.as_byte(),
                lines: &f.instruction_line_map,
            })
            .collect(),
    }
}

/// Selection uses original object indices and body ordinals even when output is filtered.
pub fn dump<'a>(
    inspection: &'a PexInspection,
    bytes: &[u8],
    objects: &[usize],
    members: Option<&[PexMemberId]>,
    include_tables: bool,
) -> Dump<'a> {
    let file = &inspection.file;
    let mut info = summary(file, bytes);
    let visible = objects.iter().copied().collect::<HashSet<_>>();
    info.objects.retain(|o| visible.contains(&o.index));
    let declarations = info
        .objects
        .iter()
        .map(|script| {
            let o = &file.objects[script.index];
            Declarations {
                index: script.index,
                object: script.name,
                variables: o
                    .variables
                    .iter()
                    .map(|v| Variable {
                        name: text(file, v.name),
                        ty: text(file, v.type_name),
                        flags: v.user_flags,
                        initial: operand(file, v.default_value),
                    })
                    .collect(),
                properties: o
                    .properties
                    .iter()
                    .map(|p| Property {
                        name: text(file, p.name),
                        ty: text(file, p.type_name),
                        flags: p.user_flags,
                        doc: text(file, p.documentation_string),
                        readable: p.is_readable,
                        writable: p.is_writable,
                        auto: p.is_auto,
                        backing: p.auto_var.map(|id| text(file, id)),
                    })
                    .collect(),
            }
        })
        .collect();
    let debug = debug_slots(file);
    let selected = members.map(|ids| ids.iter().copied().collect::<HashSet<_>>());
    let functions = file
        .member_ids()
        .enumerate()
        .filter_map(|(ordinal, id)| {
            if !visible.contains(&id.object)
                || selected.as_ref().is_some_and(|set| !set.contains(&id))
            {
                return None;
            }
            describe_function(inspection, id, ordinal, debug.get(&id).copied())
        })
        .collect();
    Dump {
        summary: info,
        tables: include_tables.then(|| tables(file)),
        declarations,
        functions,
    }
}

fn describe_function(
    inspection: &PexInspection,
    id: PexMemberId,
    ordinal: usize,
    debug: Option<usize>,
) -> Option<Function<'_>> {
    let file = &inspection.file;
    let object = &file.objects[id.object];
    let f = file.function(id)?;
    let (state, kind) = match id.kind {
        PexMemberKind::State { state, .. } => {
            (Some(text(file, object.states[state].name)), "function")
        },
        PexMemberKind::Getter { .. } => (None, "getter"),
        PexMemberKind::Setter { .. } => (None, "setter"),
    };
    let offsets = inspection.instruction_offsets.get(ordinal);
    let lines = debug.and_then(|slot| file.debug_info.as_ref()?.functions.get(slot));
    let labels = f
        .instructions
        .iter()
        .enumerate()
        .filter_map(|(i, inst)| inst.branch_target(i))
        .collect::<HashSet<_>>();
    let label = |i| labels.contains(&i).then(|| format!("L{i:04}"));
    let args = |values: &[PexValue]| values.iter().map(|&v| operand(file, v)).collect();
    let slot = |name, ty| Slot {
        name: text(file, name),
        ty: text(file, ty),
    };
    Some(Function {
        ordinal,
        object: text(file, object.name),
        state,
        member: file
            .member_name(id)
            .unwrap_or_else(|| format!("<invalid member {ordinal}>")),
        kind,
        flags: f.user_flags,
        global: f.is_global,
        native: f.is_native,
        doc: text(file, f.documentation_string),
        returns: text(file, f.return_type_name),
        debug,
        parameters: f
            .parameters
            .iter()
            .map(|p| slot(p.name, p.type_name))
            .collect(),
        locals: f.locals.iter().map(|p| slot(p.name, p.type_name)).collect(),
        instructions: f
            .instructions
            .iter()
            .enumerate()
            .map(|(index, inst)| Instruction {
                index,
                offset: offsets.and_then(|v| v.get(index)).copied(),
                line: lines
                    .and_then(|e| e.instruction_line_map.get(index))
                    .copied(),
                opcode: inst.opcode.name(),
                arguments: args(&inst.arguments),
                variadic: args(&inst.variadic_arguments),
                target: inst.branch_target(index),
                label: label(index),
            })
            .collect(),
        exit_label: label(f.instructions.len()),
    })
}
