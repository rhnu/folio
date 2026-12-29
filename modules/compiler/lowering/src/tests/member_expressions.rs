use super::*;

#[test]
fn read_only_getter_and_inlined_read_share_the_decoded_string() {
    let mut member = property(true);
    member.ty = Type::String;
    let initializer = folio_hir::Constant::from(r#""雪\t!""#);
    let Some(folio_hir::ConstantValue::String(expected)) = initializer.value() else {
        panic!("expected a string")
    };
    member.initial_literal = Some(initializer.clone());
    let mut body = TestBody::default();
    let read = body.bound(
        "Amount",
        Type::String,
        ExpressionKind::Place(Place::AutoProperty { read_only: true }),
        member.symbol.clone(),
    );
    let mut input = body.returns(read);
    input.members_mut().push(member);
    let output = support::lower(&input);
    for function in [
        output.properties[0].getter.as_ref().unwrap(),
        source_function(&output, "Use"),
    ] {
        let Terminator::Return(Value::String(actual)) = &function.blocks[0].terminator else {
            panic!("expected a literal string return")
        };
        assert_eq!(actual.as_ref(), "雪\t!");
        assert!(std::sync::Arc::ptr_eq(expected, actual));
    }
}

#[test]
fn read_only_none_keeps_the_declared_array_type_for_length_and_indexing() {
    let mut member = property(true);
    member.ty = Type::Array(Box::new(Type::Int));
    member.initial_literal = Some("None".into());
    let mut body = TestBody::default();
    let array = body.bound(
        "Amount",
        member.ty.clone(),
        ExpressionKind::Place(Place::AutoProperty { read_only: true }),
        member.symbol.clone(),
    );
    let length = body.expr(
        Type::Int,
        ExpressionKind::ArrayLength {
            array,
            name: name("Length"),
        },
    );
    let index = body.literal(Type::Int, "0");
    let value = body.expr(
        Type::Int,
        ExpressionKind::Place(Place::Element { array, index }),
    );
    let mut input = body.program(
        vec![
            Statement::Expression(length),
            Statement::Return {
                span: span(),
                value: Some(value),
            },
        ],
        Type::Int,
    );
    input.members_mut().push(member);
    let output = support::lower(&input);
    let function = source_function(&output, "Use");
    let arrays = operations(function)
        .filter_map(|op| match op {
            Op::ArrayLength { array, .. } | Op::ArrayGet { array, .. } => Some(array),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(arrays.len(), 2);
    for array in arrays {
        let Value::Slot(SlotId::Local(id)) = array else {
            panic!("missing typed receiver")
        };
        assert_eq!(
            function.locals[*id].ty,
            MirType::Array(Box::new(MirType::Int))
        );
    }
}

#[test]
fn qualified_field_returns_apply_the_contextual_conversion() {
    for (return_type, expected) in [(Type::Bool, MirType::Bool), (Type::String, MirType::String)] {
        let mut body = TestBody::default();
        let field = body.field("amount", Type::Float);
        body.nodes[field].conversion = Some(return_type.clone());
        let mut input = body.program(
            vec![Statement::Return {
                span: span(),
                value: Some(field),
            }],
            return_type,
        );
        input.members_mut().push(MemberFact {
            symbol: symbol(MemberNamespace::Variable, "amount"),
            kind: MemberKind::Variable,
            ty: Type::Float,
            parameters: vec![],
            flags: vec![],
            initial_literal: None,
            span: span(),
        });

        let output = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
        let function = source_function(&output, "Use");
        let block = &function.blocks[0];
        let [cast] = block.instructions.as_slice() else {
            panic!("expected cast before return: {block:?}");
        };
        let Op::Cast(SlotId::Local(converted), Value::Slot(SlotId::Field(source))) = &cast.op
        else {
            panic!("expected a cast of the field: {cast:?}");
        };
        assert_eq!(output.variables[*source].name, "amount");
        assert_eq!(function.return_type, expected);
        assert_eq!(function.locals[*converted].ty, expected);
        assert_eq!(
            block.terminator,
            Terminator::Return(Value::Slot(SlotId::Local(*converted)))
        );
    }
}

#[test]
fn a_parameter_keeps_its_source_name_when_the_field_is_never_accessed() {
    for global in [true, false] {
        let mut body = TestBody::default();
        let value = body.bound(
            "X",
            Type::Int,
            ExpressionKind::Place(Place::Frame),
            Symbol::Parameter {
                owner: Box::new(symbol(MemberNamespace::Callable, "Use")),
                name: "X".into(),
            },
        );
        let mut input = body.returns(value);
        input.members_mut()[0].kind = MemberKind::Function {
            global,
            native: false,
            event: false,
        };
        input.members_mut()[0]
            .parameters
            .push(folio_hir::ParameterFact {
                name: "X".into(),
                ty: Type::Int,
                default: ParameterDefault::Required,
                span: span(),
            });
        support::with_field(&mut input);
        let script = support::lower(&input);
        let function = source_function(&script, "Use");
        assert_eq!(function.parameters[0].name, "X");
        assert_literal_return(function, Value::Slot(SlotId::Parameter(0)));
    }
}

#[test]
fn explicit_self_and_a_parameter_with_the_same_name_have_distinct_storage() {
    let mut body = TestBody::default();
    let field = body.field("counter", Type::Int);
    let value = body.bound(
        "Counter",
        Type::Int,
        ExpressionKind::Place(Place::Frame),
        Symbol::Parameter {
            owner: Box::new(symbol(MemberNamespace::Callable, "Use")),
            name: "Counter".into(),
        },
    );
    let mut input = body.program(
        vec![Statement::Assignment {
            span: span(),
            target: field,
            value,
            compound: None,
        }],
        Type::Void,
    );
    input.members_mut()[0]
        .parameters
        .push(folio_hir::ParameterFact {
            name: "Counter".into(),
            ty: Type::Int,
            default: ParameterDefault::Required,
            span: span(),
        });
    input.members_mut().push(MemberFact {
        symbol: symbol(MemberNamespace::Variable, "counter"),
        kind: MemberKind::Variable,
        ty: Type::Int,
        parameters: vec![],
        flags: vec![],
        initial_literal: None,
        span: span(),
    });
    let script = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
    let function = source_function(&script, "Use");
    let Op::Assign(dest, Value::Slot(source)) = &function.blocks[0].instructions[0].op else {
        panic!("expected a field assignment");
    };
    assert_eq!(*dest, SlotId::Field(0));
    assert_eq!(*source, SlotId::Parameter(0));
    let (field_name, field_ty) = script.slot(function, *dest).unwrap();
    let (parameter_name, parameter_ty) = script.slot(function, *source).unwrap();
    assert_eq!(field_name, "counter");
    assert!(!field_name.eq_ignore_ascii_case(parameter_name));
    assert_eq!(
        script.target.abi.parameter_name(0, parameter_name),
        "Counter"
    );
    assert_eq!(*field_ty, MirType::Int);
    assert_eq!(*parameter_ty, MirType::Int);
}

#[test]
fn invalid_expression_type_cannot_become_a_void_temporary() {
    let mut body = TestBody::default();
    let call = body.method(
        "F",
        Type::Array(Box::new(Type::Array(Box::new(Type::Int)))),
        vec![],
        &[],
    );
    let script = body.program(vec![Statement::Expression(call)], Type::Void);
    let errors = lower_script(&script, TargetProfile::skyrim_se(), &[]).unwrap_err();
    assert!(
        errors
            .iter()
            .any(|issue| issue.code == "target.invalid-type")
    );
}

#[test]
fn array_length_cannot_be_lowered_as_a_property_assignment() {
    for compound in [None, Some(BinaryOperator::Add.at(span()))] {
        let mut body = TestBody::default();
        let length = body.literal(Type::Int, 1);
        let array = body.expr(
            Type::Array(Box::new(Type::Int)),
            ExpressionKind::NewArray {
                element_type: Type::Int,
                length,
            },
        );
        let target = body.expr(
            Type::Int,
            ExpressionKind::ArrayLength {
                array,
                name: name("Length"),
            },
        );
        let value = body.literal(Type::Int, 1);
        let input = body.program(
            vec![Statement::Assignment {
                target,
                value,
                compound,
                span: span(),
            }],
            Type::Void,
        );
        let errors = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].code, "lowering.invalid-target");
    }
}

#[test]
fn a_guarded_none_constant_keeps_the_receiver_type_in_the_skipped_branch() {
    let mut body = TestBody::default();
    let ty = Type::Script(hir::SCRIPT.into());
    let local = body.bound(
        "N",
        Type::Nullable(Box::new(ty.clone())),
        ExpressionKind::Literal("none".into()),
        Symbol::Local {
            owner: Box::new(symbol(MemberNamespace::Callable, "Use")),
            name: "N".into(),
            identity: 1,
        },
    );
    let none = body.literal(Type::None, "none");
    let condition = body.expr(
        Type::Bool,
        ExpressionKind::Binary {
            operator: BinaryOperator::NotEqual.at(span()),
            left: local,
            right: none,
        },
    );
    let checked = body.expr(ty, ExpressionKind::AssumeSome(local));
    let tick = body.method("Tick", Type::Int, vec![], &[]);
    let ExpressionKind::Call {
        target: Some(target),
        ..
    } = &mut body.nodes[tick].kind
    else {
        panic!("expected a bound method");
    };
    target.dispatch = Dispatch::Method {
        receiver: Some(checked),
    };
    let effect = body.nodes.push_stmt(Statement::Expression(tick));
    let branch = body.conditional(condition, effect, None);
    let mut input = body.program(vec![branch], Type::Void);
    input.language = folio_hir::SourceLanguage::Folio;
    input.members_mut().push(callable("Tick", Type::Int, true));
    let output = support::lower(&input);
    let (_, machine) = support::Machine::run(&output);
    assert_eq!(machine.ticks, 0);
}

#[test]
fn a_script_alias_named_self_cannot_become_an_instance_receiver() {
    let program = |symbol| {
        let mut body = TestBody::default();
        let value = body.bound(
            "Self",
            Type::Script(hir::SCRIPT.into()),
            ExpressionKind::Reference(name("Self")),
            symbol,
        );
        body.returns(value)
    };
    let instance = program(Symbol::SelfReceiver {
        script: hir::SCRIPT.into(),
    });
    let script = support::lower(&instance);
    assert_literal_return(
        source_function(&script, "Use"),
        Value::Slot(SlotId::SelfRef),
    );

    let mut alias = program(Symbol::Script(hir::SCRIPT.into()));
    alias.language = folio_hir::SourceLanguage::Folio;
    let issues = lower_script(&alias, TargetProfile::skyrim_se(), &[]).unwrap_err();
    assert!(
        issues
            .iter()
            .any(|issue| issue.code == "lowering.unbound-reference")
    );
}
