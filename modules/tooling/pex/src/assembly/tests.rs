use folio_format_pex::{PexDebugFunctionType, PexFile, PexOpcode, PexTextField, PexValue};

use super::{Syntax, assemble, assemble_bytes, disassemble};

/// One independently encoded Skyrim 3.0 PEX with a legacy header, duplicate string IDs,
/// atypical flag bytes, a NaN payload, a debug map and two trailing bytes.
#[test]
fn folio_rebuilds_the_original_bytes_and_allows_a_local_edit() {
    let mut bytes = vec![
        0xFA, 0x57, 0xC0, 0xDE, 3, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0xE9, 0, 0, 0, 0, 0, 6,
        0, 0, 0, 4, b'D', b'e', b'm', b'o', 0, 4, b'N', b'o', b'n', b'e', 0, 3, b'R', b'u', b'n',
        0, 1, b'x', 0, 1, b'x', 2, 0, 0, 0, 0, 0, 0, 0, 5, 0, 1, 0, 1, 0, 0, 0, 3, 0, 0, 5, 0, 1,
        0, 2, 0, 3, 0, 4, 0, 5, 0, 0, 0, 1, 0, 1,
    ];
    let object = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, // parent, doc, flags, default state
        0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 3, // one state with Run
        0, 2, 0, 0, 0, 0, 0, 0, 0x80, 0, 0, 0, 0, 0, 5, 26, 2, 0, 4, 26, 2, 0, 5, 26, 5, 0x7F, 26,
        4, 0x7F, 0xC0, 0, 3, 26, 3, 0, 0, 0, 10,
    ];
    bytes.extend(u32::try_from(4 + object.len()).unwrap().to_be_bytes());
    bytes.extend(object);
    bytes.extend([0xEF, 0]);
    let file = PexFile::read_external(&bytes).unwrap();
    let listing = disassemble(&file, Syntax::Folio).unwrap().text;
    let rebuilt = assemble(&listing, Syntax::Folio).unwrap();
    assert_eq!(rebuilt.write_preserving().unwrap(), bytes);
    let edited = assemble(&listing.replace("Return 10", "Return 5"), Syntax::Folio).unwrap();
    let end = bytes.len();
    bytes[end - 3] = 5;
    assert_eq!(edited.write_preserving().unwrap(), bytes);
    assert!(disassemble(&file, Syntax::Ck).is_err());
}

fn script(code: &str) -> String {
    format!(
        r#".info
.source "Demo.psc"
.modifyTime 1 ; local
.compileTime 2
.user "author"
.computer ""
.endInfo
.userFlagsRef
.flag Hidden 0
.endUserFlagsRef
.objectTable
.object Demo
.userFlags 1
.docString "end; \"quote\""
.autoState Ready
.variableTable
.variable ::Title_var String
.userFlags 0
.initialValue "x"
.endVariable
.endVariableTable
.propertyTable
.property Title String auto
.userFlags 0
.docString ""
.autoVar ::Title_var
.endProperty
.property Count Int
.userFlags 0
.docString ""
.function get native
.userFlags 0
.docString ""
.return Int
.paramTable
.endParamTable
.endFunction
.function set native
.userFlags 0
.docString ""
.return None
.paramTable
.param value Int
.endParamTable
.endFunction
.endProperty
.endPropertyTable
.stateTable
.state Ready
.function Run static
.userFlags 0
.docString ""
.return None
.paramTable
.param input Int
.endParamTable
.localTable
.local tmp Int
.endLocalTable
.code
{code}
.endCode
.endFunction
.endState
.endStateTable
.endObject
.endObjectTable"#
    )
}

#[test]
fn ck_labels_are_relative_to_the_branch_and_can_point_past_the_last_instruction() {
    let source = script(
        r#"loop:
JumpF True done ;@line 13
ISubtract tmp input 1
CallStatic Test Print tmp "a;\"\\\t\n" False -2.5 ;@line 15
Jump LOOP
done:"#,
    );
    let file = assemble(&source, Syntax::Ck).unwrap();
    let object = &file.objects[0];
    assert_eq!(
        file.resolve_string(object.documentation_string),
        Some("end; \"quote\"")
    );
    assert_eq!(
        object.properties[0].auto_var,
        Some(object.variables[0].name)
    );
    assert!(
        object.properties[1]
            .read_function
            .as_ref()
            .unwrap()
            .is_native
    );
    assert_eq!(
        object.properties[1]
            .write_function
            .as_ref()
            .unwrap()
            .parameters
            .len(),
        1
    );
    let run = &object.states[0].functions[0];
    assert!(run.is_global);
    let code = &run.instructions;
    assert_eq!(
        code[0].arguments,
        [PexValue::Bool(true), PexValue::Integer(4)]
    );
    assert_eq!(code[1].opcode, PexOpcode::ISub);
    assert_eq!(code[3].arguments, [PexValue::Integer(-3)]);
    let [
        PexValue::String(text),
        PexValue::Bool(false),
        PexValue::Float(-2.5),
    ] = code[2].variadic_arguments[..]
    else {
        panic!("wrong call operands")
    };
    assert_eq!(file.resolve_string(text), Some("a;\"\\\t\n"));
    let debug = &file.debug_info.as_ref().unwrap().functions;
    assert_eq!(debug[0].function_type, PexDebugFunctionType::Getter);
    assert_eq!(debug[1].function_type, PexDebugFunctionType::Setter);
    assert_eq!(debug[2].instruction_line_map, [13, 13, 15, 15]);
    let listing = disassemble(&file, Syntax::Folio).unwrap().text;
    let edited = listing.replace("ISubtract", "Noop\nISubtract");
    let result = assemble(&edited, Syntax::Folio).unwrap();
    let code = &result.objects[0].states[0].functions[0].instructions;
    assert_eq!(code[0].arguments[1], PexValue::Integer(5));
    assert_eq!(code[4].arguments, [PexValue::Integer(-4)]);
    assert_eq!(
        result.debug_info.unwrap().functions[2].instruction_line_map,
        [13, 13, 13, 15, 15]
    );
}

#[test]
fn edited_literal_does_not_mutate_a_shared_string_or_drop_unrelated_debug_records() {
    let mut file = assemble(&script("Return \"x\" ;@line 10"), Syntax::Ck).unwrap();
    let records = &mut file.debug_info.as_mut().unwrap().functions;
    records[0].function_type = PexDebugFunctionType::Unknown(201);
    records[0].instruction_line_map = vec![9, 8];
    let listing = disassemble(&file, Syntax::Folio).unwrap().text;
    let edited = listing.replace("Return \"x\"", "Return \"other\"");
    let result = assemble(&edited, Syntax::Folio).unwrap();
    let object = &result.objects[0];
    let PexValue::String(original) = object.variables[0].default_value else {
        panic!()
    };
    let PexValue::String(changed) = object.states[0].functions[0].instructions[0].arguments[0]
    else {
        panic!()
    };
    assert_eq!(result.resolve_string(original), Some("x"));
    assert_eq!(result.resolve_string(changed), Some("other"));
    assert_eq!(file.debug_info, result.debug_info);
    let ck = disassemble(&result, Syntax::Ck).unwrap();
    assert!(ck.warnings.iter().any(|warning| warning.contains("201")));
}

#[test]
fn preserve_ck_bytes_and_refuse_lossy_literal_exports() {
    let source = script("Return \"caf!\"\nReturn \"中文\"");
    let bytes = source
        .bytes()
        .map(|c| if c == b'!' { 0xE9 } else { c })
        .collect::<Vec<_>>();
    let file = assemble_bytes(&bytes, Syntax::Ck).unwrap();
    let PexValue::String(id) = file.objects[0].states[0].functions[0].instructions[0].arguments[0]
    else {
        panic!()
    };
    assert_eq!(
        file.layout.original_text(PexTextField::String(id)),
        Some(b"caf\xe9".as_slice())
    );
    assert!(assemble_bytes(&bytes, Syntax::Folio).is_err());
    let mixed = PexFile::read_external(&file.write_preserving().unwrap()).unwrap();
    let listing = disassemble(&mixed, Syntax::Ck).unwrap();
    assert!(listing.text.contains("café"));
    assert!(listing.text.contains("中文"));
    let output = listing.into_bytes();
    assert!(output.windows(4).any(|w| w == b"caf\xe9"));
    assert!(output.windows(6).any(|w| w == "中文".as_bytes()));
    let casing = assemble(&script("Return \"X\""), Syntax::Ck).unwrap();
    assert!(disassemble(&casing, Syntax::Ck).is_err());
    let same_as_object = assemble(&script("Return \"Demo\""), Syntax::Ck).unwrap();
    let ck = disassemble(&same_as_object, Syntax::Ck).unwrap();
    assert!(ck.warnings.iter().any(|message| message.contains("Demo")));
    let mut invalid = same_as_object;
    invalid.user_flags[0].bit_index = 36;
    assert!(disassemble(&invalid, Syntax::Ck).is_err());
    assert!(disassemble(&invalid, Syntax::Folio).is_ok());
}

#[test]
fn read_special_floats_emitted_only_by_the_ck_disassembler() {
    let file = assemble(&script("Return 1.#QNAN0\nReturn -1.#INF00"), Syntax::Ck).unwrap();
    let code = &file.objects[0].states[0].functions[0].instructions;
    assert!(matches!(code[0].arguments[0], PexValue::Float(x) if x.is_nan()));
    assert_eq!(code[1].arguments[0], PexValue::Float(f32::NEG_INFINITY));
    assert!(disassemble(&file, Syntax::Ck).is_err());
}

#[test]
fn invalid_operands_and_labels_report_the_source_line() {
    for code in [
        "Jump missing",
        "Jump -1",
        "Jump 2",
        "Return",
        "Unknown tmp",
        "Return \"broken",
        "Jump \"label\"",
        "Return None ;@line 90000",
    ] {
        let source = script(code);
        let index = source.lines().position(|line| line == code).unwrap();
        let error = assemble(&source, Syntax::Ck).unwrap_err();
        assert_eq!(error.line, Some(index + 1));
    }
    assert!(assemble(&script("here:\nHERE:"), Syntax::Ck).is_err());
}

/// CK names are longer than the canonical PEX mnemonics for several operations.
#[test]
fn ck_instructions_cover_the_skyrim_opcode_set_in_wire_order() {
    let code = r#"Noop
IAdd tmp 1 2
FAdd tmp 1.0 2.0
ISubtract tmp 1 2
FSubtract tmp 1.0 2.0
IMultiply tmp 1 2
FMultiply tmp 1.0 2.0
IDivide tmp 1 2
FDivide tmp 1.0 2.0
IMod tmp 1 2
Not tmp True
INegate tmp 1
FNegate tmp 2.0
Assign tmp "text"
Cast tmp 3
CompareEQ tmp 1 2
CompareLT tmp 1 2
CompareLTE tmp 1 2
CompareGT tmp 1 2
CompareGTE tmp 1 2
Jump _label23
_label21:
JumpT tmp _label23
JumpF tmp _label21
_label23:
CallMethod OnInit self tmp
CallParent OnInit tmp 3
CallStatic Class DoThing tmp "abc" -1.0
Return None
StrCat tmp "a" "b"
PropGet whatever self tmp
PropSet whatever self tmp
ArrayCreate arr 5
ArrayLength tmp arr
ArrayGetElement tmp arr 1
ArraySetElement arr 1 tmp
ArrayFindElement arr tmp 1 2
ArrayRFindElement arr tmp 1 2"#;
    let file = assemble(&script(code), Syntax::Ck).unwrap();
    let commands = &file.objects[0].states[0].functions[0].instructions;
    let opcodes = commands.iter().map(|c| c.opcode as u8).collect::<Vec<_>>();
    assert_eq!(opcodes, (0..36).collect::<Vec<_>>());
    assert_eq!(commands[23].variadic_arguments.len(), 0);
    assert_eq!(commands[24].variadic_arguments, [PexValue::Integer(3)]);
    assert_eq!(commands[25].variadic_arguments.len(), 2);
    let ck = disassemble(&file, Syntax::Ck).unwrap();
    assert!(ck.warnings.iter().any(|warning| warning.contains("Noop")));
    let restored = assemble(&ck.text, Syntax::Ck).unwrap();
    assert_eq!(restored.objects, file.objects);
}

#[test]
fn unambiguous_references_cover_blank_names_and_differently_typed_values() {
    let mut file = assemble(&script("Return None"), Syntax::Ck).unwrap();
    let blank = file.intern("").unwrap();
    let identifier = file.intern("True").unwrap();
    let property = &mut file.objects[0].properties[0];
    property.is_writable = false;
    let function = &mut file.objects[0].states[0].functions[0];
    function.locals[0].name = blank;
    function.instructions[0].arguments[0] = PexValue::Identifier(identifier);
    file.debug_info = None;
    let listing = disassemble(&file, Syntax::Folio).unwrap().text;
    let restored = assemble(&listing, Syntax::Folio).unwrap();
    assert_eq!(restored.objects, file.objects);
    assert_eq!(restored.debug_info, None);
    let broken = listing.replace(&format!("Return #{}", identifier.index()), "Return #65535");
    assert!(assemble(&broken, Syntax::Folio).is_err());
}
