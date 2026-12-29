use super::{
    BinaryReader, PEX_MAGIC, PexDebugFunctionInfo, PexDebugFunctionType, PexDebugInfo, PexFile,
    PexFunction, PexHeader, PexInstruction, PexLocal, PexObject, PexOpcode, PexParameter,
    PexProperty, PexReadError, PexState, PexStringId, PexTarget, PexUserFlag, PexValue,
    PexVariable, PexVersion, validate_structure,
};

/// A nonfatal difference from the compiler's output, located in the input bytes.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PexNotice {
    pub offset: usize,
    pub code: &'static str,
    pub message: String,
}

/// Inspection preserves readable records around known-width errors and up to
/// the first uncertain boundary. Incomplete files cannot be serialized.
/// Instruction offsets use physical declaration order, including accessors.
#[derive(Debug, Clone)]
pub struct PexInspection {
    pub file: PexFile,
    pub warnings: Vec<PexNotice>,
    pub errors: Vec<PexReadError>,
    pub instruction_offsets: Vec<Vec<usize>>,
}

impl PexInspection {
    fn complete(self) -> Result<PexFile, PexReadError> {
        if let Some(error) = self.errors.into_iter().next() {
            return Err(error);
        }
        Ok(self.file)
    }
}

impl PexFile {
    /// Checked reader for generated artifacts. Debug associations are reported separately.
    /// # Errors
    /// Rejects unsupported headers and invalid references, encodings or layout.
    pub fn read_from_slice(bytes: &[u8]) -> Result<Self, PexReadError> {
        decode(bytes, false)?.complete()
    }

    /// Read a complete third-party PEX without requiring Folio's encoding conventions.
    /// # Errors
    /// Rejects incomplete records, unknown instructions and out-of-range references.
    pub fn read_external(bytes: &[u8]) -> Result<Self, PexReadError> {
        Self::inspect_bytes(bytes)?.complete()
    }

    /// Keep readable sections and exact instruction locations for inspection.
    /// On a damaged input, an unresolved string ID remains in its original
    /// position and the error contains its byte offset.
    /// # Errors
    /// Returns an error when the file header itself cannot be decoded.
    pub fn inspect_bytes(bytes: &[u8]) -> Result<PexInspection, PexReadError> {
        decode(bytes, true)
    }
}

fn decode(bytes: &[u8], external: bool) -> Result<PexInspection, PexReadError> {
    let _span = tracing::debug_span!("read_pex", bytes = bytes.len(), external).entered();
    let mut reader = BinaryReader::new(bytes, external);
    let magic = reader.read_magic()?;
    if magic != PEX_MAGIC {
        return Err(PexReadError::InvalidMagic { value: magic });
    }
    let major = reader.read_u8("major version")?;
    let minor = reader.read_u8("minor version")?;
    let pex_version = PexVersion::new(major, minor);
    let game_id = reader.read_u16("game id")?;
    let target =
        PexTarget::from_pex_game_id(game_id).ok_or(PexReadError::UnsupportedGame { game_id })?;
    if !target.supports_pex_version(pex_version) {
        return Err(PexReadError::UnsupportedVersion { major, minor });
    }
    if reader.endianness != target.endianness() {
        reader.layout.byte_order = Some(reader.endianness);
        reader.warn(
            0,
            "byte_order",
            format!("using {:?} endian Skyrim data", reader.endianness),
        );
    }
    let header = PexHeader::read(
        target,
        pex_version,
        reader.read_u64("compilation time")?,
        reader.read_counted_str("source file name")?,
        reader.read_counted_str("user name")?,
        reader.read_counted_str("computer name")?,
    );
    let mut file = PexFile::new(header);
    if let Err(error) = read_tables(&mut reader, &mut file) {
        reader.errors.push(error);
    }

    file.incomplete = !reader.errors.is_empty();
    file.layout = reader.layout;
    if !external && !file.incomplete {
        validate_structure(&file, |_| {}).map_err(|err| PexReadError::InvalidStructure {
            reason: err.to_string(),
        })?;
    }
    tracing::debug!(
        objects = file.objects.len(),
        strings = file.string_table().len(),
        warnings = reader.warnings.len(),
        errors = reader.errors.len(),
        "PEX read complete"
    );
    Ok(PexInspection {
        file,
        warnings: reader.warnings,
        errors: reader.errors,
        instruction_offsets: reader.instructions,
    })
}

fn read_tables(reader: &mut BinaryReader<'_>, file: &mut PexFile) -> Result<(), PexReadError> {
    let count = reader.read_u16("string table count")?;
    for index in 0..count {
        let text = reader.read_counted_str("string table entry")?;
        file.string_lookup
            .insert(text.clone(), PexStringId::new(index));
        file.strings.push(text);
    }
    let len = file.strings.len();
    let offset = reader.offset();
    let debug = reader.read_u8("debug info flag")?;
    if debug > 1 {
        if !reader.external {
            return Err(PexReadError::InvalidField {
                offset,
                what: "debug info flag",
                value: debug,
            });
        }
        reader.warn(
            offset,
            "debug_flag",
            format!("noncanonical debug info flag {debug}"),
        );
        reader.layout.debug_flag = Some(debug);
    }
    if debug != 0 {
        read_debug_info(reader, file)?;
    }
    for _ in 0..reader.read_u16("user flag table count")? {
        let name = reader.read_string_id(len, "user flag name")?;
        let bit_index = reader.read_u8("user flag bit index")?;
        if bit_index >= 32 && reader.external {
            reader.warn(
                reader.offset() - 1,
                "user_flag_bit",
                format!("bit {bit_index} is outside the user flag mask"),
            );
        }
        file.user_flags.push(PexUserFlag { name, bit_index });
    }

    let count = reader.read_u16("object table count")?;
    for index in 0..count {
        let offset = reader.offset();
        // A damaged instruction must never consume the next object's header.
        // Use a bound only when the declared length and a unique independently
        // plausible next header agree. Never scan the payload for opcodes.
        let end = if reader.external && index + 1 < count {
            next_object(reader, offset, &file.strings)
        } else {
            None
        };
        let bytes = reader.bytes;
        if let Some(end) = end {
            reader.bytes = &bytes[..end];
        }
        let result = read_object(reader, file);
        reader.bytes = bytes;
        if let Err(error) = result {
            let Some(end) = end else {
                return Err(error);
            };
            reader.warn(
                offset,
                "skipped_object",
                format!("unreadable data up to offset {end} in object {index}"),
            );
            reader.errors.push(error);
            reader.offset = end;
        }
    }
    if reader.remaining() != 0 {
        let offset = reader.offset();
        if !reader.external {
            return Err(PexReadError::TrailingBytes {
                offset,
                len: reader.bytes.len(),
            });
        }
        reader.warn(
            offset,
            "trailing_bytes",
            format!(
                "preserving {} bytes after the final object",
                reader.remaining()
            ),
        );
        reader
            .layout
            .trailing
            .extend_from_slice(&reader.bytes[offset..]);
    }
    Ok(())
}

/// Some Skyrim tools count the size word too or swap only this field.
fn body_lengths(length: u32) -> impl Iterator<Item = usize> {
    [length, length.swap_bytes()]
        .into_iter()
        .flat_map(|value| [Some(value), value.checked_sub(4)])
        .flatten()
        .filter(|&size| size >= 16)
        .map(|size| size as usize)
}

fn next_object(reader: &BinaryReader<'_>, offset: usize, strings: &[String]) -> Option<usize> {
    let body = offset.checked_add(6)?;
    let stored: [u8; 4] = reader.bytes.get(offset + 2..body)?.try_into().ok()?;
    let length = match reader.endianness {
        super::Endianness::Big => u32::from_be_bytes(stored),
        super::Endianness::Little => u32::from_le_bytes(stored),
    };
    let mut candidate = None;
    for start in body_lengths(length).filter_map(|len| body.checked_add(len)) {
        let Some(bytes) = reader.bytes.get(start..) else {
            continue;
        };
        let mut next = BinaryReader::new(bytes, false);
        next.endianness = reader.endianness;
        if plausible_header(&mut next, strings).is_ok_and(|valid| valid) {
            if candidate.is_some_and(|other| other != start) {
                return None;
            }
            candidate = Some(start);
        }
    }
    candidate
}

fn plausible_header(next: &mut BinaryReader<'_>, strings: &[String]) -> Result<bool, PexReadError> {
    let name = next.read_string_id(strings.len(), "object name")?;
    if strings[usize::from(name.index())].is_empty() {
        return Ok(false);
    }
    let length = next.read_u32("object length")?;
    let available = next.remaining();
    next.read_string_id(strings.len(), "parent")?;
    next.read_string_id(strings.len(), "documentation")?;
    next.read_u32("flags")?;
    next.read_string_id(strings.len(), "auto state")?;
    // Each variable has two IDs, a mask, and at least the value tag.
    let minimum = 16 + 9 * usize::from(next.read_u16("variable count")?);
    Ok(body_lengths(length).any(|size| (minimum..=available).contains(&size)))
}

fn read_debug_info(reader: &mut BinaryReader<'_>, file: &mut PexFile) -> Result<(), PexReadError> {
    let string_table_len = file.strings.len();
    let modification_time = reader.read_u64("debug modification time")?;
    let count = usize::from(reader.read_u16("debug function count")?);
    let debug = file.debug_info.insert(PexDebugInfo {
        modification_time,
        functions: Vec::with_capacity(count.min(reader.remaining() / 9)),
    });
    for _ in 0..count {
        let object_name = reader.read_string_id(string_table_len, "debug object name")?;
        let state_name = reader.read_string_id(string_table_len, "debug state name")?;
        let function_name = reader.read_string_id(string_table_len, "debug function name")?;
        let function_type_offset = reader.offset();
        let tag = reader.read_u8("debug function type")?;
        let function_type = PexDebugFunctionType::from_byte(tag);
        if tag > 2 {
            if !reader.external {
                return Err(PexReadError::InvalidDebugFunctionType {
                    offset: function_type_offset,
                    tag,
                });
            }
            reader.warn(
                function_type_offset,
                "debug_kind",
                format!("unknown debug record type {tag}"),
            );
        }
        let line_count = usize::from(reader.read_u16("debug line map count")?);
        let mut instruction_line_map = Vec::with_capacity(line_count.min(reader.remaining() / 2));
        for _ in 0..line_count {
            instruction_line_map.push(reader.read_u16("debug line")?);
        }
        debug.functions.push(PexDebugFunctionInfo {
            object_name,
            state_name,
            function_name,
            function_type,
            instruction_line_map,
        });
    }
    Ok(())
}

fn read_object(reader: &mut BinaryReader<'_>, file: &mut PexFile) -> Result<(), PexReadError> {
    use super::layout::ObjectLength;
    let index = file.objects.len();
    let string_table_len = file.strings.len();
    let offset = reader.offset();
    let name = reader.read_string_id(string_table_len, "object name")?;
    let stored = reader.read_u32("object body length")?;
    let body_start = reader.offset();
    let mut object = PexObject {
        name,
        parent_class_name: reader.read_string_id(string_table_len, "object parent class")?,
        documentation_string: reader.read_string_id(string_table_len, "object documentation")?,
        user_flags: reader.read_u32("object user flags")?,
        auto_state_name: reader.read_string_id(string_table_len, "object auto state")?,
        variables: Vec::new(),
        properties: Vec::new(),
        states: Vec::new(),
    };
    let result = read_members(reader, file, &mut object);
    file.objects.push(object);
    result?;
    let consumed = reader.offset() - body_start;
    let mismatch = || PexReadError::ObjectSizeMismatch {
        offset,
        expected_end: body_start.saturating_add(stored as usize),
        actual_end: reader.offset(),
    };
    let body = u32::try_from(consumed).map_err(|_| mismatch())?;
    if let Some(layout) = ObjectLength::classify(stored, body) {
        if layout != ObjectLength::Inclusive {
            if !reader.external {
                return Err(mismatch());
            }
            reader.warn(
                offset + 2,
                "object_size",
                format!("object {index} declares {stored} bytes; decoded {body}"),
            );
        }
        reader.layout.object_lengths.insert(index, layout);
    }
    Ok(())
}

fn read_members(
    reader: &mut BinaryReader<'_>,
    file: &PexFile,
    object: &mut PexObject,
) -> Result<(), PexReadError> {
    let len = file.strings.len();
    reader.slots.in_function = false;
    for _ in 0..reader.read_u16("variable count")? {
        object.variables.push(read_variable(reader, len)?);
    }
    for _ in 0..reader.read_u16("property count")? {
        let start = reader.offset();
        let property = read_property(reader, len)?;
        if reader.external
            && reader.body_error.is_none()
            && let Err(err) = file.check_property_contract(&property)
        {
            reader.warn(start, "property_contract", err.to_string());
        }
        object.properties.push(property);
        if let Some(err) = reader.body_error.take() {
            return Err(err);
        }
    }
    for _ in 0..reader.read_u16("state count")? {
        let name = reader.read_string_id(len, "state name")?;
        let count = reader.read_u16("state function count")?;
        let mut state = PexState {
            name,
            functions: Vec::new(),
        };
        for _ in 0..count {
            match read_function(reader, len, true, None) {
                Ok(f) => state.functions.push(f),
                Err(error) => {
                    object.states.push(state);
                    return Err(error);
                },
            }
            if let Some(error) = reader.body_error.take() {
                object.states.push(state);
                return Err(error);
            }
        }
        object.states.push(state);
    }
    Ok(())
}

fn read_variable(
    reader: &mut BinaryReader<'_>,
    string_table_len: usize,
) -> Result<PexVariable, PexReadError> {
    Ok(PexVariable {
        name: reader.read_string_id(string_table_len, "variable name")?,
        type_name: reader.read_string_id(string_table_len, "variable type")?,
        user_flags: reader.read_u32("variable user flags")?,
        default_value: read_value(reader, string_table_len)?,
    })
}

fn read_property(
    reader: &mut BinaryReader<'_>,
    string_table_len: usize,
) -> Result<PexProperty, PexReadError> {
    let name = reader.read_string_id(string_table_len, "property name")?;
    let type_name = reader.read_string_id(string_table_len, "property type")?;
    let documentation_string = reader.read_string_id(string_table_len, "property documentation")?;
    let user_flags = reader.read_u32("property user flags")?;
    let flags_offset = reader.offset();
    let flags = reader.read_u8("property flags")?;
    let slot = reader.slots.property;
    reader.slots.property += 1;
    if flags & !0x07 != 0 {
        if !reader.external {
            return Err(PexReadError::InvalidField {
                offset: flags_offset,
                what: "property flags",
                value: flags,
            });
        }
        reader.warn(
            flags_offset,
            "property_bits",
            format!("preserving unknown property flags 0x{flags:02x}"),
        );
        reader.layout.property_bits.insert(slot, flags & !0x07);
    }
    let is_readable = flags & 0x01 != 0;
    let is_writable = flags & 0x02 != 0;
    let is_auto = flags & 0x04 != 0;
    let (auto_var, read_function, write_function) = if is_auto {
        (
            Some(reader.read_string_id(string_table_len, "property auto variable")?),
            None,
            None,
        )
    } else {
        let getter = is_readable
            .then(|| read_function(reader, string_table_len, false, Some(name)))
            .transpose()?;
        let setter = if is_writable && reader.body_error.is_none() {
            match read_function(reader, string_table_len, false, Some(name)) {
                Ok(function) => Some(function),
                Err(error) if reader.external && getter.is_some() => {
                    // The getter's offsets are already recorded. Keep the
                    // getter itself even when the setter header is unreadable.
                    reader.body_error = Some(error);
                    None
                },
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        (None, getter, setter)
    };

    Ok(PexProperty {
        name,
        type_name,
        documentation_string,
        user_flags,
        is_readable,
        is_writable,
        is_auto,
        auto_var,
        read_function,
        write_function,
    })
}

fn read_function(
    reader: &mut BinaryReader<'_>,
    string_table_len: usize,
    has_name: bool,
    property_name: Option<PexStringId>,
) -> Result<PexFunction, PexReadError> {
    let name = if has_name {
        reader.read_string_id(string_table_len, "function name")?
    } else {
        property_name.unwrap_or(PexStringId::new(0))
    };
    let return_type_name = reader.read_string_id(string_table_len, "function return type")?;
    let documentation_string = reader.read_string_id(string_table_len, "function documentation")?;
    let user_flags = reader.read_u32("function user flags")?;
    let flags_offset = reader.offset();
    let flags = reader.read_u8("function flags")?;
    let slot = reader.slots.start_function();
    if flags & !0x03 != 0 {
        if !reader.external {
            return Err(PexReadError::InvalidField {
                offset: flags_offset,
                what: "function flags",
                value: flags,
            });
        }
        reader.warn(
            flags_offset,
            "function_bits",
            format!("preserving unknown function flags 0x{flags:02x}"),
        );
        reader.layout.function_bits.insert(slot, flags & !0x03);
    }
    let is_global = flags & 0x01 != 0;
    let is_native = flags & 0x02 != 0;
    let parameter_count = usize::from(reader.read_u16("parameter count")?);
    let mut parameters = Vec::with_capacity(parameter_count.min(reader.remaining() / 4));
    for _ in 0..parameter_count {
        parameters.push(PexParameter {
            name: reader.read_string_id(string_table_len, "parameter name")?,
            type_name: reader.read_string_id(string_table_len, "parameter type")?,
        });
    }
    let local_count = usize::from(reader.read_u16("local count")?);
    let mut locals = Vec::with_capacity(local_count.min(reader.remaining() / 4));
    for _ in 0..local_count {
        locals.push(PexLocal {
            name: reader.read_string_id(string_table_len, "local name")?,
            type_name: reader.read_string_id(string_table_len, "local type")?,
        });
    }
    let instruction_count = usize::from(reader.read_u16("instruction count")?);
    let mut instructions = Vec::with_capacity(instruction_count.min(reader.remaining()));
    let mut offsets = Vec::new();
    for index in 0..instruction_count {
        let offset = reader.offset();
        let instruction = match read_instruction(reader, string_table_len) {
            Ok(instruction) => instruction,
            Err(error) => {
                reader.body_error = Some(error);
                break;
            },
        };
        if reader.external {
            offsets.push(offset);
            if let Err(error) = super::validation::validate_jump(
                &instruction,
                name,
                index as u16,
                instruction_count as u16,
            ) {
                reader.warn(offset, "invalid_branch", error.to_string());
            }
        }
        instructions.push(instruction);
    }
    if reader.external {
        reader.instructions.push(offsets);
    }
    Ok(PexFunction {
        name,
        return_type_name,
        documentation_string,
        user_flags,
        is_global,
        is_native,
        parameters,
        locals,
        instructions,
    })
}

fn read_instruction(
    reader: &mut BinaryReader<'_>,
    string_table_len: usize,
) -> Result<PexInstruction, PexReadError> {
    let opcode_offset = reader.offset();
    let opcode_byte = reader.read_u8("instruction opcode")?;
    let opcode = PexOpcode::from_byte(opcode_byte).ok_or(PexReadError::UnknownOpcode {
        offset: opcode_offset,
        opcode: opcode_byte,
    })?;
    let mut arguments = Vec::with_capacity(opcode.fixed_arg_count());
    for _ in 0..opcode.fixed_arg_count() {
        arguments.push(read_value(reader, string_table_len)?);
    }
    let mut variadic_arguments = Vec::new();
    if opcode.has_variadic_arguments() {
        let count_offset = reader.offset();
        let count = read_value(reader, string_table_len)?;
        let PexValue::Integer(count) = count else {
            return Err(PexReadError::MalformedVariadicCount {
                offset: count_offset,
                opcode,
            });
        };
        let count =
            usize::try_from(count).map_err(|_cause| PexReadError::MalformedVariadicCount {
                offset: count_offset,
                opcode,
            })?;
        if count > reader.remaining() {
            return Err(PexReadError::MalformedVariadicCount {
                offset: count_offset,
                opcode,
            });
        }
        for _ in 0..count {
            variadic_arguments.push(read_value(reader, string_table_len)?);
        }
    }
    Ok(PexInstruction {
        opcode,
        arguments,
        variadic_arguments,
    })
}

fn read_value(
    reader: &mut BinaryReader<'_>,
    string_table_len: usize,
) -> Result<PexValue, PexReadError> {
    let tag_offset = reader.offset();
    match reader.read_u8("value type")? {
        0 => Ok(PexValue::None),
        1 => Ok(PexValue::Identifier(
            reader.read_string_id(string_table_len, "identifier value")?,
        )),
        2 => Ok(PexValue::String(
            reader.read_string_id(string_table_len, "string value")?,
        )),
        3 => Ok(PexValue::Integer(reader.read_i32("integer value")?)),
        4 => Ok(PexValue::Float(reader.read_f32("float value")?)),
        5 => {
            let offset = reader.offset();
            let (owner, index) = reader.slots.next_bool();
            match reader.read_u8("bool value")? {
                0 => Ok(PexValue::Bool(false)),
                1 => Ok(PexValue::Bool(true)),
                value if reader.external => {
                    reader
                        .layout
                        .bool_bytes
                        .entry(owner)
                        .or_default()
                        .insert(index, value);
                    reader.warn(
                        offset,
                        "boolean_encoding",
                        format!("preserving noncanonical boolean byte {value}"),
                    );
                    Ok(PexValue::Bool(true))
                },
                value => Err(PexReadError::InvalidField {
                    offset,
                    what: "bool",
                    value,
                }),
            }
        },
        tag => Err(PexReadError::UnknownValueType {
            offset: tag_offset,
            tag,
        }),
    }
}

#[cfg(test)]
mod tests;
