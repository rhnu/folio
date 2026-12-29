use super::*;
use crate::{PexOpcode, PexParameter, PexReadError};

/// Hand-assembled PEX: one Test.Run function, with a Return None instruction.
/// Debug records are independent of the production writer.
fn carrier(lines: &[u16], function: u16) -> Vec<u8> { with_debug_records(&[(function, 0, lines)]) }

fn with_debug_records(records: &[(u16, u8, &[u16])]) -> Vec<u8> {
    with_instructions(records, 1, &[0x1A, 0])
}

fn with_instructions(records: &[(u16, u8, &[u16])], count: u16, code: &[u8]) -> Vec<u8> {
    let body = "
        00 00 00 00 00 00 00 00 00 00
        00 00 00 00 00 01
        00 00 00 01
        00 03 00 02 00 00 00 00 00 00 00
        00 00 00 00
    ";
    let mut body = body
        .split_whitespace()
        .map(|part| u8::from_str_radix(part, 16).unwrap())
        .collect::<Vec<_>>();
    body.extend(count.to_be_bytes());
    body.extend(code);
    with_objects(records, &[(1, &body)])
}

fn with_objects(records: &[(u16, u8, &[u16])], objects: &[(u16, &[u8])]) -> Vec<u8> {
    let hex = "
        fa 57 c0 de 03 02 00 01 00 00 00 00 00 00 00 00
        00 00 00 00 00 00
        00 04
        00 00
        00 04 54 65 73 74
        00 04 4e 6f 6e 65
        00 03 52 75 6e
        01
        00 00 00 00 00 00 00 00
    ";
    let mut bytes = hex
        .split_whitespace()
        .map(|part| u8::from_str_radix(part, 16).unwrap())
        .collect::<Vec<_>>();
    bytes.extend(u16::try_from(records.len()).unwrap().to_be_bytes());
    for &(function, kind, lines) in records {
        bytes.extend([0, 1, 0, 0]); // Test, empty state
        bytes.extend(function.to_be_bytes());
        bytes.push(kind);
        bytes.extend(u16::try_from(lines.len()).unwrap().to_be_bytes());
        for line in lines {
            bytes.extend(line.to_be_bytes());
        }
    }
    bytes.extend([0, 0]); // No user flags.
    bytes.extend(u16::try_from(objects.len()).unwrap().to_be_bytes());
    for &(name, body) in objects {
        bytes.extend(name.to_be_bytes());
        bytes.extend(u32::try_from(body.len()).unwrap().to_be_bytes());
        bytes.extend(body);
    }
    bytes
}

#[test]
fn each_object_records_only_its_own_body_length() {
    // The second object contains a string variable and an auto property.
    let body = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // object header
        0, 1, 0, 3, 0, 2, 0, 0, 0, 0, 2, 0, 1, // variables
        0, 1, 0, 1, 0, 2, 0, 0, 0, 0, 0, 0, 7, 0, 3, // properties
        0, 0, // states
    ];
    let bytes = with_objects(&[], &[(1, &[0; 16]), (3, &body)]);
    let file = PexFile::read_from_slice(&bytes).unwrap();
    assert_eq!(file.write_to_vec().unwrap(), bytes);
}

// JMP, JMPT true, JMPF true. Put the branch after NOP to exercise both bounds.
const BRANCHES: [&[u8]; 3] = [&[20], &[21, 5, 1], &[22, 5, 1]];

fn jump_carrier(branch: &[u8], tag: u8, bits: i32) -> Vec<u8> {
    let mut code = vec![0];
    code.extend(branch);
    code.push(tag);
    code.extend(bits.to_be_bytes());
    with_instructions(&[], 2, &code)
}

#[test]
fn jumps_can_target_the_first_instruction_themselves_or_the_function_exit() {
    for branch in BRANCHES {
        for offset in [-1, 0, 1] {
            let bytes = jump_carrier(branch, 3, offset);
            let file = PexFile::read_from_slice(&bytes).unwrap();
            assert_eq!(file.write_to_vec().unwrap(), bytes);
        }
    }
}

#[test]
fn jumps_require_an_integer_offset_on_read_and_write() {
    for branch in BRANCHES {
        assert!(matches!(
            PexFile::read_from_slice(&jump_carrier(branch, 4, 0)),
            Err(PexReadError::InvalidStructure { .. })
        ));
        let mut file = PexFile::read_from_slice(&jump_carrier(branch, 3, 0)).unwrap();
        let jump = &mut file.objects[0].states[0].functions[0].instructions[1];
        *jump.arguments.last_mut().unwrap() = PexValue::Float(0.0);
        assert!(matches!(
            file.write_to_vec(),
            Err(PexWriteError::InvalidJumpOffset { instruction: 1, .. })
        ));
    }
}

#[test]
fn jumps_cannot_leave_the_function_or_wrap_around() {
    for branch in BRANCHES {
        let mut file = PexFile::read_from_slice(&jump_carrier(branch, 3, 0)).unwrap();
        for offset in [-2, 2, i32::MIN, i32::MAX] {
            assert!(matches!(
                PexFile::read_from_slice(&jump_carrier(branch, 3, offset)),
                Err(PexReadError::InvalidStructure { .. })
            ));
            let jump = &mut file.objects[0].states[0].functions[0].instructions[1];
            *jump.arguments.last_mut().unwrap() = PexValue::Integer(offset);
            assert!(matches!(
                file.write_to_vec(),
                Err(PexWriteError::JumpTargetOutOfRange { instruction: 1, .. })
            ));
        }
    }
}

#[test]
fn debug_references_match_text_but_require_a_unique_body() {
    let mut file = PexFile::read_from_slice(&carrier(&[17], 3)).unwrap();
    // The string table of an external file can repeat each name independently.
    file.strings
        .extend(["Test".into(), String::new(), "Run".into()]);
    let record = &mut file.debug_info.as_mut().unwrap().functions[0];
    record.object_name = PexStringId::new(4);
    record.state_name = PexStringId::new(5);
    record.function_name = PexStringId::new(6);
    let bytes = file.write_to_vec().unwrap();
    let mut file = PexFile::read_from_slice(&bytes).unwrap();
    assert_eq!(file.debug_warnings().count(), 0);
    assert_eq!(file.write_to_vec().unwrap(), bytes);

    let functions = &mut file.objects[0].states[0].functions;
    let mut other = functions[0].clone();
    other.name = PexStringId::new(6);
    functions.push(other);
    assert!(matches!(
        file.debug_warnings().next(),
        Some((_, PexDebugIssue::UnresolvedFunction))
    ));
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::InvalidDebugFunctionReference { .. })
    ));
}

#[test]
fn debug_records_distinguish_methods_and_property_accessors() {
    let records = with_debug_records(&[(3, 0, &[17]), (3, 1, &[18, 19]), (3, 2, &[20])]);
    let mut file = PexFile::read_from_slice(&records).unwrap();
    let mut getter = file.objects[0].states[0].functions[0].clone();
    let mut setter = getter.clone();
    let int = file.intern("Int").unwrap();
    getter.return_type_name = int;
    getter
        .instructions
        .insert(0, PexInstruction::new(PexOpcode::Nop, vec![]).unwrap());
    setter.parameters.push(PexParameter {
        name: file.intern("value").unwrap(),
        type_name: int,
    });
    file.objects[0].properties.push(PexProperty {
        name: getter.name,
        type_name: int,
        documentation_string: PexStringId::new(0),
        user_flags: 0,
        is_readable: true,
        is_writable: true,
        is_auto: false,
        auto_var: None,
        read_function: Some(getter),
        write_function: Some(setter),
    });
    assert_eq!(file.debug_warnings().count(), 0);
    let bytes = file.write_to_vec().unwrap();
    assert_eq!(PexFile::read_from_slice(&bytes).unwrap(), file);

    // Accessor names are implicit on the wire, but the public model still needs valid IDs.
    let mut edited = file.clone();
    let getter = edited.objects[0].properties[0]
        .read_function
        .as_mut()
        .unwrap();
    getter.name = PexStringId::new(u16::MAX);
    assert!(matches!(
        edited.write_to_vec(),
        Err(PexWriteError::StringIdOutOfRange { .. })
    ));

    let state = file.intern("Active").unwrap();
    file.debug_info.as_mut().unwrap().functions[1].state_name = state;
    let mut warnings = file.debug_warnings();
    let (record, issue) = warnings.next().unwrap();
    assert_eq!(record.function_type, PexDebugFunctionType::Getter);
    assert_eq!(issue, PexDebugIssue::UnresolvedFunction);
    assert!(warnings.next().is_none());
}

#[test]
fn empty_or_complete_line_maps_preserve_code_and_debug_records() {
    for lines in [vec![], vec![17]] {
        let bytes = carrier(&lines, 3);
        let file = PexFile::read_from_slice(&bytes).unwrap();
        assert_eq!(file.debug_warnings().count(), 0);
        assert_eq!(
            file.debug_info.as_ref().unwrap().functions[0].instruction_line_map,
            lines
        );
        let instructions = &file.objects[0].states[0].functions[0].instructions;
        assert_eq!(instructions.len(), 1);
        assert_eq!(instructions[0].opcode, PexOpcode::Return);
        assert_eq!(instructions[0].arguments, [PexValue::None]);
        assert_eq!(file.write_to_vec().unwrap(), bytes);
    }
}

#[test]
fn empty_line_maps_can_describe_multiple_instructions() {
    let mut file = PexFile::read_from_slice(&carrier(&[], 3)).unwrap();
    file.objects[0].states[0].functions[0]
        .instructions
        .insert(0, PexInstruction::new(PexOpcode::Nop, vec![]).unwrap());
    let decoded = PexFile::read_from_slice(&file.write_to_vec().unwrap()).unwrap();
    assert_eq!(
        decoded.objects[0].states[0].functions[0].instructions.len(),
        2
    );
    assert_eq!(
        decoded.debug_info.unwrap().functions[0].instruction_line_map,
        [] as [u16; 0]
    );
}

#[test]
fn reads_all_debug_issues_without_changing_records_or_code() {
    let bytes = with_debug_records(&[(3, 0, &[17, 18]), (2, 0, &[])]);
    let file = PexFile::read_from_slice(&bytes).unwrap();
    let mut warnings = file.debug_warnings();
    let (run, issue) = warnings.next().unwrap();
    assert_eq!(file.resolve_string(run.function_name), Some("Run"));
    assert_eq!(run.instruction_line_map, [17, 18]);
    assert_eq!(
        issue,
        PexDebugIssue::LineMapLengthMismatch {
            instruction_count: 1
        }
    );
    let (missing, issue) = warnings.next().unwrap();
    assert_eq!(file.resolve_string(missing.function_name), Some("None"));
    assert_eq!(missing.instruction_line_map, [] as [u16; 0]);
    assert_eq!(issue, PexDebugIssue::UnresolvedFunction);
    assert!(warnings.next().is_none());
    let instructions = &file.objects[0].states[0].functions[0].instructions;
    assert_eq!(instructions.len(), 1);
    assert_eq!(instructions[0].opcode, PexOpcode::Return);
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::DebugLineMapLengthMismatch {
            expected: 1,
            actual: 2,
            ..
        })
    ));
}

#[test]
fn writing_rechecks_mappings_after_code_changes() {
    let mut file = PexFile::read_from_slice(&carrier(&[17], 3)).unwrap();
    file.objects[0].states[0].functions[0]
        .instructions
        .insert(0, PexInstruction::new(PexOpcode::Nop, vec![]).unwrap());
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::DebugLineMapLengthMismatch {
            expected: 2,
            actual: 1,
            ..
        })
    ));
}

#[test]
fn unresolved_debug_references_are_only_writable_after_correction() {
    for lines in [vec![], vec![17]] {
        let mut file = PexFile::read_from_slice(&carrier(&lines, 2)).unwrap();
        assert!(matches!(
            file.debug_warnings().next(),
            Some((_, PexDebugIssue::UnresolvedFunction))
        ));
        assert!(matches!(
            file.write_to_vec(),
            Err(PexWriteError::InvalidDebugFunctionReference { .. })
        ));
        file.debug_info.as_mut().unwrap().functions[0].function_name = PexStringId::new(3);
        assert_eq!(file.write_to_vec().unwrap(), carrier(&lines, 3));
    }
}

#[test]
fn malformed_debug_fields_and_instructions_still_fail() {
    assert!(matches!(
        PexFile::read_from_slice(&carrier(&[], 4)),
        Err(PexReadError::StringIdOutOfRange { .. })
    ));
    assert!(matches!(
        PexFile::read_from_slice(&with_debug_records(&[(3, 3, &[])])),
        Err(PexReadError::InvalidDebugFunctionType { .. })
    ));
    let mut bytes = carrier(&[17, 18], 3);
    bytes.pop(); // Truncate Return's operand.
    assert!(matches!(
        PexFile::read_from_slice(&bytes),
        Err(PexReadError::Truncated { .. })
    ));
    let mut file = PexFile::read_from_slice(&carrier(&[], 3)).unwrap();
    file.objects[0].states[0].functions[0].instructions[0]
        .arguments
        .clear();
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::InvalidInstructionArity { .. })
    ));
}

#[test]
fn writing_checks_mutated_operand_ids_and_variadic_placement() {
    let mut file = PexFile::read_from_slice(&carrier(&[], 3)).unwrap();
    let missing = PexStringId::new(4);
    file.objects[0].states[0].functions[0].instructions[0].arguments[0] =
        PexValue::Identifier(missing);
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::StringIdOutOfRange { id, .. }) if id == missing
    ));
    let instruction = &mut file.objects[0].states[0].functions[0].instructions[0];
    instruction.arguments[0] = PexValue::None;
    instruction.variadic_arguments.push(PexValue::Bool(false));
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::UnexpectedVariadicArguments {
            opcode: PexOpcode::Return
        })
    ));

    file.objects[0].states[0].functions[0].instructions[0] = PexInstruction::new(
        PexOpcode::CallParent,
        vec![PexValue::Identifier(PexStringId::new(3)), PexValue::None],
    )
    .unwrap();
    let bytes = file.write_to_vec().unwrap();
    assert_eq!(PexFile::read_from_slice(&bytes).unwrap(), file);
    file.objects[0].states[0].functions[0].instructions[0]
        .variadic_arguments
        .push(PexValue::String(missing));
    assert!(matches!(
        file.write_to_vec(),
        Err(PexWriteError::StringIdOutOfRange { id, .. }) if id == missing
    ));
}

#[test]
fn oversized_fields_keep_their_encoding_errors() {
    let too_many = usize::from(u16::MAX) + 1;
    let mut file = PexFile::read_from_slice(&carrier(&[], 3)).unwrap();
    file.debug_info.as_mut().unwrap().functions[0].instruction_line_map = vec![1; too_many];
    assert_eq!(
        file.write_to_vec(),
        Err(PexWriteError::CountTooLarge {
            what: "debug line map",
            len: too_many
        })
    );
    let mut file = PexFile::default();
    file.header.source_file_name = "é".repeat(too_many / 2);
    assert_eq!(
        file.write_to_vec(),
        Err(PexWriteError::StringTooLong {
            what: "source file name",
            len: too_many
        })
    );
    let len = i32::MAX as usize + 1;
    assert_eq!(
        variadic_count(len),
        Err(PexWriteError::VariadicArgumentCountTooLarge { len })
    );
}

#[test]
fn pex_preserves_calls_larger_than_the_packed_vm_count() {
    let mut file = PexFile::read_from_slice(&carrier(&[], 3)).unwrap();
    let method = file.intern("Handle").unwrap();
    let call = PexInstruction::new_variadic(
        PexOpcode::CallParent,
        vec![PexValue::Identifier(method), PexValue::None],
        vec![PexValue::Integer(1); 512],
    )
    .unwrap();
    file.objects[0].states[0].functions[0]
        .instructions
        .insert(0, call);

    let decoded = PexFile::read_from_slice(&file.write_to_vec().unwrap()).unwrap();
    let instructions = &decoded.objects[0].states[0].functions[0].instructions;
    assert_eq!(instructions[0].variadic_arguments.len(), 512);
    assert_eq!(instructions[1].opcode, PexOpcode::Return);
}

#[test]
fn property_accessors_compare_type_spellings_ignoring_ascii_case() {
    let mut file = PexFile::default();
    let property_name = file.intern("Items").unwrap();
    let empty = file.intern("").unwrap();
    let declared = file.intern("Example[]").unwrap();
    let getter_type = file.intern("example[]").unwrap();
    let setter_type = file.intern("EXAMPLE[]").unwrap();
    let none = file.intern("nOnE").unwrap();
    let other = file.intern("Other[]").unwrap();
    let getter = PexFunction {
        name: property_name,
        return_type_name: getter_type,
        documentation_string: empty,
        user_flags: 0,
        is_global: false,
        is_native: false,
        parameters: vec![],
        locals: vec![],
        instructions: vec![],
    };
    let mut property = PexProperty {
        name: property_name,
        type_name: declared,
        documentation_string: empty,
        user_flags: 0,
        is_readable: true,
        is_writable: true,
        is_auto: false,
        auto_var: None,
        write_function: Some(PexFunction {
            return_type_name: none,
            parameters: vec![PexParameter {
                name: file.intern("values").unwrap(),
                type_name: setter_type,
            }],
            ..getter.clone()
        }),
        read_function: Some(getter),
    };
    let check = |property: &PexProperty| validate_property(property, &file.strings, false);
    check(&property).unwrap();

    property.read_function.as_mut().unwrap().return_type_name = other;
    assert!(matches!(
        check(&property),
        Err(PexWriteError::InvalidAccessorSignature {
            accessor: "getter",
            ..
        })
    ));
    property.read_function.as_mut().unwrap().return_type_name = getter_type;
    property.write_function.as_mut().unwrap().parameters[0].type_name = other;
    assert!(matches!(
        check(&property),
        Err(PexWriteError::InvalidAccessorSignature {
            accessor: "setter",
            ..
        })
    ));
    property.write_function.as_mut().unwrap().parameters[0].type_name = setter_type;
    property.write_function.as_mut().unwrap().return_type_name = other;
    assert!(matches!(
        check(&property),
        Err(PexWriteError::InvalidAccessorSignature {
            accessor: "setter",
            ..
        })
    ));
}
