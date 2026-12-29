//! Small independent wire examples. Positions are captured while assembling
//! fixtures, before the production reader sees the bytes.
use super::*;

fn header(minor: u8) -> Vec<u8> {
    let mut bytes = vec![0xFA, 0x57, 0xC0, 0xDE, 3, minor, 0, 1];
    bytes.extend([0; 14]); // compilation time and three empty strings
    bytes.extend([0, 7]);
    for value in ["", "Sample", "None", "Run", "Other", "Value", "Int"] {
        bytes.extend((u16::try_from(value.len()).unwrap()).to_be_bytes());
        bytes.extend(value.as_bytes());
    }
    bytes
}

fn start(count: u8) -> Vec<u8> {
    let mut bytes = header(2);
    bytes.extend([0, 0, 0, 0, count]); // debug, user flags, objects
    bytes
}

fn body(code: &[u8], count: u8) -> Vec<u8> {
    let mut bytes = vec![0; 14]; // object header, no variables or properties
    bytes.extend([0, 1, 0, 0, 0, 1]); // default state, one function
    bytes.extend([0, 3, 0, 2]); // Run returning None
    bytes.extend([0; 11]); // documentation, flags, parameters, locals
    bytes.extend([0, count]);
    bytes.extend(code);
    bytes
}

fn append(bytes: &mut Vec<u8>, name: u8, body: &[u8], length: u32) -> usize {
    bytes.extend([0, name]);
    bytes.extend(length.to_be_bytes());
    let offset = bytes.len();
    bytes.extend(body);
    offset
}

fn append_next(bytes: &mut Vec<u8>) -> usize {
    let next = body(&[26, 0], 1);
    append(bytes, 4, &next, u32::try_from(next.len()).unwrap()) + next.len() - 2
}

#[test]
fn external_skyrim_versions_are_preserved_without_changing_the_compiler_default() {
    for minor in [0, 1, 2] {
        let mut bytes = start(1);
        bytes[5] = minor;
        append_next(&mut bytes);
        let file = PexFile::read_external(&bytes).unwrap();
        assert_eq!(file.header().pex_version(), PexVersion::new(3, minor));
        assert_eq!(file.write_preserving().unwrap(), bytes);
    }
    assert_eq!(
        PexFile::default().header().pex_version(),
        PexVersion::new(3, 2)
    );
    let unsupported = PexFile::inspect_bytes(&header(3)).unwrap_err();
    assert!(matches!(
        unsupported,
        PexReadError::UnsupportedVersion { .. }
    ));
    assert_eq!(unsupported.offset(), Some(4));
}

#[test]
fn unresolved_operand_stays_at_its_original_index_without_losing_following_code() {
    let mut bytes = start(1);
    let code = [26, 2, 0xFF, 0xFF, 26, 0];
    let body = body(&code, 2);
    let pc =
        append(&mut bytes, 1, &body, u32::try_from(body.len()).unwrap()) + body.len() - code.len();
    let inspection = PexFile::inspect_bytes(&bytes).unwrap();
    assert!(
        matches!(inspection.errors.as_slice(), [PexReadError::StringIdOutOfRange { offset, .. }] if *offset == pc + 2)
    );
    assert_eq!(inspection.instruction_offsets, [vec![pc, pc + 4]]);
    let code = &inspection.file.objects[0].states[0].functions[0].instructions;
    assert_eq!(
        code[0].arguments,
        [PexValue::String(PexStringId::new(u16::MAX))]
    );
    assert_eq!(code[1].arguments, [PexValue::None]);
    assert!(!inspection.file.is_complete());
    assert!(inspection.file.write_preserving().is_err());
    assert_eq!(
        PexFile::read_from_slice(&bytes).unwrap_err().offset(),
        Some(pc + 2)
    );
    assert_eq!(
        PexFile::read_external(&bytes).unwrap_err().offset(),
        Some(pc + 2)
    );
}

#[test]
fn unknown_opcode_resumes_only_at_a_unique_declared_object_boundary() {
    let code = [0, 0xFE, 26, 0];
    let first = body(&code, 3);
    let len = u32::try_from(first.len()).unwrap();
    for length in [len, len + 4, len.swap_bytes(), (len + 4).swap_bytes()] {
        let mut bytes = start(2);
        let pc = append(&mut bytes, 1, &first, length) + first.len() - code.len();
        let next = append_next(&mut bytes);
        let inspection = PexFile::inspect_bytes(&bytes).unwrap();
        assert_eq!(
            inspection.errors,
            [PexReadError::UnknownOpcode {
                offset: pc + 1,
                opcode: 0xFE
            }]
        );
        assert_eq!(inspection.instruction_offsets, [vec![pc], vec![next]]);
        assert_eq!(inspection.file.objects.len(), 2);
        assert!(!inspection.file.is_complete());
    }
    let mut bytes = start(2);
    append(&mut bytes, 1, &first, u32::MAX);
    append_next(&mut bytes);
    let inspection = PexFile::inspect_bytes(&bytes).unwrap();
    assert_eq!(inspection.file.objects.len(), 1);
    assert_eq!(inspection.instruction_offsets.len(), 1);
}

#[test]
fn truncated_operand_cannot_consume_bytes_of_the_next_object() {
    let mut bytes = start(2);
    let code = [0, 26, 3, 0xAA, 0xBB];
    let first = body(&code, 2);
    let pc = append(&mut bytes, 1, &first, u32::try_from(first.len()).unwrap()) + first.len()
        - code.len();
    let next = append_next(&mut bytes);
    let inspection = PexFile::inspect_bytes(&bytes).unwrap();
    assert!(
        matches!(inspection.errors.as_slice(), [PexReadError::Truncated {offset,needed:4,remaining:2,..}] if *offset == pc + 3)
    );
    assert_eq!(inspection.instruction_offsets, [vec![pc], vec![next]]);
}

#[test]
fn an_incomplete_setter_keeps_the_getter_and_later_function_offsets_aligned() {
    let mut bytes = start(2);
    let mut first = vec![0; 12];
    first.extend([0, 1, 0, 5, 0, 6]); // one manual Int property
    first.extend([0; 6]);
    first.extend([3, 0, 6]); // read + write, getter returning Int
    first.extend([0; 11]);
    first.extend([0, 1]);
    let getter = first.len();
    first.extend([26, 3, 0, 0, 0, 1]); // Return 1
    first.push(0); // only one byte of the setter's return type
    let start = append(&mut bytes, 1, &first, u32::try_from(first.len()).unwrap());
    let next = append_next(&mut bytes);
    let inspection = PexFile::inspect_bytes(&bytes).unwrap();
    assert_eq!(inspection.errors[0].offset(), Some(start + first.len() - 1));
    assert_eq!(
        inspection.instruction_offsets,
        [vec![start + getter], vec![next]]
    );
    let names: Vec<_> = inspection
        .file
        .member_ids()
        .map(|id| inspection.file.member_name(id).unwrap())
        .collect();
    assert_eq!(names, ["Value.Get", "Run"]);
}

#[test]
fn earlier_debug_entries_survive_a_truncated_following_record() {
    let mut bytes = header(2);
    bytes.push(1);
    bytes.extend([0; 8]);
    bytes.extend([0, 2, 0, 1, 0, 0, 0, 3, 0, 0, 1, 0, 47, 0, 4]);
    let inspection = PexFile::inspect_bytes(&bytes).unwrap();
    assert_eq!(inspection.errors[0].offset(), Some(bytes.len()));
    let debug = inspection.file.debug_info.unwrap();
    assert_eq!(debug.functions.len(), 1);
    assert_eq!(debug.functions[0].instruction_line_map, [47]);
}
