//! Explicit normalization. Never run this when a caller requests a local change.
use std::collections::HashMap;

use super::{PexFile, PexFunction, PexStringId, PexTextField, PexValue, PexWriteError, validation};

impl PexFile {
    /// Rebuild the table in deterministic reference order, dropping unused and
    /// duplicate entries but distinguishing different byte encodings of the same text.
    /// # Errors
    /// Fails when references cannot be relocated safely or a layout limit is exceeded.
    pub fn normalized(&self) -> Result<Self, PexWriteError> {
        self.layout.check_reorder()?;
        validation::preserving_lengths(self)?;
        let mut result = Self::new(self.header.clone());
        for field in [
            PexTextField::Source,
            PexTextField::User,
            PexTextField::Computer,
        ] {
            if let Some(raw) = self.layout.original_text(field) {
                result.layout.set_original_text(field, raw.to_vec());
            }
        }
        result.objects.clone_from(&self.objects);
        result.debug_info.clone_from(&self.debug_info);
        result.user_flags.clone_from(&self.user_flags);
        let mut known = HashMap::new();
        let mut remap = vec![None; self.strings.len()];
        let mut relocate = |id: &mut PexStringId| -> Result<(), PexWriteError> {
            let old = usize::from(id.index());
            let slot = remap
                .get_mut(old)
                .ok_or(PexWriteError::StringIdOutOfRange {
                    id: *id,
                    table_len: self.strings.len(),
                })?;
            if let Some(value) = *slot {
                *id = value;
                return Ok(());
            }
            let text = &self.strings[old];
            let bytes = self.layout.encoded_text(3 + old, text);
            let next = if let Some(&value) = known.get(bytes) {
                value
            } else {
                let index = super::ensure_u16("string table", result.strings.len())?;
                let new = PexStringId::new(index);
                if bytes != text.as_bytes() {
                    result
                        .layout
                        .set_original_text(PexTextField::String(new), bytes.to_vec());
                }
                result.strings.push(text.clone());
                result.string_lookup.insert(text.clone(), new);
                known.insert(bytes, new);
                new
            };
            *slot = Some(next);
            *id = next;
            Ok(())
        };
        for flag in &mut result.user_flags {
            relocate(&mut flag.name)?;
        }
        for object in &mut result.objects {
            relocate(&mut object.name)?;
            relocate(&mut object.parent_class_name)?;
            relocate(&mut object.documentation_string)?;
            relocate(&mut object.auto_state_name)?;
            for variable in &mut object.variables {
                relocate(&mut variable.name)?;
                relocate(&mut variable.type_name)?;
                relocate_value(&mut variable.default_value, &mut relocate)?;
            }
            for property in &mut object.properties {
                relocate(&mut property.name)?;
                relocate(&mut property.type_name)?;
                relocate(&mut property.documentation_string)?;
                if let Some(id) = &mut property.auto_var {
                    relocate(id)?;
                }
                for function in [&mut property.read_function, &mut property.write_function]
                    .into_iter()
                    .flatten()
                {
                    relocate_function(function, &mut relocate)?;
                }
            }
            for state in &mut object.states {
                relocate(&mut state.name)?;
                for function in &mut state.functions {
                    relocate_function(function, &mut relocate)?;
                }
            }
        }
        if let Some(debug) = &mut result.debug_info {
            for item in &mut debug.functions {
                relocate(&mut item.object_name)?;
                relocate(&mut item.state_name)?;
                relocate(&mut item.function_name)?;
            }
        }
        Ok(result)
    }
}

fn relocate_value(
    value: &mut PexValue,
    visit: &mut impl FnMut(&mut PexStringId) -> Result<(), PexWriteError>,
) -> Result<(), PexWriteError> {
    if let PexValue::Identifier(id) | PexValue::String(id) = value {
        visit(id)?;
    }
    Ok(())
}

fn relocate_function(
    f: &mut PexFunction,
    visit: &mut impl FnMut(&mut PexStringId) -> Result<(), PexWriteError>,
) -> Result<(), PexWriteError> {
    visit(&mut f.name)?;
    visit(&mut f.return_type_name)?;
    visit(&mut f.documentation_string)?;
    for param in &mut f.parameters {
        visit(&mut param.name)?;
        visit(&mut param.type_name)?;
    }
    for local in &mut f.locals {
        visit(&mut local.name)?;
        visit(&mut local.type_name)?;
    }
    for op in &mut f.instructions {
        for value in op.arguments.iter_mut().chain(&mut op.variadic_arguments) {
            relocate_value(value, visit)?;
        }
    }
    Ok(())
}
