use crate::{PexFile, PexReadError, PexValue, PexWriteError};

// One object, one state, one function. Hand-assembled to avoid validating the
// encoder against a decoder with the same assumptions.
fn example(body_size: u32, code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![
        0xFA, 0x57, 0xC0, 0xDE, 3, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0,
        0, 1, b'A', 0, 1, b'F', 0, 1, b'F', 0, 0, 0, 0, 1, 0, 1,
    ];
    bytes.extend(body_size.to_be_bytes());
    bytes.extend([
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0,
    ]);
    bytes.extend(code);
    bytes
}

#[test]
fn preserve_wire_choices_and_only_replace_a_changed_constant() {
    // Header includes the size field. The flag and true octet are noncanonical.
    let mut input = example(49, &[0, 2, 13, 1, 0, 2, 5, 7, 26, 0]);
    input[31] = 0xE9;
    let flag = input.len() - 15;
    input[flag] = 0x80;
    input.extend([0xEE, 0xAA]);
    let mut file = PexFile::read_external(&input).unwrap();
    assert_eq!(file.string_table()[2], "é");
    assert_eq!(file.write_preserving().unwrap(), input);
    assert!(file.normalized().is_err());
    let id = file.member_ids().next().unwrap();
    file.function_mut(id).unwrap().instructions[0].arguments[1] = PexValue::Bool(false);
    let mut expected = input;
    let boolean = expected.len() - 5;
    expected[boolean] = 0;
    assert_eq!(file.write_preserving().unwrap(), expected);
}

#[test]
fn normalization_relocates_duplicate_operands_and_retains_debug_independent_identity() {
    let bytes = example(45, &[0, 1, 26, 2, 0, 2]);
    let original = PexFile::read_external(&bytes).unwrap();
    assert_eq!(original.write_preserving().unwrap(), bytes);
    let file = original.normalized().unwrap();
    assert_eq!(file.string_table().len(), 3);
    let member = file.member_ids().next().unwrap();
    let function = file.function(member).unwrap();
    assert_eq!(file.resolve_string(function.name), Some("F"));
    assert_eq!(
        function.instructions[0].arguments,
        [PexValue::String(function.name)]
    );
    assert_eq!(file.normalized().unwrap(), file);
}

#[test]
fn preserve_swapped_lengths_and_nan_payloads() {
    let bytes = example(43_u32.swap_bytes(), &[0, 1, 26, 4, 0x7F, 0xC0, 0x03, 0x19]);
    let file = PexFile::read_external(&bytes).unwrap();
    assert_eq!(file.write_preserving().unwrap(), bytes);
    assert_eq!(
        file.normalized()
            .unwrap()
            .write_preserving()
            .unwrap()
            .last(),
        Some(&0x19)
    );
}

#[test]
fn unknown_opcode_keeps_the_verified_prefix_but_prevents_output() {
    let bytes = example(39, &[0, 2, 0, 0xFE]);
    let inspected = PexFile::inspect_bytes(&bytes).unwrap();
    assert!(matches!(
        inspected.errors.as_slice(),
        [PexReadError::UnknownOpcode { opcode: 0xFE, .. }]
    ));
    assert_eq!(inspected.instruction_offsets, [vec![bytes.len() - 2]]);
    let file = inspected.file;
    let member = file.member_ids().next().unwrap();
    assert_eq!(file.function(member).unwrap().instructions.len(), 1);
    assert!(matches!(
        file.write_preserving(),
        Err(PexWriteError::LayoutConflict(_))
    ));
    assert!(file.write_to_vec().is_err());
    assert!(PexFile::read_external(&bytes).is_err());
}

#[test]
fn preserve_unresolved_debug_record_without_relaxing_compiler_emission() {
    let mut input = example(39, &[0, 1, 26, 0]);
    input.splice(
        35..36,
        [
            1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 1, 0, 8,
        ],
    );
    let file = PexFile::read_external(&input).unwrap();
    assert_eq!(file.debug_warnings().count(), 1);
    assert!(file.write_to_vec().is_err());
    assert_eq!(file.write_preserving().unwrap(), input);
}
