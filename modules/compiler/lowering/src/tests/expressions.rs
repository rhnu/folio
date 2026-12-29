use folio_hir::{DeclarationFact, ExprId, InlinePolicy, MemberId, ParameterFact, SourceLanguage};
use folio_source::FileId;

use super::*;

fn parameter(name: &str, ty: Type) -> ParameterFact {
    ParameterFact {
        name: name.into(),
        ty,
        default: ParameterDefault::Required,
        span: span(),
    }
}

fn read_argument(body: &mut TestBody, owner: &Symbol, name: &str, ty: Type) -> ExprId {
    body.bound(
        name,
        ty,
        ExpressionKind::Place(Place::Frame),
        Symbol::Parameter {
            owner: Box::new(owner.clone()),
            name: name.into(),
        },
    )
}

fn dispatch(body: &mut TestBody, call: ExprId, mode: Dispatch) {
    let ExpressionKind::Call {
        target: Some(target),
        ..
    } = &mut body.nodes[call].kind
    else {
        panic!("expected bound call")
    };
    target.dispatch = mode;
}

#[test]
fn a_later_argument_block_cannot_change_an_already_evaluated_local() {
    let mut body = TestBody::default();
    let x = Symbol::Local {
        owner: Box::new(symbol(MemberNamespace::Callable, "Use")),
        name: "x".into(),
        identity: 1,
    };
    let one = body.literal(Type::Int, 1);
    let two = body.literal(Type::Int, 2);
    let reference = |body: &mut TestBody| {
        body.bound(
            "x",
            Type::Int,
            ExpressionKind::Place(Place::Frame),
            x.clone(),
        )
    };
    let first = reference(&mut body);
    let target = reference(&mut body);
    let update = body.nodes.push_stmt(Statement::Assignment {
        span: span(),
        target,
        value: two,
        compound: None,
    });
    let tail = reference(&mut body);
    let second = body.expr(
        Type::Int,
        ExpressionKind::Block {
            statements: vec![update],
            tail: Some(tail),
        },
    );
    let call = body.method(
        "Combine",
        Type::Int,
        vec![argument(first, 0, None), argument(second, 1, None)],
        &[(Type::Int, None), (Type::Int, None)],
    );
    let mut input = body.program(
        vec![
            Statement::Variable {
                declaration: DeclarationFact {
                    symbol: x,
                    ty: Type::Int,
                    span: span(),
                },
                value: Some(one),
            },
            Statement::Return {
                span: span(),
                value: Some(call),
            },
        ],
        Type::Int,
    );
    input.language = SourceLanguage::Folio;
    input.members_mut().push(support::combine());
    let (result, _) = support::Machine::run(&support::lower(&input));
    assert_eq!(result, Value::Int(12));
}

#[test]
fn inline_early_return_rejoins_the_caller_and_arguments_run_once() {
    for enabled in [false, true] {
        let mut caller = TestBody::default();
        let tick = caller.method("Tick", Type::Int, vec![], &[]);
        let call = caller.method(
            "Read",
            Type::Int,
            vec![argument(tick, 0, None)],
            &[(Type::Int, None)],
        );
        let later = caller.method("Tick", Type::Int, vec![], &[]);
        let sum = caller.expr(
            Type::Int,
            ExpressionKind::Binary {
                left: call,
                right: later,
                operator: BinaryOperator::Add.at(span()),
            },
        );
        let mut input = caller.returns(sum);
        input.language = SourceLanguage::Folio;
        input.members_mut().push(callable("Tick", Type::Int, true));

        let mut reader = TestBody::default();
        let mut signature = callable("Read", Type::Int, false);
        signature.parameters.push(parameter("value", Type::Int));
        let first = read_argument(&mut reader, &signature.symbol, "value", Type::Int);
        let second = read_argument(&mut reader, &signature.symbol, "value", Type::Int);
        let twice = reader.expr(
            Type::Int,
            ExpressionKind::Binary {
                left: first,
                right: second,
                operator: BinaryOperator::Add.at(span()),
            },
        );
        let condition = reader.literal(Type::Bool, enabled);
        let early = reader.nodes.push_stmt(Statement::Return {
            span: span(),
            value: Some(twice),
        });
        let then_branch = reader.expr(
            Type::Never,
            ExpressionKind::Block {
                statements: vec![early],
                tail: None,
            },
        );
        let fallback = reader.literal(Type::Int, 5);
        let choice = reader.expr(
            Type::Int,
            ExpressionKind::If {
                condition,
                then_branch,
                else_if: vec![],
                else_branch: Some(fallback),
            },
        );
        let id = MemberId(input.members.len());
        reader.define(
            &mut input,
            signature,
            vec![Statement::Return {
                span: span(),
                value: Some(choice),
            }],
        );
        input.inline.insert(id, InlinePolicy::Always);
        let script = support::lower(&input);
        let (result, machine) = support::Machine::run(&script);
        assert_eq!(machine.ticks, 2);
        assert_eq!(result, Value::Int(if enabled { 4 } else { 7 }));
    }
}

#[test]
fn an_inlined_module_call_evaluates_arguments_in_source_order_across_files() {
    let mut body = TestBody::default();
    let tick = body.method("Tick", Type::Int, vec![], &[]);
    let later = body.method("Tick", Type::Int, vec![], &[]);
    let call = body.method(
        "Helper",
        Type::Int,
        vec![
            argument(tick, 1, Some("second")),
            argument(later, 0, Some("first")),
        ],
        &[(Type::Int, None), (Type::Int, None)],
    );
    dispatch(
        &mut body,
        call,
        Dispatch::Global {
            script: hir::SCRIPT.into(),
        },
    );
    let mut input = body.returns(call);
    input.language = SourceLanguage::Folio;
    input.members_mut().push(callable("Tick", Type::Int, true));

    let mut helper = callable("Helper", Type::Int, false);
    helper.kind = MemberKind::Function {
        event: false,
        global: true,
        native: false,
    };
    helper.span.file = FileId(19);
    helper.parameters = vec![
        parameter("first", Type::Int),
        parameter("second", Type::Int),
    ];
    let mut callee = TestBody::default();
    let first = read_argument(&mut callee, &helper.symbol, "first", Type::Int);
    let sum = callee.expr(
        Type::Int,
        ExpressionKind::Binary {
            operator: BinaryOperator::Add.at(helper.span),
            left: first,
            right: first,
        },
    );
    callee.nodes[sum].span = helper.span;
    let id = MemberId(input.members.len());
    let ret = Statement::Return {
        span: helper.span,
        value: Some(sum),
    };
    callee.define(&mut input, helper, vec![ret]);
    input.inline.insert(id, InlinePolicy::Prefer);
    input.module_helpers.insert(id);

    let script = support::lower(&input);
    let (result, machine) = support::Machine::run(&script);
    // The first source argument is unused but still runs. The later one is
    // bound to the first formal and used twice without repeating its call.
    assert_eq!(result, Value::Int(4));
    assert_eq!(machine.ticks, 2);
    assert!(!script.functions.iter().any(|f| f.name == "Helper"));
    assert!(
        source_function(&script, "Use")
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .any(|i| i.source.file == FileId(19))
    );
}

#[test]
fn another_instance_keeps_dynamic_dispatch_to_an_inline_method() {
    let mut body = TestBody::default();
    let ty = Type::Script(hir::SCRIPT.into());
    let receiver = read_argument(
        &mut body,
        &symbol(MemberNamespace::Callable, "Use"),
        "other",
        ty.clone(),
    );
    let call = body.method("Read", Type::Int, vec![], &[]);
    dispatch(
        &mut body,
        call,
        Dispatch::Method {
            receiver: Some(receiver),
        },
    );
    let mut input = body.returns(call);
    input.members_mut()[0]
        .parameters
        .push(parameter("other", ty));
    input.language = SourceLanguage::Folio;
    let mut callee = TestBody::default();
    let value = callee.literal(Type::Int, 7);
    let mut method = callable("Read", Type::Int, false);
    method.span.file = FileId(11);
    let ret = Statement::Return {
        span: method.span,
        value: Some(value),
    };
    callee.define(&mut input, method, vec![ret]);
    input.inline.insert(MemberId(1), InlinePolicy::Always);

    let script = support::lower(&input);
    let use_fn = source_function(&script, "Use");
    assert!(operations(use_fn).any(|op| matches!(op, Op::CallMethod {
        name, receiver: Value::Slot(SlotId::Parameter(0)), ..
    } if name == "Read")));
    assert_eq!(source_function(&script, "Read").source.file, FileId(11));
}

#[test]
fn nullable_arguments_share_reference_storage_and_narrowing_requires_a_proof() {
    for (ty, physical) in [
        (
            Type::Array(Box::new(Type::Int)),
            MirType::Array(Box::new(MirType::Int)),
        ),
        (
            Type::Script("Actor".into()),
            MirType::Object("Actor".into()),
        ),
    ] {
        let nullable = Type::Nullable(Box::new(ty.clone()));
        let mut body = TestBody::default();
        let value = read_argument(
            &mut body,
            &symbol(MemberNamespace::Callable, "Use"),
            "item",
            nullable.clone(),
        );
        let checked = body.expr(ty.clone(), ExpressionKind::AssumeSome(value));
        let call = body.method(
            "Pass",
            ty.clone(),
            vec![argument(checked, 0, None)],
            &[(nullable.clone(), None)],
        );
        let mut input = body.returns(call);
        input.language = SourceLanguage::Folio;
        input.members_mut()[0]
            .parameters
            .push(parameter("item", nullable.clone()));
        let mut pass = callable("Pass", ty, true);
        pass.parameters.push(parameter("item", nullable.clone()));
        input.members_mut().push(pass);
        for conversion in [None, Some(nullable)] {
            input.bodies[0].nodes[checked].conversion = conversion;
            let script = support::lower(&input);
            assert_eq!(source_function(&script, "Use").parameters[0].ty, physical);
            assert_eq!(source_function(&script, "Pass").parameters[0].ty, physical);
        }
        input.bodies[0].nodes[checked].conversion = None;
        input.bodies[0].nodes[checked].kind = ExpressionKind::Parenthesized(value);
        let issues = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap_err();
        assert!(
            issues
                .iter()
                .any(|item| item.code == "lowering.nullable-value")
        );
    }
}

#[test]
fn a_void_call_in_tail_position_returns_unit_without_reading_its_sink() {
    let mut body = TestBody::default();
    let call = body.method("Notify", Type::Void, vec![], &[]);
    let mut input = body.returns(call);
    input.language = SourceLanguage::Folio;
    input
        .members_mut()
        .push(callable("Notify", Type::Void, true));
    let script = support::lower(&input);
    let function = source_function(&script, "Use");
    assert!(
        operations(function)
            .any(|op| matches!(op, Op::CallMethod { name, .. } if name == "Notify"))
    );
    assert_eq!(
        function.blocks.last().unwrap().terminator,
        Terminator::Return(Value::None)
    );
}

#[test]
fn folded_names_keep_frame_field_and_property_storage_distinct() {
    let mut body = TestBody::default();
    let owner = symbol(MemberNamespace::Callable, "Use");
    let local = Symbol::Local {
        owner: Box::new(owner.clone()),
        name: "x".into(),
        identity: 11,
    };
    let value = body.field("x", Type::Int);
    let read = body.bound(
        "x",
        Type::Int,
        ExpressionKind::Place(Place::Frame),
        local.clone(),
    );
    let argument = read_argument(&mut body, &owner, "X", Type::Int);
    let sum = body.expr(
        Type::Int,
        ExpressionKind::Binary {
            operator: BinaryOperator::Add.at(span()),
            left: read,
            right: argument,
        },
    );
    let mut input = body.program(
        vec![
            Statement::Variable {
                declaration: DeclarationFact {
                    symbol: local,
                    ty: Type::Int,
                    span: span(),
                },
                value: Some(value),
            },
            Statement::Return {
                span: span(),
                value: Some(sum),
            },
        ],
        Type::Int,
    );
    input.language = SourceLanguage::Folio;
    input.members_mut()[0]
        .parameters
        .push(parameter("X", Type::Int));
    support::with_field(&mut input);
    let mut auto = property(false);
    auto.symbol = symbol(MemberNamespace::Property, "X");
    input.members_mut().push(auto);
    let script = support::lower(&input);
    let function = source_function(&script, "Use");
    let frame = function
        .parameters
        .iter()
        .chain(&function.locals)
        .map(|slot| slot.name.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        frame.len(),
        function.parameters.len() + function.locals.len()
    );
    assert!(!frame.contains("x"));
    assert_ne!(
        script.properties[0].auto_var,
        Some(support::field(&script, "x"))
    );

    input.members_mut()[0]
        .parameters
        .push(parameter("x", Type::Int));
    assert!(lower_script(&input, TargetProfile::skyrim_se(), &[]).is_err());
}

#[test]
fn a_none_result_needs_no_frame_slot_and_retains_each_selected_effect() {
    for (selected, early) in [(true, true), (false, true), (true, false), (false, false)] {
        let mut body = TestBody::default();
        let condition = body.literal(Type::Bool, selected);
        let none = body.literal(Type::None, "none");
        let yes = if early {
            let ret = body.nodes.push_stmt(Statement::Return {
                span: span(),
                value: Some(none),
            });
            body.expr(
                Type::Never,
                ExpressionKind::Block {
                    statements: vec![ret],
                    tail: None,
                },
            )
        } else {
            none
        };
        let tick = body.method("Tick", Type::Int, vec![], &[]);
        let effect = body.nodes.push_stmt(Statement::Expression(tick));
        let other = body.literal(Type::None, "none");
        let no = body.expr(
            Type::None,
            ExpressionKind::Block {
                statements: vec![effect],
                tail: Some(other),
            },
        );
        let choice = body.expr(
            Type::None,
            ExpressionKind::If {
                condition,
                then_branch: yes,
                else_if: vec![],
                else_branch: Some(no),
            },
        );
        let mut input = body.program(
            vec![Statement::Return {
                span: span(),
                value: Some(choice),
            }],
            Type::Nullable(Box::new(Type::Script(hir::SCRIPT.into()))),
        );
        input.language = SourceLanguage::Folio;
        input.members_mut().push(callable("Tick", Type::Int, true));
        let (value, machine) = support::Machine::run(&support::lower(&input));
        assert_eq!(value, Value::None);
        assert_eq!(machine.ticks, i32::from(!selected));
    }
}

#[test]
fn an_exiting_argument_retains_earlier_effects_and_never_invokes_the_callee() {
    let mut body = TestBody::default();
    let tick = body.method("Tick", Type::Int, vec![], &[]);
    let result = body.literal(Type::Int, 7);
    let exit = body.nodes.push_stmt(Statement::Return {
        span: span(),
        value: Some(result),
    });
    let second = body.expr(
        Type::Never,
        ExpressionKind::Block {
            statements: vec![exit],
            tail: None,
        },
    );
    let call = body.method(
        "Combine",
        Type::Never,
        vec![argument(tick, 0, None), argument(second, 1, None)],
        &[(Type::Int, None), (Type::Int, None)],
    );
    let mut input = body.program(vec![Statement::Expression(call)], Type::Int);
    input.language = SourceLanguage::Folio;
    input.members_mut().push(callable("Tick", Type::Int, true));
    input.members_mut().push(support::combine());
    let (value, machine) = support::Machine::run(&support::lower(&input));
    assert_eq!(value, Value::Int(7));
    assert_eq!(machine.ticks, 1);
}

#[test]
fn vm_reserved_names_do_not_hide_a_setter_parameter_or_a_local() {
    let mut property = property(false);
    property.kind = MemberKind::Property {
        auto: false,
        read_only: false,
    };
    property.flags.clear();
    property.initial_literal = None;
    let mut input = script(vec![property]);
    input.language = SourceLanguage::Folio;
    support::with_field(&mut input);

    let mut setter = callable("Set", Type::Void, false);
    setter.symbol = Symbol::PropertyAccessor {
        script: hir::SCRIPT.into(),
        property: "Amount".into(),
        name: "Set".into(),
    };
    setter.parameters.push(parameter("sELF", Type::Int));
    let mut body = TestBody::default();
    let value = read_argument(&mut body, &setter.symbol, "sELF", Type::Int);
    let local = Symbol::Local {
        owner: Box::new(setter.symbol.clone()),
        name: "Self".into(),
        identity: 5,
    };
    let read = body.bound(
        "Self",
        Type::Int,
        ExpressionKind::Place(Place::Frame),
        local.clone(),
    );
    let field = body.field("x", Type::Int);
    body.define(
        &mut input,
        setter,
        vec![
            Statement::Variable {
                declaration: DeclarationFact {
                    symbol: local,
                    ty: Type::Int,
                    span: span(),
                },
                value: Some(value),
            },
            Statement::Assignment {
                span: span(),
                target: field,
                value: read,
                compound: None,
            },
        ],
    );
    let target = support::lower(&input);
    let function = target.properties[0].setter.as_ref().unwrap();
    let mut instructions = operations(function);
    let Some(Op::Assign(local, Value::Slot(SlotId::Parameter(0)))) = instructions.next() else {
        panic!("expected the setter argument to initialize the local");
    };
    assert!(matches!(local, SlotId::Local(_)));
    assert_eq!(
        instructions.next(),
        Some(&Op::Assign(
            support::field(&target, "x"),
            Value::Slot(*local)
        ))
    );
    for slot in [SlotId::Parameter(0), *local] {
        assert!(
            !target
                .slot(function, slot)
                .unwrap()
                .0
                .eq_ignore_ascii_case("self")
        );
    }
}
