use super::*;

#[test]
fn short_circuit_edges_isolate_the_effectful_operand() {
    for (operator, skip_on_true) in [(BinaryOperator::And, false), (BinaryOperator::Or, true)] {
        let mut body = TestBody::default();
        let left = body.field("active", Type::Bool);
        let right = body.method("Poll", Type::Bool, vec![], &[]);
        let expr = body.expr(
            Type::Bool,
            ExpressionKind::Binary {
                operator: operator.at(span()),
                left,
                right,
            },
        );
        let mut input = body.returns(expr);
        input.members_mut().push(MemberFact {
            symbol: symbol(MemberNamespace::Variable, "active"),
            kind: MemberKind::Variable,
            ty: Type::Bool,
            parameters: vec![],
            flags: vec![],
            initial_literal: None,
            span: span(),
        });
        input.members_mut().push(callable("Poll", Type::Bool, true));
        let script = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
        let function = source_function(&script, "Use");
        let entry = &function.blocks[0];
        let Terminator::Branch {
            when_true,
            when_false,
            ..
        } = entry.terminator
        else {
            panic!("expected conditional evaluation")
        };
        let (skip, take) = if skip_on_true {
            (when_true, when_false)
        } else {
            (when_false, when_true)
        };
        let guarded = &function.blocks[take.0];
        assert!(
            guarded
                .instructions
                .iter()
                .any(|item| matches!(&item.op,Op::CallMethod{name,..} if name=="Poll"))
        );
        assert_eq!(
            operations(function)
                .filter(|op| matches!(op, Op::CallMethod { .. }))
                .count(),
            1
        );
        assert_eq!(guarded.terminator, Terminator::Goto(skip));
        assert!(matches!(
            function.blocks[skip.0].terminator,
            Terminator::Return(_)
        ));
    }
}

#[test]
fn a_loop_retests_its_condition_without_repeating_the_prelude() {
    let mut body = TestBody::default();
    let setup = body.method("Start", Type::Void, vec![], &[]);
    let test = body.method("More", Type::Bool, vec![], &[]);
    let step = body.method("Step", Type::Void, vec![], &[]);
    let next = body.nodes.push_stmt(Statement::Expression(step));
    let mut input = body.program(
        vec![
            Statement::Expression(setup),
            Statement::While {
                span: span(),
                condition: test,
                body: vec![next],
            },
        ],
        Type::Void,
    );
    input.members_mut().extend([
        callable("Start", Type::Void, true),
        callable("More", Type::Bool, true),
        callable("Step", Type::Void, true),
    ]);
    let output = lower_script(&input, TargetProfile::skyrim_se(), &[]).unwrap();
    let blocks = &source_function(&output, "Use").blocks;
    let Terminator::Goto(header) = blocks[0].terminator else {
        panic!("expected loop entry")
    };
    let Terminator::Branch {
        when_true,
        when_false,
        ..
    } = blocks[header.0].terminator
    else {
        panic!("expected loop test")
    };
    assert!(
        blocks[header.0]
            .instructions
            .iter()
            .any(|item| matches!(&item.op,Op::CallMethod{name,..} if name=="More"))
    );
    assert_eq!(blocks[when_true.0].terminator, Terminator::Goto(header));
    assert_eq!(
        blocks[when_false.0].terminator,
        Terminator::Return(Value::None)
    );
}

#[test]
fn nested_transfers_resume_their_own_loop() {
    // The outer loop ticks once on either side of the inner loop. The inner
    // loop continues on tick two, then breaks on tick three.
    let mut body = TestBody::default();
    let mut tick = || body.method("Tick", Type::Int, vec![], &[]);
    let before = tick();
    let probe = tick();
    let after = tick();
    let result = tick();
    let two = body.literal(Type::Int, 2);
    let again = body.expr(
        Type::Bool,
        ExpressionKind::Binary {
            operator: BinaryOperator::Equal.at(span()),
            left: probe,
            right: two,
        },
    );
    let skip = body.nodes.push_stmt(Statement::Continue(span()));
    let check = body.conditional(again, skip, None);
    let check = body.nodes.push_stmt(check);
    let leave = body.nodes.push_stmt(Statement::Break(span()));
    let condition = body.literal(Type::Bool, true);
    let outer = Statement::While {
        span: span(),
        condition,
        body: vec![
            body.nodes.push_stmt(Statement::Expression(before)),
            body.nodes.push_stmt(Statement::While {
                span: span(),
                condition,
                body: vec![check, leave],
            }),
            body.nodes.push_stmt(Statement::Expression(after)),
            body.nodes.push_stmt(Statement::Break(span())),
        ],
    };
    let mut input = body.program(
        vec![
            outer,
            Statement::Return {
                span: span(),
                value: Some(result),
            },
        ],
        Type::Int,
    );
    input.language = folio_hir::SourceLanguage::Reed;
    input.members_mut().push(callable("Tick", Type::Int, true));
    assert_eq!(
        support::Machine::run(&support::lower(&input)).0,
        Value::Int(5)
    );
}

#[test]
fn returns_and_tails_are_saved_before_cleanup_in_reverse_order() {
    for explicit in [false, true] {
        let mut body = TestBody::default();
        let x = body.field("x", Type::Int);
        let seven = body.literal(Type::Int, 7);
        let set = body.nodes.push_stmt(Statement::Assignment {
            span: span(),
            target: x,
            value: seven,
            compound: None,
        });
        let set_seven = body.expr(
            Type::Void,
            ExpressionKind::Block {
                statements: vec![set],
                tail: None,
            },
        );
        let set_nine = body.method("SetX", Type::Int, vec![], &[]);
        let mut statements = vec![
            body.nodes.push_stmt(Statement::Defer(set_seven)),
            body.nodes.push_stmt(Statement::Defer(set_nine)),
        ];
        if explicit {
            statements.push(body.nodes.push_stmt(Statement::Return {
                span: span(),
                value: Some(x),
            }));
        }
        let result = body.expr(
            if explicit { Type::Never } else { Type::Int },
            ExpressionKind::Block {
                statements,
                tail: (!explicit).then_some(x),
            },
        );
        let mut input = body.program(
            vec![Statement::Return {
                span: span(),
                value: Some(result),
            }],
            Type::Int,
        );
        input.language = folio_hir::SourceLanguage::Reed;
        support::with_field(&mut input);
        let script = support::lower(&input);
        let (returned, machine) = support::Machine::run(&script);
        assert_eq!(returned, Value::Int(3));
        assert_eq!(machine.slots[&support::field(&script, "x")], Value::Int(7));
    }
}

#[test]
fn loop_transfers_run_only_the_current_iteration_cleanup() {
    let mut body = TestBody::default();
    let tick = body.method("Tick", Type::Int, vec![], &[]);
    let one = body.literal(Type::Int, 1);
    let first = body.expr(
        Type::Bool,
        ExpressionKind::Binary {
            operator: BinaryOperator::Equal.at(span()),
            left: tick,
            right: one,
        },
    );
    let skip = body.nodes.push_stmt(Statement::Continue(span()));
    let check = body.conditional(first, skip, None);
    let condition = body.literal(Type::Bool, true);
    let loop_stmt = Statement::While {
        span: span(),
        condition,
        body: vec![
            body.nodes.push_stmt(Statement::Defer(tick)),
            body.nodes.push_stmt(check),
            body.nodes.push_stmt(Statement::Break(span())),
        ],
    };
    let mut input = body.program(
        vec![
            Statement::Defer(tick),
            loop_stmt,
            Statement::Return {
                span: span(),
                value: Some(tick),
            },
            Statement::Defer(tick),
        ],
        Type::Int,
    );
    input.language = folio_hir::SourceLanguage::Reed;
    input.members_mut().push(callable("Tick", Type::Int, true));
    let (value, machine) = support::Machine::run(&support::lower(&input));
    // Two probes, two iteration cleanups, the result, then one outer cleanup.
    assert_eq!(value, Value::Int(5));
    assert_eq!(machine.ticks, 6);
}

#[test]
fn cancellation_during_lowering_never_returns_partial_mir_or_diagnostics() {
    let mut body = TestBody::default();
    let value = body.literal(Type::Int, 5);
    let script = body.returns(value);
    let started = std::cell::Cell::new(false);
    let cancelled = try_lower_script(&script, TargetProfile::skyrim_se(), &[], &|| {
        started.replace(true)
    });
    assert!(matches!(cancelled, Err(LoweringError::Cancelled)));
    assert!(lower_script(&script, TargetProfile::skyrim_se(), &[]).is_ok());
}

#[test]
fn dead_statements_are_checked_without_affecting_emitted_storage() {
    for size in [128, 129] {
        let mut body = TestBody::default();
        let length = body.literal(Type::Int, size);
        let allocation = body.expr(
            Type::Array(Box::new(Type::Int)),
            ExpressionKind::NewArray {
                element_type: Type::Int,
                length,
            },
        );
        let result = body.literal(Type::Int, 7);
        let input = body.program(
            vec![
                Statement::Return {
                    span: span(),
                    value: Some(result),
                },
                Statement::Expression(allocation),
            ],
            Type::Int,
        );
        let output = lower_script(&input, TargetProfile::skyrim_se(), &[]);
        if size == 128 {
            let script = output.unwrap();
            let function = source_function(&script, "Use");
            assert_literal_return(function, Value::Int(7));
            assert_eq!(function.locals, []);
        } else {
            assert!(
                output
                    .unwrap_err()
                    .iter()
                    .any(|issue| issue.code == "target.array-size")
            );
        }
    }
}
