use super::{
    BinaryWriter, PEX_MAGIC, PexDebugInfo, PexFile, PexFunction, PexInstruction, PexObject,
    PexProperty, PexState, PexValue, PexVariable, PexWriteError, validate_for_write,
    validation::variadic_count,
};

impl PexFile {
    /// # Errors
    /// Returns an error when the model violates PEX layout, reference, or size constraints.
    pub fn write_to_vec(&self) -> Result<Vec<u8>, PexWriteError> {
        let _span = tracing::debug_span!(
            "write_pex",
            target = %self.header.target().id(),
            objects = self.objects.len(),
            strings = self.strings.len()
        )
        .entered();
        // The model stays borrowed until the last checked object length is consumed.
        self.encode(validate_for_write(self)?, &super::PexLayout::default())
    }

    /// Write an external file without normalizing lengths, strings, bits or debug associations.
    /// # Errors
    /// Rejects incomplete data, bad references, unsafe layout changes or invalid control flow.
    pub fn write_preserving(&self) -> Result<Vec<u8>, PexWriteError> {
        let lengths = super::validation::preserving_lengths(self)?;
        self.encode(self.objects.iter().zip(lengths), &self.layout)
    }

    fn encode<'a>(
        &'a self,
        objects: impl Iterator<Item = (&'a PexObject, u32)>,
        layout: &super::PexLayout,
    ) -> Result<Vec<u8>, PexWriteError> {
        let mut writer = BinaryWriter::new(layout.endianness(), layout);
        writer.write_u32(PEX_MAGIC);
        writer.write_u8(self.header.pex_version.major());
        writer.write_u8(self.header.pex_version.minor());
        writer.write_u16(self.header.target.pex_game_id());
        writer.write_u64(self.header.compilation_time);
        writer.write_counted_str("source file name", &self.header.source_file_name)?;
        writer.write_counted_str("user name", &self.header.user_name)?;
        writer.write_counted_str("computer name", &self.header.computer_name)?;

        writer.write_len_u16("string table", self.strings.len())?;
        for string in &self.strings {
            writer.write_counted_str("string table entry", string)?;
        }

        if let Some(debug_info) = &self.debug_info {
            writer.write_u8(layout.debug_flag.unwrap_or(1));
            write_debug_info(&mut writer, debug_info)?;
        } else {
            writer.write_u8(0);
        }

        writer.write_len_u16("user flag table", self.user_flags.len())?;
        for user_flag in &self.user_flags {
            writer.write_string_id(user_flag.name);
            writer.write_u8(user_flag.bit_index);
        }

        writer.write_len_u16("object table", self.objects.len())?;
        for (index, (object, mut length)) in objects.enumerate() {
            if let Some(size) = layout.object_lengths.get(&index) {
                length = size.encode(length)?;
            }
            write_object(&mut writer, object, length)?;
        }

        let mut bytes = writer.into_bytes();
        bytes.extend_from_slice(&layout.trailing);
        tracing::debug!(
            bytes = bytes.len(),
            objects = self.objects.len(),
            strings = self.strings.len(),
            "finished writing PEX"
        );
        Ok(bytes)
    }
}

fn write_debug_info(
    writer: &mut BinaryWriter,
    debug_info: &PexDebugInfo,
) -> Result<(), PexWriteError> {
    writer.write_u64(debug_info.modification_time);
    writer.write_len_u16("debug function table", debug_info.functions.len())?;
    for function in &debug_info.functions {
        writer.write_string_id(function.object_name);
        writer.write_string_id(function.state_name);
        writer.write_string_id(function.function_name);
        writer.write_u8(function.function_type.as_byte());
        writer.write_len_u16("debug line map", function.instruction_line_map.len())?;
        for line in &function.instruction_line_map {
            writer.write_u16(*line);
        }
    }
    Ok(())
}

fn write_object(
    writer: &mut BinaryWriter,
    object: &PexObject,
    body_len: u32,
) -> Result<(), PexWriteError> {
    writer.write_string_id(object.name);
    writer.write_u32(body_len);
    writer.write_string_id(object.parent_class_name);
    writer.write_string_id(object.documentation_string);
    writer.write_user_flags(object.user_flags);
    writer.write_string_id(object.auto_state_name);

    writer.write_len_u16("object variable table", object.variables.len())?;
    writer.slots.in_function = false;
    for variable in &object.variables {
        write_variable(writer, variable);
    }

    writer.write_len_u16("property table", object.properties.len())?;
    for property in &object.properties {
        write_property(writer, property)?;
    }

    writer.write_len_u16("state table", object.states.len())?;
    for state in &object.states {
        write_state(writer, state)?;
    }
    Ok(())
}

fn write_variable(writer: &mut BinaryWriter, variable: &PexVariable) {
    writer.write_string_id(variable.name);
    writer.write_string_id(variable.type_name);
    writer.write_user_flags(variable.user_flags);
    write_value(writer, variable.default_value);
}

fn write_property(writer: &mut BinaryWriter, property: &PexProperty) -> Result<(), PexWriteError> {
    writer.write_string_id(property.name);
    writer.write_string_id(property.type_name);
    writer.write_string_id(property.documentation_string);
    writer.write_user_flags(property.user_flags);

    let mut flags = 0u8;
    if property.is_readable {
        flags |= 0x01;
    }
    if property.is_writable {
        flags |= 0x02;
    }
    if property.is_auto {
        flags |= 0x04;
    }
    let index = writer.slots.property;
    writer.slots.property += 1;
    writer.write_u8(
        flags
            | writer
                .layout
                .property_bits
                .get(&index)
                .copied()
                .unwrap_or(0),
    );

    if let Some(auto_var) = property.auto_var {
        writer.write_string_id(auto_var);
    }
    if let Some(function) = &property.read_function {
        write_function(writer, function)?;
    }
    if let Some(function) = &property.write_function {
        write_function(writer, function)?;
    }
    Ok(())
}

fn write_state(writer: &mut BinaryWriter, state: &PexState) -> Result<(), PexWriteError> {
    writer.write_string_id(state.name);
    writer.write_len_u16("function table", state.functions.len())?;
    for function in &state.functions {
        writer.write_string_id(function.name);
        write_function(writer, function)?;
    }
    Ok(())
}

fn write_function(writer: &mut BinaryWriter, function: &PexFunction) -> Result<(), PexWriteError> {
    writer.write_string_id(function.return_type_name);
    writer.write_string_id(function.documentation_string);
    writer.write_user_flags(function.user_flags);

    let mut flags = 0u8;
    if function.is_global {
        flags |= 0x01;
    }
    if function.is_native {
        flags |= 0x02;
    }
    let index = writer.slots.start_function();
    writer.write_u8(
        flags
            | writer
                .layout
                .function_bits
                .get(&index)
                .copied()
                .unwrap_or(0),
    );

    writer.write_len_u16("parameter table", function.parameters.len())?;
    for parameter in &function.parameters {
        writer.write_string_id(parameter.name);
        writer.write_string_id(parameter.type_name);
    }

    writer.write_len_u16("local table", function.locals.len())?;
    for local in &function.locals {
        writer.write_string_id(local.name);
        writer.write_string_id(local.type_name);
    }

    writer.write_len_u16("instruction table", function.instructions.len())?;
    for instruction in &function.instructions {
        write_instruction(writer, instruction)?;
    }

    Ok(())
}

fn write_instruction(
    writer: &mut BinaryWriter,
    instruction: &PexInstruction,
) -> Result<(), PexWriteError> {
    writer.write_u8(instruction.opcode as u8);
    for &argument in &instruction.arguments {
        write_value(writer, argument);
    }

    if instruction.opcode.has_variadic_arguments() {
        let count = variadic_count(instruction.variadic_arguments.len())?;
        write_value(writer, PexValue::Integer(count));
        for &argument in &instruction.variadic_arguments {
            write_value(writer, argument);
        }
    }
    Ok(())
}

fn write_value(writer: &mut BinaryWriter, value: PexValue) {
    match value {
        PexValue::None => {
            writer.write_u8(0);
        },
        PexValue::Identifier(id) => {
            writer.write_u8(1);
            writer.write_string_id(id);
        },
        PexValue::String(id) => {
            writer.write_u8(2);
            writer.write_string_id(id);
        },
        PexValue::Integer(value) => {
            writer.write_u8(3);
            writer.write_i32(value);
        },
        PexValue::Float(value) => {
            writer.write_u8(4);
            writer.write_f32(value);
        },
        PexValue::Bool(value) => {
            writer.write_u8(5);
            writer.write_bool(value);
        },
    }
}
