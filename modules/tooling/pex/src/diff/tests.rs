//! Compare independently chosen instructions, storage and metadata.
use folio_format_pex::{
    PexDebugFunctionInfo, PexDebugInfo, PexObject, PexOpcode, PexState, PexVariable,
};

use super::*;

fn fixture() -> PexFile {
    let mut file = PexFile::default();
    file.intern("unused").unwrap();
    let empty = file.intern("").unwrap();
    let name = file.intern("Sample").unwrap();
    let int = file.intern("Int").unwrap();
    let variable = file.intern("Count").unwrap();
    let value = file.intern("Value").unwrap();
    let other = file.intern("Other").unwrap();
    let function = PexFunction {
        name: value,
        return_type_name: int,
        documentation_string: empty,
        user_flags: 0,
        is_native: false,
        is_global: false,
        parameters: vec![],
        locals: vec![],
        instructions: vec![
            PexInstruction::new(PexOpcode::Return, vec![PexValue::Integer(1)]).unwrap(),
        ],
    };
    file.objects.push(PexObject {
        name,
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: empty,
        variables: vec![PexVariable {
            name: variable,
            type_name: int,
            user_flags: 0,
            default_value: PexValue::Integer(7),
        }],
        properties: vec![],
        states: vec![PexState {
            name: empty,
            functions: vec![
                function.clone(),
                PexFunction {
                    name: other,
                    ..function
                },
            ],
        }],
    });
    file.debug_info = Some(PexDebugInfo {
        modification_time: 1,
        functions: [value, other]
            .into_iter()
            .map(|function_name| PexDebugFunctionInfo {
                object_name: name,
                state_name: empty,
                function_name,
                function_type: folio_format_pex::PexDebugFunctionType::Normal,
                instruction_line_map: vec![42],
            })
            .collect(),
    });
    file
}

fn id(function: usize) -> PexMemberId {
    PexMemberId {
        object: 0,
        kind: PexMemberKind::State { state: 0, function },
    }
}

fn changes(before: &PexFile, after: &PexFile, source: bool) -> Vec<Change> {
    let left = before.write_preserving().unwrap();
    let right = after.write_preserving().unwrap();
    compare(
        &PexFile::inspect_bytes(&left).unwrap(),
        &left,
        &PexFile::inspect_bytes(&right).unwrap(),
        &right,
        source,
        None,
    )
}

#[test]
fn pure_string_relocation_is_not_a_code_or_interface_change() {
    let before = fixture();
    let after = before.normalized().unwrap();
    let result = changes(&before, &after, true);
    assert!(!result.is_empty());
    assert!(result.iter().all(|change| change.category == "layout"));
    assert!(verify_patch(&before, &after, id(0)).is_err());
}

#[test]
fn a_body_edit_reports_its_offsets_and_recoverable_source_independently() {
    let before = fixture();
    let mut after = before.clone();
    after.function_mut(id(0)).unwrap().instructions[0].arguments[0] = PexValue::Integer(2);
    let result = changes(&before, &after, true);
    let delta = result
        .iter()
        .find(|change| change.category == "code")
        .unwrap();
    assert_eq!(delta.instruction, Some(0));
    assert!(delta.before_offset.is_some() && delta.after_offset.is_some());
    let source = result
        .iter()
        .find(|change| change.category == "source")
        .unwrap();
    assert!(
        source
            .before
            .as_deref()
            .is_some_and(|text| text.contains('1'))
    );
    assert!(
        source
            .after
            .as_deref()
            .is_some_and(|text| text.contains('2'))
    );
    assert!(result.iter().all(|change| change.path.contains("Value")));
}

#[test]
fn branches_variadic_values_and_float_bits_survive_member_source_failure() {
    let mut before = fixture();
    let field = PexValue::Identifier(before.objects[0].variables[0].name);
    let owner = PexValue::Identifier(before.objects[0].name);
    let callee = PexValue::Identifier(before.function(id(1)).unwrap().name);
    before.function_mut(id(0)).unwrap().instructions = vec![
        PexInstruction::new(PexOpcode::Jmp, vec![PexValue::Integer(2)]).unwrap(),
        PexInstruction::new_variadic(
            PexOpcode::CallStatic,
            vec![owner, callee, field],
            vec![PexValue::Float(-0.0)],
        )
        .unwrap(),
        PexInstruction::new(
            PexOpcode::Return,
            vec![PexValue::Float(f32::from_bits(0x7FC0_0001))],
        )
        .unwrap(),
    ];
    let mut after = before.clone();
    let code = &mut after.function_mut(id(0)).unwrap().instructions;
    code[0].arguments[0] = PexValue::Integer(1);
    code[1].variadic_arguments[0] = PexValue::Float(0.0);
    code[2].arguments[0] = PexValue::Float(f32::from_bits(0x7FC0_0002));
    let result = changes(&before, &after, true);
    let code: Vec<_> = result
        .iter()
        .filter(|change| change.category == "code")
        .collect();
    assert_eq!(code.len(), 3);
    assert!(code[0].before.as_ref().unwrap().contains("-> 2"));
    assert!(code[1].before.as_ref().unwrap().contains("80000000"));
    assert!(code[2].after.as_ref().unwrap().contains("7FC00002"));
    assert!(
        result
            .iter()
            .any(|item| item.category == "source" && item.detail.is_some())
    );
}

#[test]
fn storage_signature_and_debug_changes_have_separate_categories() {
    let before = fixture();
    let mut after = before.clone();
    after.objects[0].variables[0].default_value = PexValue::Integer(3);
    after.function_mut(id(0)).unwrap().is_global = true;
    after.debug_info.as_mut().unwrap().functions[0].instruction_line_map[0] = 31;
    let result = changes(&before, &after, false);
    for category in ["storage", "interface", "metadata"] {
        assert!(result.iter().any(|item| item.category == category));
    }
    assert!(result.iter().all(|item| item.category != "code"));
}

#[test]
fn a_patch_allows_only_target_code_new_referenced_slots_and_its_obsolete_map() {
    let mut before = fixture();
    before.objects[0].variables[0].default_value = PexValue::Float(f32::from_bits(0x7FC0_0001));
    let mut after = before.clone();
    let local = after.intern("fresh").unwrap();
    let ty = after.objects[0].variables[0].type_name;
    let target = after.function_mut(id(0)).unwrap();
    target.locals.push(folio_format_pex::PexLocal {
        name: local,
        type_name: ty,
    });
    target.instructions[0].arguments[0] = PexValue::Identifier(local);
    assert!(verify_patch(&before, &after, id(0)).is_err());
    after.debug_info.as_mut().unwrap().functions[0]
        .instruction_line_map
        .clear();
    verify_patch(&before, &after, id(0)).unwrap();
    let rejected = |edit: fn(&mut PexFile)| {
        let mut copy = after.clone();
        edit(&mut copy);
        assert!(verify_patch(&before, &copy, id(0)).is_err());
    };
    rejected(|file| {
        file.objects[0].variables[0].default_value = PexValue::Float(f32::from_bits(0x7FC0_0002));
    });
    rejected(|file| file.function_mut(id(1)).unwrap().instructions.clear());
    rejected(|file| file.function_mut(id(0)).unwrap().is_global = true);
    rejected(|file| {
        file.debug_info.as_mut().unwrap().functions[1]
            .instruction_line_map
            .clear();
    });
    rejected(|file| {
        file.intern("unused addition").unwrap();
    });
}

#[test]
fn added_members_report_their_parameter_local_and_bytecode_sites() {
    let before = fixture();
    let mut after = before.clone();
    let mut body = after.function(id(0)).unwrap().clone();
    body.name = after.intern("Added").unwrap();
    body.parameters.push(folio_format_pex::PexParameter {
        name: after.intern("argument").unwrap(),
        type_name: body.return_type_name,
    });
    body.locals.push(folio_format_pex::PexLocal {
        name: after.intern("temporary").unwrap(),
        type_name: body.return_type_name,
    });
    after.objects[0].states[0].functions.insert(0, body);
    let result = changes(&before, &after, false);
    let introduced: Vec<_> = result
        .iter()
        .filter(|item| item.category != "layout")
        .collect();
    assert!(
        introduced
            .iter()
            .all(|item| item.before.is_none() && item.path.contains("Added"))
    );
    assert!(
        introduced
            .iter()
            .any(|item| item.path.contains("parameter"))
    );
    assert!(introduced.iter().any(|item| item.path.contains("local")));
    assert!(
        introduced
            .iter()
            .any(|item| item.instruction == Some(0) && item.after_offset.is_some())
    );
}

#[test]
fn large_shared_literals_are_compared_exactly_with_bounded_previews() {
    let mut original = fixture();
    let text = "x".repeat(40_000);
    let first = original.intern(format!("{text}a")).unwrap();
    let second = original.intern(format!("{text}b")).unwrap();
    let code = &mut original.function_mut(id(0)).unwrap().instructions;
    code[0].arguments[0] = PexValue::String(first);
    let mut changed = original.clone();
    changed.function_mut(id(0)).unwrap().instructions[0].arguments[0] = PexValue::String(second);
    let result = changes(&original, &changed, false);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].category, "code");
    assert_ne!(result[0].before, result[0].after);
    assert!(result[0].before.as_ref().unwrap().len() < text.len());
}
