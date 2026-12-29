use super::*;

#[test]
fn full_width_hex_uses_signed_values_in_constants_and_float_widening() {
    for (text, value, widened) in [
        ("0x80000000", i32::MIN, f32::from_bits(0xCF00_0000)),
        ("0xFFFFFFFF", -1, -1.0),
    ] {
        assert_eq!(constant(&text.into(), &Type::Int), Some(Value::Int(value)));
        assert_eq!(
            constant(&text.into(), &Type::Float),
            Some(Value::Float(widened))
        );
        let mut member = property(true);
        member.initial_literal = Some(text.into());
        let output = lower_script(&script(vec![member]), TargetProfile::skyrim_se(), &[]).unwrap();
        assert_literal_return(
            output.properties[0].getter.as_ref().unwrap(),
            Value::Int(value),
        );
    }
}

#[test]
fn omitted_mask_default_becomes_signed_call_operand() {
    let mut body = TestBody::default();
    let call = body.method(
        "Take",
        Type::Void,
        vec![],
        &[(Type::Int, Some("0xFFFFFFFF"))],
    );
    let input = body.program(vec![Statement::Expression(call)], Type::Void);
    let output = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
    assert!(
        operations(source_function(&output, "Use"))
            .any(|op| matches!(op, Op::CallMethod { args, .. } if args == &[Value::Int(-1)]))
    );
}

#[test]
fn signed_literal_overflow_does_not_fall_back_to_runtime_negation() {
    let negative = |body: &mut TestBody, text: &str| {
        let operand = body.literal(Type::Int, text);
        body.expr(
            Type::Int,
            ExpressionKind::Unary {
                operator: UnaryOperator::Negative,
                operand,
            },
        )
    };
    for text in ["0xFFFFFFFF", "0x80000001", "2147483649", "0x100000000"] {
        let mut body = TestBody::default();
        let value = negative(&mut body, text);
        let mut input = body.program(vec![Statement::Expression(value)], Type::Void);
        for language in [input.language, folio_hir::SourceLanguage::Folio] {
            input.language = language;
            let errors = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap_err();
            assert!(
                errors
                    .iter()
                    .any(|error| error.code == "target.invalid-literal"),
                "{language:?}, {text}: {errors:?}"
            );
        }
    }
    let mut body = TestBody::default();
    let value = negative(&mut body, "0x80000000");
    let input = body.returns(value);
    let output = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
    assert_literal_return(source_function(&output, "Use"), Value::Int(i32::MIN));
}

#[test]
fn high_bit_masks_remain_invalid_array_lengths() {
    for text in ["0x80000000", "0xFFFFFFFF"] {
        let mut body = TestBody::default();
        let length = body.literal(Type::Int, text);
        let value = body.expr(
            Type::Array(Box::new(Type::Int)),
            ExpressionKind::NewArray {
                element_type: Type::Int,
                length,
            },
        );
        let input = body.program(vec![Statement::Expression(value)], Type::Void);
        assert!(
            lower_script(&input, TargetProfile::skyrim_se(), &[]).is_err(),
            "{text}"
        );
    }
}

#[test]
fn negating_a_bound_constant_or_folded_negative_uses_its_signed_value() {
    for (text, bound) in [("-1", true), ("0xFFFFFFFF", true), ("-1", false)] {
        let mut body = TestBody::default();
        let operand = if bound {
            body.bound(
                "N",
                Type::Int,
                ExpressionKind::Literal(text.into()),
                Symbol::Local {
                    owner: Box::new(symbol(MemberNamespace::Callable, "Use")),
                    name: "N".into(),
                    identity: 1,
                },
            )
        } else {
            body.literal(Type::Int, text)
        };
        let value = body.expr(
            Type::Int,
            ExpressionKind::Unary {
                operator: UnaryOperator::Negative,
                operand,
            },
        );
        let mut input = body.returns(value);
        input.language = folio_hir::SourceLanguage::Folio;
        let output = support::lower(&input);
        let function = source_function(&output, "Use");
        let Some(Op::Unary {
            operator: UnaryOp::NegInt,
            dest,
            value: Value::Int(-1),
        }) = operations(function).next()
        else {
            panic!("expected arithmetic negation of the decoded -1");
        };
        assert_eq!(
            function.blocks[0].terminator,
            Terminator::Return(Value::Slot(*dest))
        );
    }
}
