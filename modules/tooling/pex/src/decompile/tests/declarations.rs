use folio_format_pex::PexVariable;

use super::*;

fn property(file: &mut PexFile, name: &str, ty: &str) -> PexProperty {
    PexProperty {
        name: intern(file, name),
        type_name: intern(file, ty),
        documentation_string: intern(file, ""),
        user_flags: 0,
        is_readable: true,
        is_writable: false,
        is_auto: false,
        auto_var: None,
        read_function: None,
        write_function: None,
    }
}

#[test]
fn property_names_replace_nonstandard_backing_storage_and_retain_flags() {
    let mut file = empty_script();
    let mut prop = property(&mut file, "Size", "Int");
    prop.is_auto = true;
    prop.is_writable = true;
    prop.auto_var = Some(intern(&mut file, "customStorage"));
    prop.user_flags = 1;
    let storage = PexVariable {
        name: file.push_string("CUSTOMSTORAGE").unwrap(),
        type_name: prop.type_name,
        user_flags: 2,
        default_value: Integer(4),
    };
    file.objects[0].user_flags = 2;
    file.objects[0].properties.push(prop);
    file.objects[0].variables.push(storage);
    let mut f = function(&mut file, "Current", "Int");
    f.instructions
        .push(op(Op::Return, [id(&mut file, "customStorage")]));
    let text = single(&mut file, f);
    assert!(
        text.contains("Int Property Size = 4 Auto Hidden Conditional"),
        "{text}"
    );
    assert!(text.contains("Return Size"));
    assert!(!text.to_ascii_lowercase().contains("customstorage"));
}

#[test]
fn constant_and_manual_getters_and_a_standalone_setter_keep_their_shapes() {
    let mut file = empty_script();
    let mut fixed = property(&mut file, "Maximum", "Int");
    let mut getter = function(&mut file, "Maximum", "Int");
    getter.instructions.push(op(Op::Return, [Integer(20)]));
    fixed.read_function = Some(getter);
    let mut prop = property(&mut file, "Amount", "Int");
    prop.is_writable = true;
    let mut getter = function(&mut file, "Amount", "Int");
    getter
        .instructions
        .push(op(Op::Return, [id(&mut file, "stored")]));
    let mut setter = function(&mut file, "Amount", "None");
    let arg = parameter(&mut file, &mut setter, "newValue", "Int");
    setter
        .instructions
        .push(op(Op::Assign, [id(&mut file, "stored"), arg]));
    prop.read_function = Some(getter);
    prop.write_function = Some(setter);
    let storage = PexVariable {
        name: intern(&mut file, "stored"),
        type_name: prop.type_name,
        user_flags: 0,
        default_value: Value::None,
    };
    file.objects[0].variables.push(storage);
    file.objects[0].properties.extend([fixed, prop]);
    let all = source(&file, DecompileOptions::default());
    assert!(
        all.source
            .contains("Int Property Maximum = 20 AutoReadOnly")
    );
    assert!(all.source.contains("Int Function Get()"));
    assert!(all.source.contains("EndProperty"));
    assert_eq!(all.mappings[0].member, "Maximum.Get");
    let member = PexMemberId {
        object: 0,
        kind: PexMemberKind::Setter { property: 1 },
    };
    let only = source(
        &file,
        DecompileOptions {
            member: Some(member),
            ..Default::default()
        },
    );
    assert!(only.source.starts_with("Function Set(Int newValue)"));
    assert!(only.source.contains("stored = newValue"));
    assert!(!only.source.contains("EndProperty"));
    assert_eq!(only.mappings[0].member, "Amount.Set");
}

#[test]
fn declaration_hints_restore_a_matching_override_without_guessing_from_names() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let mut event = function(&mut file, "OnChange", "None");
    parameter(&mut file, &mut event, "value", "Int");
    let mut method = function(&mut file, "OnDemand", "None");
    parameter(&mut file, &mut method, "amount", "Int");
    let mut hidden = function(&mut file, "OnAnother", "None");
    parameter(&mut file, &mut hidden, "amount", "Float");
    file.objects[0].states[0]
        .functions
        .extend([event, method, hidden]);
    let base: Script = serde_json::from_str(r#"{"name":"Base","members":[
        {"kind":"event","name":"OnChange","parameters":[{"name":"value","ty":"Int","default":{"kind":"literal","value":"8"}}]}
    ]}"#).unwrap();
    let own: Script = serde_json::from_str(r#"{"name":"demo","parent":"Base","members":[
        {"kind":"function","name":"OnDemand","parameters":[{"name":"amount","ty":"int","default":{"kind":"literal","value":"12"}}]},
        {"kind":"event","name":"OnAnother","parameters":[{"name":"amount","ty":"Int"}]}
    ]}"#).unwrap();
    let declared = [&base, &own].into_iter().collect();
    let result = source(
        &file,
        DecompileOptions {
            declarations: Some(&declared),
            ..Default::default()
        },
    );
    assert!(result.source.contains("Event OnChange(Int value = 8)"));
    assert!(
        result
            .warnings
            .iter()
            .any(|s| s.contains("Base") && s.contains("default"))
    );
    assert!(result.source.contains("Function OnDemand(Int amount = 12)"));
    assert!(result.source.contains("Function OnAnother(Float amount)"));
    assert!(result.warnings.iter().any(|s| s.contains("event")));
}

#[test]
fn default_recovery_checks_decoded_names_before_borrowing_any_argument() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Change", "None");
    parameter(&mut file, &mut f, "::folio_arg0_X", "Int");
    parameter(&mut file, &mut f, "y", "Int");
    file.objects[0].states[0].functions.push(f);
    let mut hint: Script = serde_json::from_str(
        r#"{"name":"Demo","members":[
        {"kind":"event","name":"Change","parameters":[
            {"name":"y","ty":"Int","default":{"kind":"literal","value":"10"}},
            {"name":"x","ty":"Int","default":{"kind":"literal","value":"20"}}
        ]}
    ]}"#,
    )
    .unwrap();
    let recover = |file: &PexFile, hint: &Script| {
        let declarations = [hint].into_iter().collect();
        source(
            file,
            DecompileOptions {
                declarations: Some(&declarations),
                ..Default::default()
            },
        )
    };
    let stale = recover(&file, &hint);
    assert!(
        stale.source.contains("Event Change(Int X, Int y)"),
        "{}",
        stale.source
    );
    assert!(stale.warnings.iter().any(|w| w.contains("defaults")));
    let folio_format_declarations::MemberData::Event { parameters, .. } = &mut hint.members[0].data
    else {
        unreachable!();
    };
    parameters.swap(0, 1);
    let matching = recover(&file, &hint);
    assert!(
        matching
            .source
            .contains("Event Change(Int X = 20, Int y = 10)")
    );
    let slot = intern(&mut file, "1");
    file.objects[0].states[0].functions[0].parameters[1].name = slot;
    assert!(recover(&file, &hint).source.contains("Int arg1 = 10"));
}

#[test]
fn unresolved_callable_kind_does_not_discard_known_parameter_defaults() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let mut event = function(&mut file, "Change", "None");
    for name in ["required", "known", "unknown"] {
        parameter(&mut file, &mut event, name, "Int");
    }
    file.objects[0].states[0].functions.push(event);
    let own: Script = serde_json::from_str(
        r#"{"name":"Demo","parent":"Base","members":[
        {"kind":"unknown-callable","name":"Change","parameters":[
            {"name":"required","ty":"Int"},
            {"name":"known","ty":"Int","default":{"kind":"literal","value":"7"}},
            {"name":"unknown","ty":"Int","default":{"kind":"unknown"}}
        ]}
    ]}"#,
    )
    .unwrap();
    let parent: Script = serde_json::from_str(
        r#"{"name":"Base","members":[
        {"kind":"event","name":"Change","parameters":[
            {"name":"required","ty":"Int","default":{"kind":"literal","value":"1"}},
            {"name":"known","ty":"Int","default":{"kind":"literal","value":"8"}},
            {"name":"unknown","ty":"Int","default":{"kind":"literal","value":"9"}}
        ]}
    ]}"#,
    )
    .unwrap();
    for (scripts, keyword) in [(vec![&own], "Function"), (vec![&own, &parent], "Event")] {
        let declarations = scripts.into_iter().collect();
        let result = source(
            &file,
            DecompileOptions {
                declarations: Some(&declarations),
                ..Default::default()
            },
        );
        assert!(
            result.source.contains(&format!(
                "{keyword} Change(Int required, Int known = 7, Int unknown)"
            )),
            "{}",
            result.source
        );
        assert!(result.warnings.iter().any(|w| w.contains("defaults")));
        assert_eq!(
            result.warnings.iter().any(|w| w.contains("distinguish")),
            keyword == "Function"
        );
    }
}

#[test]
fn conflicting_parent_providers_do_not_infer_a_default_or_event_by_input_order() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let mut method = function(&mut file, "Change", "None");
    parameter(&mut file, &mut method, "value", "Int");
    file.objects[0].states[0].functions.push(method);
    let event: Script = serde_json::from_str(r#"{"name":"Base","members":[
        {"kind":"event","name":"Change","parameters":[{"name":"value","ty":"Int","default":{"kind":"literal","value":"8"}}]}
    ]}"#).unwrap();
    let other: Script = serde_json::from_str(r#"{"name":"BASE","members":[]}"#).unwrap();
    for scripts in [[&event, &other], [&other, &event]] {
        let declarations = scripts.into_iter().collect();
        let result = source(
            &file,
            DecompileOptions {
                declarations: Some(&declarations),
                ..Default::default()
            },
        );
        assert!(result.source.contains("Function Change(Int value)"));
        assert!(
            result
                .warnings
                .iter()
                .any(|s| s.contains("multiple") && s.contains("Base"))
        );
    }
}

#[test]
fn generated_state_methods_require_the_exact_behavior() {
    let mut file = empty_script();
    let mut getter = function(&mut file, "GetState", "String");
    let slot = id(&mut file, "::State");
    getter.instructions.push(op(Op::Return, [slot]));
    let mut goto = function(&mut file, "GotoState", "None");
    let arg = parameter(&mut file, &mut goto, "nextState", "String");
    let sink = local(&mut file, &mut goto, "::NoneVar", "None");
    goto.instructions = vec![
        call(&mut file, "onEndState", sink, vec![]),
        op(Op::Assign, [slot, arg]),
        call(&mut file, "onBeginState", sink, vec![]),
    ];
    let callback = function(&mut file, "OnBeginState", "None");
    let state = intern(&mut file, "Ready");
    file.objects[0].states[0].functions.extend([getter, goto]);
    file.objects[0].states.push(PexState {
        name: state,
        functions: vec![callback],
    });
    file.objects[0].auto_state_name = state;
    let result = source(&file, DecompileOptions::default());
    assert!(result.source.contains("Auto State Ready"));
    assert!(result.source.contains("Event OnBeginState()"));
    assert!(!result.source.contains("Function GetState"));
    assert!(!result.source.contains("Function GotoState"));
    file.objects[0].states[0].functions[1]
        .instructions
        .swap(0, 2);
    let result = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!result.complete);
    assert!(result.source.contains("onEndState"));
    assert!(result.source.contains("onBeginState"));
}

#[test]
fn positional_parameter_aliases_preserve_later_named_arguments() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Sum", "Int");
    let alias = parameter(&mut file, &mut f, "::not_a_name", "Int");
    let valid = parameter(&mut file, &mut f, "arg0", "Int");
    let sum = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![op(Op::IAdd, [sum, alias, valid]), op(Op::Return, [sum])];
    let text = single(&mut file, f);
    let generated = text
        .lines()
        .find_map(|line| {
            line.strip_prefix("Int Function Sum(Int ")?
                .strip_suffix(", Int arg0)")
        })
        .expect("the second parameter retains its label");
    assert!(!generated.eq_ignore_ascii_case("arg0"));
    assert!(
        text.contains(&format!("Return {generated} + arg0")),
        "{text}"
    );
}

#[test]
fn frame_aliases_cannot_capture_static_call_qualifiers() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Run", "None");
    parameter(&mut file, &mut f, "0", "Int");
    let variable = local(&mut file, &mut f, "utility", "Other");
    let method = id(&mut file, "Start");
    f.instructions = vec![
        op(Op::Assign, [variable, Value::None]),
        op(
            Op::CallStatic,
            [id(&mut file, "Utility"), method, Value::None],
        ),
        op(Op::CallStatic, [id(&mut file, "Arg0"), method, Value::None]),
    ];
    let text = single(&mut file, f);
    let alias = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("Other "))
        .unwrap();
    assert!(!alias.eq_ignore_ascii_case("utility"));
    assert!(text.contains(&format!("{alias} = None")));
    assert!(!text.to_ascii_lowercase().contains("run(int arg0)"));
    assert!(text.contains("Utility.Start()"));
    assert!(text.contains("Arg0.Start()"));
}

#[test]
fn static_calls_report_unrepresentable_label_or_member_collisions() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Run", "None");
    parameter(&mut file, &mut f, "::folio_arg0_utility", "Other");
    f.instructions.push(op(
        Op::CallStatic,
        [
            id(&mut file, "Utility"),
            id(&mut file, "Start"),
            Value::None,
        ],
    ));
    file.objects[0].states[0].functions.push(f);
    let partial = |file: &PexFile| {
        let output = decompile(file, &DecompileOptions::default()).unwrap();
        assert!(!output.complete);
        assert!(output.source.contains("CALLSTATIC Utility Start"));
    };
    partial(&file);
    file.objects[0].states[0].functions[0].parameters.clear();
    let callable = function(&mut file, "utility", "None");
    file.objects[0].states[0].functions.push(callable);
    partial(&file);
    let callable = file.objects[0].states[0].functions.pop().unwrap();
    let state = intern(&mut file, "Ready");
    file.objects[0].states.push(PexState {
        name: state,
        functions: vec![callable],
    });
    let output = source(&file, DecompileOptions::default());
    assert!(output.source.contains("Utility.Start()"));
}

#[test]
fn decoded_parameter_sharing_a_field_name_preserves_the_argument_label() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Add", "Int");
    let arg = parameter(&mut file, &mut f, "::folio_arg0_Count", "Int");
    let field = PexVariable {
        name: intern(&mut file, "count"),
        type_name: intern(&mut file, "Int"),
        user_flags: 0,
        default_value: Integer(0),
    };
    let sum = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![
        op(Op::IAdd, [sum, Identifier(field.name), arg]),
        op(Op::Return, [sum]),
    ];
    file.objects[0].variables.push(field);
    let text = single(&mut file, f);
    assert!(text.contains("Function Add(Int Count)"));
    assert!(text.contains("Return Self.count + Count"), "{text}");
}

#[test]
fn inherited_auto_storage_can_bypass_a_parameter_but_not_a_child_field() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let shadow = PexVariable {
        name: intern(&mut file, "Count"),
        type_name: intern(&mut file, "Int"),
        user_flags: 0,
        default_value: Value::None,
    };
    let mut f = function(&mut file, "Read", "Int");
    parameter(&mut file, &mut f, "count", "Int");
    f.instructions
        .push(op(Op::Return, [id(&mut file, "::Count_var")]));
    file.objects[0].states[0].functions.push(f);
    let inferred = source(&file, DecompileOptions::default());
    assert!(inferred.source.contains("Return Self.Count"));
    assert!(
        inferred
            .warnings
            .iter()
            .any(|w| w.contains("backing slots"))
    );
    let base: Script = serde_json::from_str(
        r#"{"name":"Base","members":[
        {"kind":"property","name":"Count","ty":"Int","access":{"kind":"auto"}}
    ]}"#,
    )
    .unwrap();
    let declarations = [&base].into_iter().collect();
    let options = DecompileOptions {
        declarations: Some(&declarations),
        ..Default::default()
    };
    let confirmed = source(&file, options);
    assert!(confirmed.source.contains("Return Self.Count"));
    assert!(
        confirmed
            .warnings
            .iter()
            .all(|message| !message.contains("backing slots"))
    );
    file.objects[0].states[0].functions[0].parameters.clear();
    file.objects[0].variables.push(shadow);
    for options in [DecompileOptions::default(), options] {
        let partial = decompile(&file, &options).unwrap();
        assert!(!partial.complete);
        assert!(partial.source.contains("::Count_var"));
        assert!(
            partial
                .warnings
                .iter()
                .any(|w| w.contains("shadows property"))
        );
    }
}

#[test]
fn property_instructions_cannot_bind_to_a_shadowing_field_on_self() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let field = PexVariable {
        name: intern(&mut file, "count"),
        type_name: intern(&mut file, "Int"),
        user_flags: 0,
        default_value: Value::None,
    };
    file.objects[0].variables.push(field);
    let mut f = function(&mut file, "Write", "None");
    let name = id(&mut file, "Count");
    let this = id(&mut file, "self");
    f.instructions
        .push(op(Op::PropSet, [name, this, Integer(7)]));
    f.instructions.push(op(Op::Return, [Value::None]));
    file.objects[0].states[0].functions.push(f);
    let partial = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!partial.complete);
    assert!(
        partial
            .warnings
            .iter()
            .any(|w| w.contains("shadows property"))
    );
}

#[test]
fn self_lookup_stops_at_the_first_field_or_property_in_the_parent_chain() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Middle");
    let mut f = function(&mut file, "Read", "Int");
    f.instructions
        .push(op(Op::Return, [id(&mut file, "::Count_var")]));
    file.objects[0].states[0].functions.push(f);
    let field = r#"{"kind":"variable","name":"count","ty":"Int"}"#;
    let property = r#"{"kind":"property","name":"Count","ty":"Int","access":{"kind":"auto"}}"#;
    for (near, far, complete) in [(field, property, false), (property, field, true)] {
        let middle: Script = serde_json::from_str(&format!(
            r#"{{"name":"Middle","parent":"Base","members":[{near}]}}"#
        ))
        .unwrap();
        let base: Script =
            serde_json::from_str(&format!(r#"{{"name":"Base","members":[{far}]}}"#)).unwrap();
        let declarations = [&middle, &base].into_iter().collect();
        let result = decompile(
            &file,
            &DecompileOptions {
                declarations: Some(&declarations),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(result.complete, complete);
        if complete {
            assert!(result.source.contains("Return Count"));
        } else {
            assert!(result.source.contains("::Count_var"));
            assert!(
                result
                    .warnings
                    .iter()
                    .any(|message| message.contains("shadows property"))
            );
        }
    }
}

#[test]
fn decoded_parameter_and_inherited_field_keep_separate_references() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let mut f = function(&mut file, "Add", "Int");
    let arg = parameter(&mut file, &mut f, "::folio_arg0_Count", "Int");
    let field = id(&mut file, "Count");
    let sum = local(&mut file, &mut f, "::temp0", "Int");
    f.instructions = vec![op(Op::IAdd, [sum, field, arg]), op(Op::Return, [sum])];
    let text = single(&mut file, f);
    assert!(text.contains("Return Self.Count + Count"), "{text}");
    let base: Script = serde_json::from_str(
        r#"{"name":"Base","members":[
            {"kind":"property","name":"Count","ty":"Int","access":{"kind":"auto"}}
        ]}"#,
    )
    .unwrap();
    let declarations = [&base].into_iter().collect();
    let result = decompile(
        &file,
        &DecompileOptions {
            declarations: Some(&declarations),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!result.complete);
    assert!(
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("shadows inherited field"))
    );
}

#[test]
fn object_temporaries_keep_property_dispatch_for_reads_and_writes_on_self() {
    let mut file = empty_script();
    file.objects[0].parent_class_name = intern(&mut file, "Base");
    let field = PexVariable {
        name: intern(&mut file, "count"),
        type_name: intern(&mut file, "Int"),
        user_flags: 0,
        default_value: Value::None,
    };
    file.objects[0].variables.push(field);
    let mut f = function(&mut file, "Update", "Int");
    let receiver = local(&mut file, &mut f, "::temp0", "Demo");
    let value = local(&mut file, &mut f, "::temp1", "Int");
    let this = id(&mut file, "self");
    let name = id(&mut file, "Count");
    f.instructions = vec![
        op(Op::Assign, [receiver, this]),
        op(Op::PropSet, [name, receiver, Integer(7)]),
        op(Op::Assign, [receiver, this]),
        op(Op::PropGet, [name, receiver, value]),
        op(Op::Return, [value]),
    ];
    let text = single(&mut file, f);
    assert_eq!(text.matches(" = Self").count(), 2, "{text}");
    assert_eq!(text.matches(".Count").count(), 2, "{text}");
    assert!(!text.contains("Self.Count"));
}

#[test]
fn an_undeclared_backing_slot_without_a_parent_is_not_a_property() {
    let mut file = empty_script();
    let mut f = function(&mut file, "Read", "Int");
    f.instructions
        .push(op(Op::Return, [id(&mut file, "::Unknown_var")]));
    file.objects[0].states[0].functions.push(f);
    let result = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!result.complete);
    assert!(result.source.contains("::Unknown_var"));
}

#[test]
fn ambiguous_storage_does_not_block_an_independent_member_export() {
    let mut file = empty_script();
    let mut broken = function(&mut file, "Read", "Int");
    let mut good = function(&mut file, "Constant", "Int");
    for name in ["count", "Count"] {
        let variable = PexVariable {
            name: intern(&mut file, name),
            type_name: intern(&mut file, "Int"),
            user_flags: 0,
            default_value: Integer(1),
        };
        file.objects[0].variables.push(variable);
    }
    broken
        .instructions
        .push(op(Op::Return, [id(&mut file, "count")]));
    good.instructions.push(op(Op::Return, [Integer(7)]));
    file.objects[0].states[0].functions.extend([broken, good]);
    let script = decompile(&file, &DecompileOptions::default()).unwrap();
    assert!(!script.complete);
    assert!(script.source.contains("ambiguous storage"));
    assert!(script.source.contains("Return 7"));
    let member = PexMemberId {
        object: 0,
        kind: PexMemberKind::State {
            state: 0,
            function: 1,
        },
    };
    let selected = source(
        &file,
        DecompileOptions {
            member: Some(member),
            ..Default::default()
        },
    );
    assert!(selected.source.contains("Return 7"));
}
