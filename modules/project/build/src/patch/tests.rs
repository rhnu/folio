//! Construct the host independently of the source compiler.
use folio_format_pex::{
    PexDebugFunctionInfo, PexDebugInfo, PexInstruction, PexOpcode, PexParameter, PexProperty,
    PexState, PexValue, PexVariable,
};

use super::*;
use crate::tests::support;

fn method(state: usize, function: usize) -> PexMemberId {
    PexMemberId {
        object: 0,
        kind: PexMemberKind::State { state, function },
    }
}

fn project() -> ResolvedProject {
    support::resolve(&support::fixture("ScriptName Context\n", "Context"))
}

fn host() -> PexFile {
    let mut file = PexFile::default();
    let empty = file.intern("").unwrap();
    let script = file.intern("Example").unwrap();
    let none = file.intern("None").unwrap();
    let int = file.intern("Int").unwrap();
    let notify = file.intern("OnUpdate").unwrap();
    let scene = file.intern("Scene").unwrap();
    let prop = file.intern("Cooldown").unwrap();
    let backing = file.intern("::Stored").unwrap();
    let count = file.intern("Count").unwrap();
    let handler = PexFunction {
        name: notify,
        return_type_name: none,
        documentation_string: file.intern("retained").unwrap(),
        user_flags: 0x40,
        is_global: false,
        is_native: false,
        parameters: vec![],
        locals: vec![],
        instructions: vec![PexInstruction::new(PexOpcode::Return, vec![PexValue::None]).unwrap()],
    };
    let add = PexFunction {
        name: file.intern("Add").unwrap(),
        parameters: vec![PexParameter {
            name: file.intern("0").unwrap(),
            type_name: int,
        }],
        ..handler.clone()
    };
    let mut other = handler.clone();
    other.name = file.intern("Other").unwrap();
    other.return_type_name = file.intern("MissingSdk").unwrap();
    file.objects.push(PexObject {
        name: script,
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: scene,
        variables: [count, backing]
            .into_iter()
            .map(|name| PexVariable {
                name,
                type_name: int,
                default_value: PexValue::Integer(10),
                user_flags: 0,
            })
            .collect(),
        properties: vec![PexProperty {
            name: prop,
            type_name: int,
            documentation_string: empty,
            user_flags: 0,
            is_readable: true,
            is_writable: true,
            is_auto: true,
            auto_var: Some(backing),
            read_function: None,
            write_function: None,
        }],
        states: vec![
            PexState {
                name: empty,
                functions: vec![handler.clone(), add, other],
            },
            PexState {
                name: scene,
                functions: vec![handler],
            },
        ],
    });
    file.debug_info = Some(PexDebugInfo {
        modification_time: 41,
        functions: [empty, scene]
            .into_iter()
            .map(|state_name| PexDebugFunctionInfo {
                object_name: script,
                state_name,
                function_name: notify,
                function_type: method(0, 0).kind.debug_type(),
                instruction_line_map: vec![42],
            })
            .collect(),
    });
    file
}

#[test]
fn binds_the_selected_state_to_existing_fields_and_preserves_other_bodies_and_lines() {
    let original = host();
    let target = method(1, 0);
    let patch = replace_member(
        &project(),
        &original,
        target,
        r"ScriptName Example
Event OnUpdate()
    UnknownImplementation()
EndEvent
State Scene
    Event OnUpdate()
        Cooldown = 5
        Add(Count)
    EndEvent
EndState
",
    )
    .unwrap();
    let body = patch.file.function(target).unwrap();
    let object = &original.objects[0];
    assert_eq!(body.instructions[0].opcode, PexOpcode::Assign);
    assert_eq!(
        body.instructions[0].arguments,
        [
            PexValue::Identifier(object.variables[1].name),
            PexValue::Integer(5)
        ]
    );
    let call = body
        .instructions
        .iter()
        .find(|op| op.opcode == PexOpcode::CallMethod)
        .unwrap();
    assert_eq!(
        call.variadic_arguments,
        [PexValue::Identifier(object.variables[0].name)]
    );
    assert_eq!(body.user_flags, 0x40);
    assert_eq!(patch.file.objects[0].states[0], object.states[0]);
    assert_eq!(patch.file.objects[0].variables, object.variables);
    assert_eq!(patch.file.objects[0].properties, object.properties);
    assert!(
        patch
            .file
            .string_table()
            .starts_with(original.string_table())
    );
    let info = patch.file.debug_info.as_ref().unwrap();
    assert_eq!(info.functions[0].instruction_line_map, [42]);
    assert_eq!(info.functions[1].instruction_line_map, [] as [u16; 0]);
    assert!(
        patch
            .diagnostics
            .iter()
            .any(|d| d.code == "pex.patch-debug-cleared")
    );
    assert!(patch.file.write_preserving().is_ok());
}

#[test]
fn a_bare_member_keeps_compiler_specific_parameter_slots_and_gets_new_locals() {
    let original = host();
    let target = method(0, 1);
    let patch = replace_member(
        &project(),
        &original,
        target,
        "Function Add(Int arg0)\nCount = arg0 + 2\nEndFunction",
    )
    .unwrap();
    let body = patch.file.function(target).unwrap();
    let base = original.function(target).unwrap();
    assert_eq!(body.parameters, base.parameters);
    assert_ne!(body.locals, [] as [folio_format_pex::PexLocal; 0]);
    let op = body
        .instructions
        .iter()
        .find(|instruction| instruction.opcode == PexOpcode::IAdd)
        .unwrap();
    assert_eq!(
        op.arguments[1],
        PexValue::Identifier(base.parameters[0].name)
    );
    assert_eq!(patch.file.debug_info, original.debug_info);
}

#[test]
fn getter_and_setter_are_independently_addressable() {
    let mut file = host();
    let prototype = file.function(method(0, 0)).unwrap().clone();
    let parameter = file.intern("value").unwrap();
    let prop = &mut file.objects[0].properties[0];
    prop.is_auto = false;
    prop.auto_var = None;
    prop.read_function = Some(PexFunction {
        name: prop.name,
        return_type_name: prop.type_name,
        ..prototype.clone()
    });
    prop.write_function = Some(PexFunction {
        name: prop.name,
        parameters: vec![PexParameter {
            name: parameter,
            type_name: prop.type_name,
        }],
        ..prototype
    });
    let get = PexMemberId {
        object: 0,
        kind: PexMemberKind::Getter { property: 0 },
    };
    let set = PexMemberId {
        object: 0,
        kind: PexMemberKind::Setter { property: 0 },
    };
    let patch = replace_member(
        &project(),
        &file,
        get,
        "Int Function Get()\nReturn 7\nEndFunction",
    )
    .unwrap();
    assert_eq!(
        patch.file.function(get).unwrap().instructions[0].arguments,
        [PexValue::Integer(7)]
    );
    assert_eq!(patch.file.function(set), file.function(set));
    let patch = replace_member(&project(),&file,set, "ScriptName Example\nInt Property Cooldown\nFunction Set(Int value)\nCount = value\nEndFunction\nEndProperty").unwrap();
    assert_eq!(
        patch.file.function(set).unwrap().instructions[0].opcode,
        PexOpcode::Assign
    );
    assert_eq!(patch.file.function(get), file.function(get));
}

#[test]
fn project_context_supplies_inherited_fields_and_calls_without_building_its_bodies() {
    let mut file = host();
    file.objects[0].parent_class_name = file.intern("Base").unwrap();
    let source = "Event OnUpdate()\nParent.Notify(Stored)\nEndEvent";
    assert!(replace_member(&project(), &file, method(1, 0), source).is_err());
    let base = support::resolve(&support::fixture(
        "ScriptName Base\nInt Stored\nFunction Notify(Int n)\nMissingBodyDependency()\nEndFunction\n",
        "Base",
    ));
    let patch = replace_member(&base, &file, method(1, 0), source).unwrap();
    let call = patch
        .file
        .function(method(1, 0))
        .unwrap()
        .instructions
        .iter()
        .find(|instruction| instruction.opcode == PexOpcode::CallParent)
        .unwrap();
    let [PexValue::Identifier(id)] = call.variadic_arguments.as_slice() else {
        panic!("expected field")
    };
    assert_eq!(patch.file.resolve_string(*id), Some("Stored"));
}

#[test]
fn papyrus_patch_uses_only_the_exported_interface_of_a_folio_parent() {
    let mut file = host();
    file.objects[0].parent_class_name = file.intern("Base").unwrap();
    let project = crate::tests::with_folio_sources(&[
        ("Parents", "script Base {} script Other {}"),
        (
            "Calls",
            "impl Base; export fn Notify(value: Int) {} pub fn Local(value: Int) {}",
        ),
    ]);
    let source = "Event OnUpdate()\nParent.Notify(Count)\nEndEvent";
    let patched = replace_member(&project, &file, method(1, 0), source).unwrap();
    assert!(
        patched
            .file
            .function(method(1, 0))
            .unwrap()
            .instructions
            .iter()
            .any(|instruction| instruction.opcode == PexOpcode::CallParent)
    );
    let private = source.replace("Notify", "Local");
    assert!(replace_member(&project, &file, method(1, 0), &private).is_err());
}

#[test]
fn patch_rejects_only_the_conflicting_folio_signature_and_reports_both_sites() {
    let mut file = host();
    file.objects[0].parent_class_name = file.intern("Base").unwrap();
    let source = "Event OnUpdate()\nParent.Notify(Count)\nEndEvent";
    for (parent, extra, code) in [
        (
            "",
            "impl Base;\nexport fn Notify(value: String) {}",
            "folio.duplicate-member",
        ),
        (
            "",
            "impl Base;\nexport fn notify(value: String) {}",
            "folio.abi-collision",
        ),
        (
            ": SuperBase",
            "script SuperBase;\nexport fn notify(value: Int) {}",
            "folio.abi-collision",
        ),
    ] {
        let base = format!(
            "script Base {parent} {{ export fn Notify(value: Int) {{}} export fn Safe(value: Int) {{}} }}"
        );
        let project = crate::tests::with_folio_sources(&[
            ("Parent", &base),
            ("Extra", extra),
            ("Other", "script Other { fn Broken() { Missing(); } }"),
        ]);
        let issues = replace_member(&project, &file, method(1, 0), source).unwrap_err();
        let issue = issues.iter().find(|issue| issue.code == code).unwrap();
        let at = issue.primary.unwrap().range;
        assert_eq!(&source[at.start..at.end], "Notify");
        assert!(issue.message.contains("src/Parent.folio:1:"));
        assert!(issue.message.contains("src/Extra.folio:2:"));
        let independent = source.replace("Notify", "Safe");
        replace_member(&project, &file, method(1, 0), &independent).unwrap();
    }
}

#[test]
fn papyrus_defaults_from_conflicting_declarations_cannot_enter_a_patch() {
    let file = host();
    let source = "Event OnUpdate()\nAdd()\nEndEvent";
    for (first, second) in [(12, 13), (13, 12)] {
        let script = format!(
            "ScriptName Example\nFunction Add(Int n={first})\nEndFunction\nFunction ADD(Int n={second})\nEndFunction\nEvent OnUpdate()\nEndEvent\n"
        );
        let project = support::resolve(&support::fixture(&script, "Example"));
        let issues = replace_member(&project, &file, method(1, 0), source).unwrap_err();
        let issue = issues
            .iter()
            .find(|issue| issue.code == "semantic.duplicate-member")
            .unwrap();
        let at = issue.primary.unwrap().range;
        assert_eq!(&source[at.start..at.end], "Add");
        assert!(issue.message.contains("src/Example.psc:2:"));
        assert!(issue.message.contains("src/Example.psc:4:"));
        replace_member(
            &project,
            &file,
            method(1, 0),
            "Event OnUpdate()\nCount = 1\nEndEvent",
        )
        .unwrap();
    }
}

#[test]
fn named_calls_cannot_use_a_signature_with_duplicate_parameter_names() {
    let file = host();
    let project = support::resolve(&support::fixture(
        "ScriptName Helpers\nFunction F(Int n = 1, Int N = 2) Global\nEndFunction\n",
        "Helpers",
    ));
    let source = "Event OnUpdate()\nHelpers.F(n = 7)\nEndEvent";
    let issues = replace_member(&project, &file, method(1, 0), source).unwrap_err();
    let issue = issues
        .iter()
        .find(|issue| issue.code == "semantic.duplicate-parameter")
        .unwrap();
    let at = issue.primary.unwrap().range;
    assert_eq!(&source[at.start..at.end], "F");
    assert_eq!(issue.message.matches("src/Helpers.psc:2:").count(), 2);
    replace_member(
        &project,
        &file,
        method(1, 0),
        "Event OnUpdate()\nCount = 1\nEndEvent",
    )
    .unwrap();
}

#[test]
fn matched_project_declarations_supply_defaults_but_do_not_override_the_host() {
    let file = host();
    let source = "Event OnUpdate()\nAdd()\nEndEvent";
    assert!(replace_member(&project(), &file, method(1, 0), source).is_err());
    let same = support::resolve(&support::fixture(
        "ScriptName Example\nFunction Add(Int n=12)\nEndFunction\nEvent OnUpdate()\nEndEvent\n",
        "Example",
    ));
    let patch = replace_member(&same, &file, method(1, 0), source).unwrap();
    let call = &patch.file.function(method(1, 0)).unwrap().instructions[0];
    assert_eq!(call.variadic_arguments, [PexValue::Integer(12)]);
    assert!(
        replace_member(
            &same,
            &file,
            method(1, 0),
            "Function OnUpdate()\nEndFunction"
        )
        .is_err()
    );
}

#[test]
fn invalid_targets_and_ambiguous_inputs_cannot_generate_a_patch() {
    let project = project();
    let mut file = host();
    let target = method(1, 0);
    let valid = "Event OnUpdate()\nEndEvent\n";
    for invalid in [
        "Function OnUpdate(Int extra)\nEndFunction",
        "Function OnUpdate() Global\nEndFunction",
        "Int Function OnUpdate()\nReturn 1\nEndFunction",
        "Event OnUpdate() Native",
        "ScriptName Example\nEvent OnUpdate()\nEndEvent",
        "ScriptName Other\nState Scene\nEvent OnUpdate()\nEndEvent\nEndState",
        "State Scene\nEvent OnUpdate()\nEndEvent\nEvent OnUpdate()\nEndEvent\nEndState",
        "Event OnUpdate()\nUnknownGlobal.Action()\nEndEvent",
    ] {
        assert!(
            replace_member(&project, &file, target, invalid).is_err(),
            "{invalid}"
        );
    }
    assert!(replace_member(&project, &file, method(4, 4), valid).is_err());
    file.function_mut(target).unwrap().is_native = true;
    assert!(replace_member(&project, &file, target, valid).is_err());
    file.function_mut(target).unwrap().is_native = false;
    let duplicate = file.function(target).unwrap().clone();
    file.objects[0].states[1].functions.push(duplicate);
    assert!(replace_member(&project, &file, target, valid).is_err());
}

#[test]
fn diagnostic_locations_point_into_the_original_fragment() {
    let src = "; edit\nEvent OnUpdate()\n  Nonexistent()\nEndEvent\n";
    let issues = replace_member(&project(), &host(), method(1, 0), src).unwrap_err();
    assert!(
        issues
            .iter()
            .filter_map(|issue| issue.primary)
            .any(|span| &src[span.range.start..span.range.end] == "Nonexistent")
    );
}

#[test]
fn patch_checks_invalid_parameters_on_the_selected_contract() {
    let mut file = host();
    file.objects[0].parent_class_name = file.intern("Base").unwrap();
    let project = crate::tests::with_folio_sources(&[(
        "Parent",
        "script Base; export fn Notify(n:Int, N:Int) {} export fn Independent(n:Int, m:Int) {}",
    )]);
    let source = "Event OnUpdate()\nParent.Notify(Count, 1)\nEndEvent";
    let issues = replace_member(&project, &file, method(1, 0), source).unwrap_err();
    assert!(
        issues
            .iter()
            .any(|issue| issue.code == "folio.abi-collision")
    );
    let independent = source.replace("Notify", "Independent");
    replace_member(&project, &file, method(1, 0), &independent).unwrap();
}
