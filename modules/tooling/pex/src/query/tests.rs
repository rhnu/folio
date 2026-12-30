//! Manually chosen byte offsets ensure selection never renumbers instructions.
use folio_format_declarations::{Member, MemberData, Parameter, ParameterDefault, Script};
use folio_format_pex::{PexLocal, PexState};

use super::*;

fn selected() -> PexMemberId {
    PexMemberId {
        object: 1,
        kind: PexMemberKind::State {
            state: 0,
            function: 0,
        },
    }
}

fn event_body(file: &mut PexFile) -> (Vec<PexLocal>, Vec<PexInstruction>) {
    let mut locals = Vec::new();
    let mut local = |name: &str, ty: &str| {
        let name = file.intern(name).unwrap();
        locals.push(PexLocal {
            name,
            type_name: file.intern(ty).unwrap(),
        });
        Value::Identifier(name)
    };
    let id = local("id", "Int");
    let plugin = local("plugin", "String");
    let form = local("tmpForm", "Form");
    let spell = local("tmpSpell", "Spell");
    let actor = local("target", "Actor");
    let sink = local("sink", "None");
    let flag = local("condition", "Bool");
    let mut ident = |name: &str| Value::Identifier(file.intern(name).unwrap());
    let game = ident("Game");
    let lookup = ident("GetFormFromFile");
    let by_id = ident("GetForm");
    let extended = ident("GetFormEx");
    let add = ident("AddSpell");
    let remove = ident("RemoveSpell");
    let this = ident("Self");
    let register = ident("RegisterForModEvent");
    let prop = ident("Count");
    let plugin_name = Value::String(file.intern("Example.esp").unwrap());
    let event = Value::String(file.intern("MyEvent").unwrap());
    let callback = Value::String(file.intern("HandleEvent").unwrap());
    let op = |kind, args| PexInstruction::new(kind, args).unwrap();
    let call = |kind, args, values| PexInstruction::new_variadic(kind, args, values).unwrap();
    let code = vec![
        op(Op::Assign, vec![id, Value::Integer(777)]),
        op(Op::Assign, vec![plugin, plugin_name]),
        call(Op::CallStatic, vec![game, lookup, form], vec![id, plugin]),
        op(Op::Cast, vec![spell, form]),
        call(
            Op::CallMethod,
            vec![add, actor, sink],
            vec![spell, Value::Bool(true)],
        ),
        call(Op::CallMethod, vec![remove, actor, sink], vec![spell]),
        call(
            Op::CallStatic,
            vec![game, extended, form],
            vec![Value::Integer(-1)],
        ),
        op(Op::JmpF, vec![flag, Value::Integer(2)]),
        op(Op::Assign, vec![id, Value::Integer(888)]),
        call(Op::CallStatic, vec![game, by_id, form], vec![id]),
        call(
            Op::CallMethod,
            vec![register, this, sink],
            vec![event, callback],
        ),
        op(Op::PropGet, vec![prop, this, id]),
        op(Op::PropSet, vec![prop, this, id]),
        op(Op::Return, vec![Value::None]),
        op(Op::Nop, vec![]),
    ];
    (locals, code)
}

fn fixture() -> PexInspection {
    let mut file = PexFile::default();
    let empty = file.intern("").unwrap();
    let none = file.intern("None").unwrap();
    let owner = file.intern("Sample").unwrap();
    let unrelated = file.intern("Unrelated").unwrap();
    let active = file.intern("Active").unwrap();
    let base = file.intern("Base").unwrap();
    let name = file.intern("OnUpdate").unwrap();
    let (locals, code) = event_body(&mut file);
    let body = PexFunction {
        name,
        return_type_name: none,
        documentation_string: empty,
        user_flags: 0,
        is_native: false,
        is_global: false,
        parameters: vec![],
        locals,
        instructions: code,
    };
    let object = |name, parent_class_name, state, function| PexObject {
        name,
        parent_class_name,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: empty,
        properties: vec![],
        variables: vec![],
        states: vec![PexState {
            name: state,
            functions: vec![function],
        }],
    };
    let first = PexFunction {
        locals: vec![],
        instructions: vec![PexInstruction::new(Op::Return, vec![Value::None]).unwrap()],
        ..body.clone()
    };
    file.objects = vec![
        object(unrelated, empty, empty, first),
        object(owner, base, active, body),
    ];
    PexInspection {
        file,
        errors: vec![],
        warnings: vec![],
        instruction_offsets: vec![
            vec![48],
            vec![
                108, 117, 125, 140, 149, 171, 193, 216, 220, 231, 246, 273, 290, 307, 310,
            ],
        ],
    }
}

#[test]
fn scoped_search_uses_original_ordinals_and_excludes_unrelated_objects_and_table_entries() {
    let fixture = fixture();
    let query = Query::new(&fixture, Some(&[selected()]));
    assert!(query.find(FindKind::Any, "unrelated").is_empty());
    assert!(query.find(FindKind::String, "unrelated").is_empty());
    for (kind, name) in [
        (FindKind::Script, "sample"),
        (FindKind::State, "active"),
        (FindKind::Member, "onupdate"),
        (FindKind::Opcode, "jumpf"),
        (FindKind::Property, "count"),
        (FindKind::String, "example.esp"),
        (FindKind::Constant, "0xFFFFFFFF"),
    ] {
        assert!(!query.find(kind, name).is_empty(), "{kind:?}");
    }
    let found = query.find(FindKind::Call, "actor.addspell");
    assert_eq!(found.len(), 1);
    let hit = &found[0];
    assert_eq!(hit.object.as_deref(), Some("Sample"));
    assert_eq!(hit.state.as_deref(), Some("Active"));
    assert_eq!(hit.member.as_deref(), Some("OnUpdate"));
    assert_eq!(hit.instruction, Some(4));
    assert_eq!(hit.offset, Some(149));
    assert!(
        Query::new(&fixture, Some(&[]))
            .find(FindKind::Any, "")
            .is_empty()
    );
}

#[test]
fn lookup_evidence_distinguishes_literals_assignments_and_unknown_joins() {
    let fixture = fixture();
    let query = Query::new(&fixture, None);
    let filter = RefFilter {
        kind: RefKind::Form,
        ..RefFilter::default()
    };
    let hits = query.refs(&filter);
    let known = hits
        .iter()
        .find(|hit| hit.value == "Game.GetFormFromFile")
        .unwrap();
    assert_eq!(known.plugin.as_deref(), Some("Example.esp"));
    assert_eq!(known.plugin_evidence, Some("inferred"));
    assert_eq!(known.form_id, Some(777));
    assert_eq!(known.form_evidence, Some("inferred"));
    let signed = hits
        .iter()
        .find(|hit| hit.value == "Game.GetFormEx")
        .unwrap();
    assert_eq!(signed.form_id, Some(u32::MAX));
    assert_eq!(signed.evidence, Some("literal"));
    let unknown = hits.iter().find(|hit| hit.value == "Game.GetForm").unwrap();
    assert_eq!(unknown.evidence, Some("unknown"));
    assert!(unknown.form_id.is_none());
    let filtered = RefFilter {
        kind: RefKind::Call,
        name: Some("Spell"),
        plugin: Some("example.ESP"),
        form_id: Some(777),
    };
    let actions = query.refs(&filtered);
    assert_eq!(actions.len(), 2);
    assert!(
        actions
            .iter()
            .all(|hit| hit.origin_instruction == Some(2) && hit.origin_offset == Some(125))
    );
    assert!(
        query
            .refs(&RefFilter {
                form_id: Some(888),
                ..filtered
            })
            .is_empty()
    );
}

#[test]
fn overwritten_spell_slots_no_longer_refer_to_the_previous_form() {
    let mut fixture = fixture();
    let body = fixture.file.function_mut(selected()).unwrap();
    let slot = body.instructions[3].arguments[0];
    body.instructions[4] = PexInstruction::new(Op::Assign, vec![slot, Value::None]).unwrap();
    let query = Query::new(&fixture, None);
    assert!(
        query
            .refs(&RefFilter {
                name: Some("RemoveSpell"),
                form_id: Some(777),
                ..RefFilter::default()
            })
            .is_empty()
    );
}

#[test]
fn property_reads_writes_and_event_arguments_have_their_own_sites() {
    let fixture = fixture();
    let query = Query::new(&fixture, None);
    for (kind, position) in [(RefKind::Read, 11), (RefKind::Write, 12)] {
        let values = query.refs(&RefFilter {
            kind,
            name: Some("Count"),
            ..RefFilter::default()
        });
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].instruction, Some(position));
    }
    let events = query.refs(&RefFilter {
        kind: RefKind::Event,
        name: Some("event"),
        ..RefFilter::default()
    });
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| event.instruction == Some(10) && event.evidence == Some("literal"))
    );
}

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

#[test]
fn checks_report_the_first_unreachable_instruction_and_explicit_infinite_loop() {
    let mut fixture = fixture();
    let issues = Query::new(&fixture, None).check();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].kind, "unreachable");
    assert_eq!(issues[0].offset, Some(310));
    let body = fixture.file.function_mut(selected()).unwrap();
    body.instructions[14] = PexInstruction::new(Op::Jmp, vec![Value::Integer(0)]).unwrap();
    body.instructions[13] = PexInstruction::new(Op::Jmp, vec![Value::Integer(1)]).unwrap();
    let issues = Query::new(&fixture, None).check();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].kind, "self-jump");
}
