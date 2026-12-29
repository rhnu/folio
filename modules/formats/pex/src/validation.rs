use std::collections::HashMap;

use super::{
    PexDebugFunctionInfo, PexDebugFunctionType, PexDebugInfo, PexFile, PexFunction, PexInstruction,
    PexObject, PexOpcode, PexProperty, PexState, PexStringId, PexValue, PexVariable, PexWriteError,
};

/// Keep one length per object, paired with the same immutable input throughout encoding.
pub(crate) fn validate_for_write(
    file: &PexFile,
) -> Result<impl Iterator<Item = (&PexObject, u32)>, PexWriteError> {
    let mut lengths = Vec::new();
    validate_structure(file, |length| lengths.push(length))?;
    if let Some((function, issue)) = file.debug_warnings().next() {
        return Err(match issue {
            PexDebugIssue::UnresolvedFunction => PexWriteError::InvalidDebugFunctionReference {
                object_name: function.object_name,
                state_name: function.state_name,
                function_name: function.function_name,
                function_type: function.function_type,
            },
            PexDebugIssue::LineMapLengthMismatch { instruction_count } => {
                PexWriteError::DebugLineMapLengthMismatch {
                    function_name: function.function_name,
                    expected: instruction_count,
                    actual: function.instruction_line_map.len(),
                }
            },
        });
    }
    Ok(file.objects.iter().zip(lengths))
}

/// Binary constraints shared by external files and generated output.
/// Readers have already consumed each body and need no table of output lengths.
pub(crate) fn validate_structure(
    file: &PexFile,
    record_length: impl FnMut(u32),
) -> Result<(), PexWriteError> {
    validate_file(file, None, record_length)
}

/// Retain existing wire details but still verify every count, reference, storage
/// choice and branch. Debug associations are not executable data.
pub(crate) fn preserving_lengths(file: &PexFile) -> Result<Vec<u32>, PexWriteError> {
    let mut lengths = Vec::with_capacity(file.objects.len());
    file.layout.check(file.objects.len(), file.strings.len())?;
    validate_file(file, Some(&file.layout), |size| lengths.push(size))?;
    Ok(lengths)
}

fn validate_file(
    file: &PexFile,
    layout: Option<&super::PexLayout>,
    mut record_length: impl FnMut(u32),
) -> Result<(), PexWriteError> {
    if !file.is_complete() {
        return Err(PexWriteError::LayoutConflict(
            "incomplete input cannot be written",
        ));
    }
    if !file
        .header
        .target
        .supports_pex_version(file.header.pex_version)
    {
        return Err(PexWriteError::UnsupportedVersion {
            major: file.header.pex_version.major(),
            minor: file.header.pex_version.minor(),
        });
    }

    let check_text = |slot, what, text: &str| {
        if let Some(layout) = layout {
            let bytes = layout.encoded_text(slot, text);
            u16::try_from(bytes.len()).map_err(|_| PexWriteError::StringTooLong {
                what,
                len: bytes.len(),
            })
        } else {
            counted_string_len(what, text)
        }
    };
    check_text(0, "source file name", &file.header.source_file_name)?;
    check_text(1, "user name", &file.header.user_name)?;
    check_text(2, "computer name", &file.header.computer_name)?;
    ensure_u16("string table", file.strings.len())?;
    for (index, string) in file.strings.iter().enumerate() {
        check_text(index + 3, "string table entry", string)?;
    }

    let string_table_len = file.strings.len();
    ensure_u16("user flag table", file.user_flags.len())?;
    for user_flag in &file.user_flags {
        validate_string_id(user_flag.name, string_table_len)?;
        if user_flag.bit_index >= 32 && layout.is_none() {
            return Err(PexWriteError::InvalidUserFlagBit {
                bit_index: user_flag.bit_index,
            });
        }
    }

    ensure_u16("object table", file.objects.len())?;
    for object in &file.objects {
        record_length(validate_object(object, &file.strings, layout.is_some())?);
    }
    if let Some(debug_info) = &file.debug_info {
        validate_debug_structure(debug_info, string_table_len)?;
    }

    Ok(())
}

pub(super) fn counted_string_len(what: &'static str, text: &str) -> Result<u16, PexWriteError> {
    u16::try_from(text.len()).map_err(|_overflow| PexWriteError::StringTooLong {
        what,
        len: text.len(),
    })
}

fn validate_string_id(id: PexStringId, table_len: usize) -> Result<(), PexWriteError> {
    if usize::from(id.index()) >= table_len {
        return Err(PexWriteError::StringIdOutOfRange { id, table_len });
    }
    Ok(())
}

fn validate_debug_structure(
    debug_info: &PexDebugInfo,
    string_table_len: usize,
) -> Result<(), PexWriteError> {
    ensure_u16("debug function table", debug_info.functions.len())?;
    for function in &debug_info.functions {
        validate_string_id(function.object_name, string_table_len)?;
        validate_string_id(function.state_name, string_table_len)?;
        validate_string_id(function.function_name, string_table_len)?;
        ensure_u16("debug line map", function.instruction_line_map.len())?;
    }
    Ok(())
}

/// A source mapping that can be inspected but cannot be emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PexDebugIssue {
    /// The recorded names and function type do not identify exactly one body.
    UnresolvedFunction,
    LineMapLengthMismatch {
        instruction_count: usize,
    },
}

type DebugKey<'a> = (&'a str, &'a str, &'a str, PexDebugFunctionType);

impl PexFile {
    /// Check an accessor's signature separately from its instructions and debug info.
    /// # Errors
    /// Reports inconsistent property storage or accessor declarations.
    pub fn check_property_contract(&self, property: &PexProperty) -> Result<(), PexWriteError> {
        if property.is_auto && property.is_readable && !property.is_writable {
            return validate_property_storage(property);
        }
        validate_property_model(property, &self.strings)
    }

    /// Check the recorded state only. CK can lose state names, and several
    /// implementations of a function may have the same instruction count.
    pub fn debug_warnings(&self) -> impl Iterator<Item = (&PexDebugFunctionInfo, PexDebugIssue)> {
        let functions = self
            .debug_info
            .as_ref()
            .map_or(&[][..], |info| info.functions.as_slice());
        let targets = if functions.is_empty() {
            HashMap::new()
        } else {
            self.debug_targets()
        };
        functions.iter().filter_map(move |function| {
            let Some(&Some(instruction_count)) =
                self.debug_key(function).and_then(|key| targets.get(&key))
            else {
                return Some((function, PexDebugIssue::UnresolvedFunction));
            };
            // Generated state helpers may have no source locations.
            let lines = function.instruction_line_map.len();
            (lines != 0 && lines != instruction_count).then_some((
                function,
                PexDebugIssue::LineMapLengthMismatch { instruction_count },
            ))
        })
    }

    fn debug_key(&self, function: &PexDebugFunctionInfo) -> Option<DebugKey<'_>> {
        Some((
            self.resolve_string(function.object_name)?,
            self.resolve_string(function.state_name)?,
            self.resolve_string(function.function_name)?,
            function.function_type,
        ))
    }

    /// PEX can store identical text at different string IDs. A second body with
    /// the same key makes the mapping ambiguous even when the line counts agree.
    fn debug_targets(&self) -> HashMap<DebugKey<'_>, Option<usize>> {
        use PexDebugFunctionType::{Getter, Normal, Setter};

        let mut targets = HashMap::new();
        let mut add = |key, function: &PexFunction| {
            targets
                .entry(key)
                .and_modify(|count| *count = None)
                .or_insert(Some(function.instructions.len()));
        };
        for object in &self.objects {
            let Some(owner) = self.resolve_string(object.name) else {
                continue;
            };
            for state in &object.states {
                let Some(state_name) = self.resolve_string(state.name) else {
                    continue;
                };
                for function in &state.functions {
                    if let Some(name) = self.resolve_string(function.name) {
                        add((owner, state_name, name, Normal), function);
                    }
                }
            }
            for property in &object.properties {
                let Some(name) = self.resolve_string(property.name) else {
                    continue;
                };
                if let Some(getter) = &property.read_function {
                    add((owner, "", name, Getter), getter);
                }
                if let Some(setter) = &property.write_function {
                    add((owner, "", name, Setter), setter);
                }
            }
        }
        targets
    }
}

/// Count each field while checking it. The body excludes the object name and size word.
fn validate_object(
    object: &PexObject,
    strings: &[String],
    preserving: bool,
) -> Result<u32, PexWriteError> {
    let string_table_len = strings.len();
    validate_string_id(object.name, string_table_len)?;
    validate_string_id(object.parent_class_name, string_table_len)?;
    validate_string_id(object.documentation_string, string_table_len)?;
    validate_string_id(object.auto_state_name, string_table_len)?;

    // Parent, documentation, user flags, auto state, and three table counts.
    let mut len = 2 + 2 + 4 + 2 + 3 * 2;
    ensure_u16("object variable table", object.variables.len())?;
    for variable in &object.variables {
        len = add_len(len, validate_variable(variable, string_table_len)?)?;
    }
    ensure_u16("property table", object.properties.len())?;
    for property in &object.properties {
        len = add_len(len, validate_property(property, strings, preserving)?)?;
    }
    ensure_u16("state table", object.states.len())?;
    for state in &object.states {
        len = add_len(len, validate_state(state, string_table_len)?)?;
    }
    u32::try_from(len).map_err(|_overflow| PexWriteError::ObjectTooLarge { len })
}

fn validate_variable(
    variable: &PexVariable,
    string_table_len: usize,
) -> Result<usize, PexWriteError> {
    validate_string_id(variable.name, string_table_len)?;
    validate_string_id(variable.type_name, string_table_len)?;
    Ok(2 + 2 + 4 + validate_value(variable.default_value, string_table_len)?)
}

fn validate_property(
    property: &PexProperty,
    strings: &[String],
    preserving: bool,
) -> Result<usize, PexWriteError> {
    let string_table_len = strings.len();
    validate_string_id(property.name, string_table_len)?;
    validate_string_id(property.type_name, string_table_len)?;
    validate_string_id(property.documentation_string, string_table_len)?;
    let mut len = 2 + 2 + 2 + 4 + 1;
    if let Some(auto_var) = property.auto_var {
        validate_string_id(auto_var, string_table_len)?;
        len += 2;
    }
    if let Some(function) = &property.read_function {
        len = add_len(len, validate_function(function, string_table_len)?)?;
    }
    if let Some(function) = &property.write_function {
        len = add_len(len, validate_function(function, string_table_len)?)?;
    }
    if preserving {
        validate_property_storage(property)?;
    } else {
        validate_property_model(property, strings)?;
    }
    Ok(len)
}

fn validate_property_model(
    property: &PexProperty,
    strings: &[String],
) -> Result<(), PexWriteError> {
    validate_property_storage(property)?;
    if property.is_auto && (!property.is_readable || !property.is_writable) {
        return Err(PexWriteError::InvalidPropertyModel {
            property: property.name,
            reason: "auto properties must be readable and writable",
        });
    }
    if !property.is_auto && !property.is_readable && !property.is_writable {
        return Err(PexWriteError::InvalidPropertyModel {
            property: property.name,
            reason: "non-auto properties must expose at least one accessor",
        });
    }
    if let Some(function) = &property.read_function {
        validate_getter_signature(property, function, strings)?;
    }
    if let Some(function) = &property.write_function {
        validate_setter_signature(property, function, strings)?;
    }
    Ok(())
}

fn validate_property_storage(property: &PexProperty) -> Result<(), PexWriteError> {
    if property.is_auto {
        if property.auto_var.is_none() {
            return Err(PexWriteError::AutoPropertyMissingAutoVar);
        }
        if property.read_function.is_some() || property.write_function.is_some() {
            return Err(PexWriteError::InvalidPropertyModel {
                property: property.name,
                reason: "auto properties cannot carry accessor functions",
            });
        }
        return Ok(());
    }

    if property.auto_var.is_some() {
        return Err(PexWriteError::InvalidPropertyModel {
            property: property.name,
            reason: "non-auto properties cannot carry an auto backing variable",
        });
    }
    if property.is_readable && property.read_function.is_none() {
        return Err(PexWriteError::ReadablePropertyMissingGetter);
    }
    if !property.is_readable && property.read_function.is_some() {
        return Err(PexWriteError::InvalidPropertyModel {
            property: property.name,
            reason: "unreadable properties cannot carry a getter function",
        });
    }
    if property.is_writable && property.write_function.is_none() {
        return Err(PexWriteError::WritablePropertyMissingSetter);
    }
    if !property.is_writable && property.write_function.is_some() {
        return Err(PexWriteError::InvalidPropertyModel {
            property: property.name,
            reason: "unwritable properties cannot carry a setter function",
        });
    }
    Ok(())
}

fn validate_getter_signature(
    property: &PexProperty,
    function: &PexFunction,
    strings: &[String],
) -> Result<(), PexWriteError> {
    if !same_type_name(strings, function.return_type_name, property.type_name) {
        return Err(PexWriteError::InvalidAccessorSignature {
            property: property.name,
            accessor: "getter",
            reason: "return type must match property type",
        });
    }
    if !function.parameters.is_empty() {
        return Err(PexWriteError::InvalidAccessorSignature {
            property: property.name,
            accessor: "getter",
            reason: "getter must not have parameters",
        });
    }
    Ok(())
}

fn validate_setter_signature(
    property: &PexProperty,
    function: &PexFunction,
    strings: &[String],
) -> Result<(), PexWriteError> {
    if !strings
        .get(usize::from(function.return_type_name.index()))
        .is_some_and(|name| name.eq_ignore_ascii_case("None"))
    {
        return Err(PexWriteError::InvalidAccessorSignature {
            property: property.name,
            accessor: "setter",
            reason: "setter must return None",
        });
    }
    if function.parameters.len() != 1 {
        return Err(PexWriteError::InvalidAccessorSignature {
            property: property.name,
            accessor: "setter",
            reason: "setter must have exactly one parameter",
        });
    }
    if !same_type_name(
        strings,
        function.parameters[0].type_name,
        property.type_name,
    ) {
        return Err(PexWriteError::InvalidAccessorSignature {
            property: property.name,
            accessor: "setter",
            reason: "setter parameter type must match property type",
        });
    }
    Ok(())
}

fn same_type_name(strings: &[String], left: PexStringId, right: PexStringId) -> bool {
    strings
        .get(usize::from(left.index()))
        .zip(strings.get(usize::from(right.index())))
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

fn validate_state(state: &PexState, string_table_len: usize) -> Result<usize, PexWriteError> {
    validate_string_id(state.name, string_table_len)?;
    ensure_u16("function table", state.functions.len())?;
    // Only state entries prefix a function body with its name.
    let mut len = 2 + 2 + 2 * state.functions.len();
    for function in &state.functions {
        len = add_len(len, validate_function(function, string_table_len)?)?;
    }
    Ok(len)
}

fn validate_function(
    function: &PexFunction,
    string_table_len: usize,
) -> Result<usize, PexWriteError> {
    validate_string_id(function.name, string_table_len)?;
    validate_string_id(function.return_type_name, string_table_len)?;
    validate_string_id(function.documentation_string, string_table_len)?;
    ensure_u16("parameter table", function.parameters.len())?;
    for parameter in &function.parameters {
        validate_string_id(parameter.name, string_table_len)?;
        validate_string_id(parameter.type_name, string_table_len)?;
    }
    ensure_u16("local table", function.locals.len())?;
    for local in &function.locals {
        validate_string_id(local.name, string_table_len)?;
        validate_string_id(local.type_name, string_table_len)?;
    }
    let count = ensure_u16("instruction table", function.instructions.len())?;
    // Return type, documentation, flags, three counts, and the two fixed-width tables.
    let mut len = 2 + 2 + 4 + 1 + 3 * 2 + 4 * (function.parameters.len() + function.locals.len());
    for (index, instruction) in (0..count).zip(&function.instructions) {
        len = add_len(len, validate_instruction(instruction, string_table_len)?)?;
        validate_jump(instruction, function.name, index, count)?;
    }
    Ok(len)
}

/// Branches count instructions from the jump itself and may land at the exit
/// immediately after the final instruction. Widen before adding an external i32.
pub(crate) fn validate_jump(
    instruction: &PexInstruction,
    function: PexStringId,
    index: u16,
    count: u16,
) -> Result<(), PexWriteError> {
    let opcode = instruction.opcode;
    if !matches!(opcode, PexOpcode::Jmp | PexOpcode::JmpT | PexOpcode::JmpF) {
        return Ok(());
    }
    let Some(&PexValue::Integer(offset)) = instruction.arguments.last() else {
        return Err(PexWriteError::InvalidJumpOffset {
            opcode,
            function,
            instruction: index,
        });
    };
    let target = i64::from(index) + i64::from(offset);
    if !(0..=i64::from(count)).contains(&target) {
        return Err(PexWriteError::JumpTargetOutOfRange {
            opcode,
            function,
            instruction: index,
            offset,
            instruction_count: count,
        });
    }
    Ok(())
}

fn validate_instruction(
    instruction: &PexInstruction,
    string_table_len: usize,
) -> Result<usize, PexWriteError> {
    let expected = instruction.opcode.fixed_arg_count();
    let actual = instruction.arguments.len();
    if actual != expected {
        return Err(PexWriteError::InvalidInstructionArity {
            opcode: instruction.opcode,
            expected,
            actual,
        });
    }

    let mut len = 1; // Opcode.
    if instruction.opcode.has_variadic_arguments() {
        variadic_count(instruction.variadic_arguments.len())?;
        len += 1 + 4; // Tagged integer count, including for a call with no extra arguments.
    } else if !instruction.variadic_arguments.is_empty() {
        return Err(PexWriteError::UnexpectedVariadicArguments {
            opcode: instruction.opcode,
        });
    }
    for &argument in instruction
        .arguments
        .iter()
        .chain(&instruction.variadic_arguments)
    {
        len = add_len(len, validate_value(argument, string_table_len)?)?;
    }
    Ok(len)
}

pub(super) fn variadic_count(len: usize) -> Result<i32, PexWriteError> {
    i32::try_from(len).map_err(|_overflow| PexWriteError::VariadicArgumentCountTooLarge { len })
}

fn validate_value(value: PexValue, string_table_len: usize) -> Result<usize, PexWriteError> {
    match value {
        PexValue::None => Ok(1),
        PexValue::Identifier(id) | PexValue::String(id) => {
            validate_string_id(id, string_table_len)?;
            Ok(3)
        },
        PexValue::Integer(_) | PexValue::Float(_) => Ok(5),
        PexValue::Bool(_) => Ok(2),
    }
}

fn add_len(lhs: usize, rhs: usize) -> Result<usize, PexWriteError> {
    lhs.checked_add(rhs)
        .ok_or(PexWriteError::ObjectTooLarge { len: usize::MAX })
}

pub(crate) fn escape_dump_text(text: &str) -> String {
    text.chars().fold(String::new(), |mut escaped, ch| {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ => escaped.push(ch),
        }
        escaped
    })
}

pub(crate) fn ensure_u16(what: &'static str, len: usize) -> Result<u16, PexWriteError> {
    u16::try_from(len).map_err(|_cause| PexWriteError::CountTooLarge { what, len })
}

#[cfg(test)]
mod tests;
