//! Check the serialized change envelope independently of source compilation.
use folio_format_pex::{PexDebugFunctionInfo, PexFile, PexMemberId, PexMemberKind, PexValue};

/// Verify a re-read patch against its original, including duplicate string
/// indices, raw encodings, signatures and untouched debug associations.
///
/// # Errors
/// Rejects any change outside the selected frame, code, used string additions
/// and clearing that member's obsolete line map.
pub fn verify_patch(
    original: &PexFile,
    patched: &PexFile,
    target: PexMemberId,
) -> Result<(), String> {
    if !original.is_complete() || !patched.is_complete() {
        return Err("a partial PEX cannot be verified for publication".into());
    }
    let old = original.function(target).ok_or("missing original member")?;
    let new = patched
        .function(target)
        .ok_or("missing replacement member")?;
    if old.is_native || new.is_native {
        return Err("native members have no replaceable body".into());
    }
    if old.name != new.name
        || old.return_type_name != new.return_type_name
        || old.parameters != new.parameters
        || old.is_global != new.is_global
        || old.user_flags != new.user_flags
        || old.documentation_string != new.documentation_string
    {
        return Err("the selected member's signature or metadata changed".into());
    }
    let existing = original.string_table();
    if !patched.string_table().starts_with(existing) {
        return Err("existing string indices or values changed".into());
    }
    let added = &patched.string_table()[existing.len()..];
    let mut used = vec![false; added.len()];
    let mut mark = |id: folio_format_pex::PexStringId| {
        if let Some(index) = usize::from(id.index()).checked_sub(existing.len())
            && let Some(entry) = used.get_mut(index)
        {
            *entry = true;
        }
    };
    for slot in &new.locals {
        mark(slot.name);
        mark(slot.type_name);
    }
    for instruction in &new.instructions {
        for value in instruction
            .arguments
            .iter()
            .chain(&instruction.variadic_arguments)
        {
            if let PexValue::Identifier(id) | PexValue::String(id) = *value {
                mark(id);
            }
        }
    }
    if used.contains(&false) {
        return Err("new strings must be referenced by the selected body".into());
    }

    // Replay only the permitted edits. A wire comparison also covers NaN
    // payloads, signed zero, legacy encodings and every untouched raw ID.
    let mut expected = original.clone();
    for value in added {
        expected.push_string(value).map_err(|err| err.to_string())?;
    }
    let body = expected
        .function_mut(target)
        .ok_or("missing original member")?;
    body.locals.clone_from(&new.locals);
    body.instructions.clone_from(&new.instructions);
    if patched.layout != original.layout {
        expected.clear_member_encoding(target);
    }
    if let Some(info) = &mut expected.debug_info {
        let mut entries = info
            .functions
            .iter_mut()
            .filter(|entry| describes(original, target, entry));
        if let Some(entry) = entries.next() {
            if entries.next().is_some() {
                return Err("ambiguous debug records for the replacement member".into());
            }
            entry.instruction_line_map.clear();
        }
    }
    let encode = |file: &PexFile| file.write_preserving().map_err(|err| err.to_string());
    let actual = encode(patched)?;
    if actual != encode(&expected)? && actual != encode(original)? {
        return Err(
            "the serialized patch changed protected data or retained an obsolete line map".into(),
        );
    }
    Ok(())
}

fn describes(file: &PexFile, id: PexMemberId, record: &PexDebugFunctionInfo) -> bool {
    let object = &file.objects[id.object];
    let (name, state) = match id.kind {
        PexMemberKind::State { state, function } => {
            let state = &object.states[state];
            (
                state.functions[function].name,
                file.resolve_string(state.name),
            )
        },
        PexMemberKind::Getter { property } | PexMemberKind::Setter { property } => {
            (object.properties[property].name, Some(""))
        },
    };
    let matches = |actual, expected: Option<&str>| {
        file.resolve_string(actual)
            .zip(expected)
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    };
    record.function_type == id.kind.debug_type()
        && matches(record.object_name, file.resolve_string(object.name))
        && matches(record.function_name, file.resolve_string(name))
        && matches(record.state_name, state)
}
