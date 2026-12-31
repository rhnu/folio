//! Resolution, dispatch and argument checks for local calls and external dependencies.
use folio_format_declarations::{Member, MemberData, Parameter, ParameterDefault, Script};
use folio_format_pex::PexParameter;

use super::*;

fn game() -> Script {
    Script {
        name: "Game".into(),
        parent: None,
        documentation: None,
        is_native: false,
        flags: vec![],
        imports: vec![],
        states: vec![],
        source: None,
        members: vec![Member {
            name: "GetFormFromFile".into(),
            documentation: None,
            nullability: None,
            flags: vec![],
            data: MemberData::Function {
                return_type: Some("Form".into()),
                global: true,
                native: true,
                parameters: [("id", "Int"), ("plugin", "String")]
                    .into_iter()
                    .map(|(name, ty)| Parameter {
                        name: name.into(),
                        ty: ty.into(),
                        default: ParameterDefault::Required,
                    })
                    .collect(),
            },
        }],
    }
}

#[test]
fn state_dispatch_does_not_require_a_parent_callback() {
    let mut example = fixture();
    let ident = |file: &mut PexFile, name: &str| Value::Identifier(file.intern(name).unwrap());
    let owner = ident(&mut example.file, "self");
    let dest = ident(&mut example.file, "::NoneVar");
    let mut call = |name: &str, arguments| {
        PexInstruction::new_variadic(
            Op::CallMethod,
            vec![ident(&mut example.file, name), owner, dest],
            arguments,
        )
        .unwrap()
    };
    let instructions = vec![
        call("onEndState", vec![]),
        call("OnBeginState", vec![]),
        call("OnBeginState", vec![Value::Integer(1)]),
        call("Unrelated", vec![]),
    ];
    example.file.function_mut(selected()).unwrap().instructions = instructions;
    let hits = Query::new(&example, None).deps(&DependencyIndex::new(Some(&[])));
    let calls = hits
        .iter()
        .filter(|hit| hit.kind == "call")
        .map(|hit| (hit.instruction, hit.status))
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [
            (Some(2), Some("signature-mismatch")),
            (Some(3), Some("missing"))
        ]
    );
}

#[test]
fn implicit_state_calls_check_receiver_arguments_and_result_slots() {
    let mut input = fixture();
    let mut ident = |name: &str| Value::Identifier(input.file.intern(name).unwrap());
    let this = ident("Self");
    let sink = ident("::NoneVar");
    let number = ident("id");
    let string = ident("plugin");
    let unknown = ident("notDeclared");
    let mut call = |name: &str, receiver, dest, args| {
        PexInstruction::new_variadic(Op::CallMethod, vec![ident(name), receiver, dest], args)
            .unwrap()
    };
    let code = vec![
        call("GetState", this, string, vec![]),
        call("GotoState", this, sink, vec![string]),
        call("GetState", this, number, vec![]),
        call("GotoState", this, sink, vec![number]),
        call("OnEndState", this, number, vec![]),
        call("GetState", number, string, vec![]),
        call("GotoState", this, sink, vec![unknown]),
    ];
    input.file.function_mut(selected()).unwrap().instructions = code;
    let hits = Query::new(&input, Some(&[selected()])).deps(&DependencyIndex::new(None));
    let errors = hits
        .iter()
        .filter(|h| h.kind == "call")
        .map(|h| (h.instruction, h.status))
        .collect::<Vec<_>>();
    assert_eq!(
        errors,
        [
            (Some(2), Some("signature-mismatch")),
            (Some(3), Some("signature-mismatch")),
            (Some(4), Some("signature-mismatch")),
            (Some(5), Some("signature-mismatch")),
            (Some(6), Some("unknown")),
        ]
    );
}

#[test]
fn local_calls_check_dispatch_arguments_and_result_even_outside_the_selection() {
    let mut input = fixture();
    let mut id = |name: &str| input.file.intern(name).unwrap();
    let empty = id("");
    let int = id("Int");
    let read = PexFunction {
        name: id("Read"),
        return_type_name: int,
        documentation_string: empty,
        user_flags: 0,
        is_native: true,
        is_global: false,
        parameters: vec![PexParameter {
            name: id("number"),
            type_name: int,
        }],
        locals: vec![],
        instructions: vec![],
    };
    let receiver = Value::Identifier(id("Self"));
    let owner = Value::Identifier(id("sample"));
    let method = Value::Identifier(id("READ"));
    let number = Value::Identifier(id("id"));
    let string = Value::Identifier(id("plugin"));
    let unknown = Value::Identifier(id("inherited"));
    let call = |dest, args| {
        PexInstruction::new_variadic(Op::CallMethod, vec![method, receiver, dest], args).unwrap()
    };
    let argument = Value::Integer(3);
    input.file.function_mut(selected()).unwrap().instructions = vec![
        call(number, vec![argument]),
        PexInstruction::new_variadic(Op::CallStatic, vec![owner, method, number], vec![argument])
            .unwrap(),
        call(number, vec![]),
        call(number, vec![string]),
        call(string, vec![argument]),
        call(number, vec![unknown]),
        call(Value::None, vec![argument]),
    ];
    input.file.objects[1].states.push(PexState {
        name: empty,
        functions: vec![read.clone()],
    });
    let issues = |input: &PexInspection| {
        Query::new(input, Some(&[selected()]))
            .deps(&DependencyIndex::new(None))
            .into_iter()
            .filter(|hit| hit.kind == "call")
            .map(|hit| (hit.instruction, hit.status))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        issues(&input),
        [
            (Some(1), Some("signature-mismatch")),
            (Some(2), Some("signature-mismatch")),
            (Some(3), Some("signature-mismatch")),
            (Some(4), Some("signature-mismatch")),
            (Some(5), Some("unknown")),
        ]
    );
    // A conflicting state body cannot be hidden by a compatible empty state.
    let mut other = read;
    other.is_native = false;
    other.parameters[0].type_name = input.file.intern("String").unwrap();
    input.file.objects[1].states[0].functions.push(other);
    assert_eq!(issues(&input)[0], (Some(0), Some("signature-mismatch")));
}

#[test]
fn local_and_implicit_call_issues_keep_inherited_receiver_evidence() {
    let mut input = fixture();
    let peer = Value::Identifier(input.file.intern("peer").unwrap());
    let calls = ["OnUpdate", "OnBeginState"].map(|name| {
        let method = Value::Identifier(input.file.intern(name).unwrap());
        PexInstruction::new_variadic(
            Op::CallMethod,
            vec![method, peer, Value::None],
            vec![Value::Integer(1)],
        )
        .unwrap()
    });
    input.file.function_mut(selected()).unwrap().instructions = Vec::from(calls);
    let base: Script = serde_json::from_str(
        r#"{"name":"Base","members":[{"kind":"variable","name":"Peer","ty":"Sample"}]}"#,
    )
    .unwrap();
    let index = DependencyIndex::new(Some(&[Candidate {
        source: "SDK",
        script: &base,
    }]));
    let issues = Query::new(&input, Some(&[selected()]))
        .deps(&index)
        .into_iter()
        .filter(|hit| hit.kind == "call")
        .collect::<Vec<_>>();
    assert_eq!(issues.len(), 2);
    for issue in issues {
        assert_eq!(issue.status, Some("signature-mismatch"));
        assert_eq!(issue.evidence, Some("inferred"));
        let detail = issue.detail.unwrap();
        assert!(detail.contains("Base.Peer") && detail.contains("arguments"));
    }
}

#[test]
fn inherited_fields_supply_receiver_argument_and_return_types() {
    let mut input = fixture();
    let mut ident = |name: &str| Value::Identifier(input.file.intern(name).unwrap());
    let method = ident("Use");
    let receiver = ident("Service");
    let count = ident("count");
    let target = ident("Result");
    let call =
        PexInstruction::new_variadic(Op::CallMethod, vec![method, receiver, target], vec![count])
            .unwrap();
    input.file.function_mut(selected()).unwrap().instructions = vec![call];
    let base: Script = serde_json::from_str(
        r#"{"name":"Base","members":[
        {"kind":"variable","name":"Service","ty":"Api"},
        {"kind":"variable","name":"Count","ty":"Int"},
        {"kind":"variable","name":"Result","ty":"Bool"}
    ]}"#,
    )
    .unwrap();
    let api: Script = serde_json::from_str(
        r#"{"name":"Api","members":[
        {"kind":"function","name":"Use","return_type":"Bool","parameters":[{"name":"n","ty":"Int"}]}
    ]}"#,
    )
    .unwrap();
    let check = |scripts: &[&Script]| {
        let candidates = scripts
            .iter()
            .map(|script| Candidate {
                source: "SDK",
                script,
            })
            .collect::<Vec<_>>();
        Query::new(&input, Some(&[selected()]))
            .deps(&DependencyIndex::new(Some(&candidates)))
            .into_iter()
            .find(|h| h.kind == "call")
            .unwrap()
    };
    let resolved = check(&[&base, &api]);
    assert_eq!(resolved.status, Some("resolved"));
    assert!(resolved.detail.unwrap().contains("field Base.Service"));
    assert_eq!(check(&[&base, &base, &api]).status, Some("unknown"));
    for index in [1, 2] {
        let mut changed = base.clone();
        let MemberData::Variable { ty, .. } = &mut changed.members[index].data else {
            unreachable!()
        };
        *ty = "String".into();
        assert_eq!(check(&[&changed, &api]).status, Some("signature-mismatch"));
    }
}

#[test]
fn inherited_auto_receiver_needs_an_unambiguous_property_and_no_local_slot() {
    let mut fixture = fixture();
    let name = fixture.file.intern("::Alarm_Sound_VAR").unwrap();
    let play = fixture.file.intern("Play").unwrap();
    let body = fixture.file.function_mut(selected()).unwrap();
    let sink = body.instructions[4].arguments[2];
    body.instructions[4] = PexInstruction::new_variadic(
        Op::CallMethod,
        vec![Value::Identifier(play), Value::Identifier(name), sink],
        vec![],
    )
    .unwrap();
    let base: Script =
        serde_json::from_str(r#"{"name":"Base","parent":"Trap","members":[]}"#).unwrap();
    let trap: Script = serde_json::from_str(
        r#"{"name":"Trap","members":[
        {"kind":"property","name":"Alarm_Sound","ty":"Sound","access":{"kind":"auto"}}
    ]}"#,
    )
    .unwrap();
    let sound: Script = serde_json::from_str(
        r#"{"name":"Sound","members":[
        {"kind":"function","name":"Play","global":false,"native":true,"parameters":[]}
    ]}"#,
    )
    .unwrap();
    let resolve = |file: &PexInspection, scripts: &[&Script]| {
        let candidates = scripts
            .iter()
            .map(|script| Candidate {
                source: "SDK",
                script,
            })
            .collect::<Vec<_>>();
        Query::new(file, Some(&[selected()]))
            .deps(&DependencyIndex::new(Some(&candidates)))
            .into_iter()
            .find(|hit| hit.instruction == Some(4))
            .unwrap()
    };
    let hit = resolve(&fixture, &[&base, &trap, &sound]);
    assert_eq!(hit.value, "Sound.Play");
    assert_eq!(hit.status, Some("resolved"));
    assert_eq!(hit.evidence, Some("inferred"));
    assert!(hit.detail.unwrap().contains("Trap.Alarm_Sound"));
    assert_eq!(
        resolve(&fixture, &[&base, &trap, &trap, &sound]).status,
        Some("unknown")
    );
    let ty = fixture.file.intern("OtherReceiver").unwrap();
    fixture
        .file
        .function_mut(selected())
        .unwrap()
        .locals
        .push(PexLocal {
            name,
            type_name: ty,
        });
    let shadow = resolve(&fixture, &[&base, &trap, &sound]);
    assert_eq!(shadow.value, "OtherReceiver.Play");
    assert_eq!(shadow.status, Some("missing"));
}

#[test]
fn call_verification_uses_the_inspected_parent_and_keeps_missing_evidence_unknown() {
    let mut input = fixture();
    let this = Value::Identifier(input.file.intern("Self").unwrap());
    input.file.function_mut(selected()).unwrap().instructions[2].variadic_arguments[0] = this;
    let mut api = game();
    let MemberData::Function { parameters, .. } = &mut api.members[0].data else {
        unreachable!()
    };
    parameters[0].ty = "Actor".into();
    let check = |input: &PexInspection, api: &Script, others: &[&Script]| {
        let candidates = std::iter::once(api)
            .chain(others.iter().copied())
            .map(|script| Candidate {
                source: "SDK",
                script,
            })
            .collect::<Vec<_>>();
        Query::new(input, Some(&[selected()]))
            .deps(&DependencyIndex::new(Some(&candidates)))
            .into_iter()
            .find(|hit| hit.instruction == Some(2))
            .unwrap()
            .status
    };
    let base: Script =
        serde_json::from_str(r#"{"name":"Base","parent":"Actor","members":[]}"#).unwrap();
    let cycle: Script =
        serde_json::from_str(r#"{"name":"Base","parent":"Sample","members":[]}"#).unwrap();
    assert_eq!(check(&input, &api, &[]), Some("unknown"));
    assert_eq!(check(&input, &api, &[&base]), Some("resolved"));
    assert_eq!(check(&input, &api, &[&base, &base]), Some("unknown"));
    assert_eq!(check(&input, &api, &[&cycle]), Some("unknown"));
    input.file.objects[1].parent_class_name = input.file.intern("").unwrap();
    assert_eq!(check(&input, &api, &[]), Some("signature-mismatch"));
    input.file.objects[1].parent_class_name = input.file.intern("Actor").unwrap();
    assert_eq!(check(&input, &api, &[]), Some("resolved"));
    let MemberData::Function { return_type, .. } = &mut api.members[0].data else {
        unreachable!()
    };
    *return_type = Some("Spell".into());
    assert_eq!(check(&input, &api, &[]), Some("unknown"));
    input.file.objects[1].parent_class_name = input.file.intern("Absent").unwrap();
    input.file.function_mut(selected()).unwrap().instructions[2].variadic_arguments[1] =
        Value::Bool(false);
    assert_eq!(check(&input, &api, &[]), Some("signature-mismatch"));
}

#[test]
fn dependency_status_uses_supplied_declarations_and_never_picks_a_duplicate() {
    let fixture = fixture();
    let query = Query::new(&fixture, None);
    let mut game = game();
    let lookup = |deps: Option<&[Candidate<'_>]>| {
        query
            .deps(&DependencyIndex::new(deps))
            .into_iter()
            .find(|hit| hit.value == "Game.GetFormFromFile")
            .unwrap()
    };
    assert_eq!(lookup(None).status, Some("unprovided"));
    assert_eq!(lookup(Some(&[])).status, Some("missing"));
    let one = Candidate {
        source: "one",
        script: &game,
    };
    let two = Candidate {
        source: "two",
        script: &game,
    };
    assert_eq!(lookup(Some(&[one])).status, Some("resolved"));
    let both = lookup(Some(&[two, one]));
    assert_eq!(both.status, Some("ambiguous"));
    assert_eq!(both.candidates, ["one", "two"]);
    let MemberData::Function { parameters, .. } = &mut game.members[0].data else {
        unreachable!()
    };
    parameters[0].ty = "Bool".into();
    let wrong = lookup(Some(&[Candidate {
        source: "wrong",
        script: &game,
    }]));
    assert_eq!(wrong.status, Some("signature-mismatch"));
    let dependencies = query.deps(&DependencyIndex::new(None));
    assert!(
        dependencies
            .iter()
            .any(|item| item.kind == "parent" && item.value == "Base")
    );
    assert!(
        dependencies
            .iter()
            .any(|item| item.kind == "type" && item.value == "Actor")
    );
}
