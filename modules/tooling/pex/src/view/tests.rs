use folio_format_pex::{
    PexDebugFunctionInfo, PexDebugFunctionType, PexDebugInfo, PexFunction, PexInstruction,
    PexObject, PexOpcode, PexState,
};

use super::*;

fn example() -> PexInspection {
    let mut file = PexFile::default();
    let empty = file.intern("").unwrap();
    let owner = file.intern("Timer").unwrap();
    let state = file.intern("Scene").unwrap();
    let name = file.intern("Update").unwrap();
    let result = file.intern("None").unwrap();
    let function = PexFunction {
        name,
        return_type_name: result,
        documentation_string: empty,
        user_flags: 0,
        is_global: false,
        is_native: false,
        parameters: vec![],
        locals: vec![],
        instructions: vec![
            PexInstruction::new(
                PexOpcode::JmpT,
                vec![PexValue::Bool(true), PexValue::Integer(2)],
            )
            .unwrap(),
            PexInstruction::new(PexOpcode::Jmp, vec![PexValue::Integer(-1)]).unwrap(),
        ],
    };
    file.objects.push(PexObject {
        name: owner,
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: state,
        variables: vec![],
        properties: vec![],
        states: vec![
            PexState {
                name: empty,
                functions: vec![function.clone()],
            },
            PexState {
                name: state,
                functions: vec![function],
            },
        ],
    });
    file.debug_info = Some(PexDebugInfo {
        modification_time: 21,
        functions: vec![PexDebugFunctionInfo {
            object_name: owner,
            state_name: state,
            function_name: name,
            function_type: PexDebugFunctionType::Normal,
            instruction_line_map: vec![301, 303],
        }],
    });
    PexInspection {
        file,
        warnings: vec![],
        errors: vec![],
        instruction_offsets: vec![vec![71, 79], vec![127, 135]],
    }
}

#[test]
fn filtering_retains_original_locations_and_legal_exit_labels() {
    let example = example();
    let id = PexMemberId {
        object: 0,
        kind: PexMemberKind::State {
            state: 1,
            function: 0,
        },
    };
    let view = dump(&example, &[], &[0], Some(&[id]), false);
    assert!(view.tables.is_none());
    assert_eq!(view.functions.len(), 1);
    let f = &view.functions[0];
    assert_eq!(f.member, "Scene.Update");
    assert_eq!(f.ordinal, 1);
    assert_eq!(f.instructions[0].offset, Some(127));
    assert_eq!(f.instructions[0].line, Some(301));
    assert_eq!(f.instructions[0].target, Some(2));
    assert!(f.exit_label.is_some());
    assert!(f.instructions[0].label.is_some());
    assert_eq!(f.instructions[1].target, Some(0));
}

#[test]
fn duplicate_debug_records_are_visible_but_never_attached_by_guessing() {
    let mut example = example();
    let debug = example.file.debug_info.as_mut().unwrap();
    debug.functions.push(PexDebugFunctionInfo {
        instruction_line_map: vec![401, 402],
        ..debug.functions[0].clone()
    });
    let view = dump(&example, &[], &[0], None, true);
    assert_eq!(view.tables.unwrap().debug.len(), 2);
    for f in view.functions {
        assert_eq!(f.debug, None);
        assert!(f.instructions.iter().all(|op| op.line.is_none()));
    }
}
