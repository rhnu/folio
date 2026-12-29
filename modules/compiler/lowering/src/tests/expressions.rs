use super::*;
use folio_hir::{DeclarationFact, InlinePolicy, MemberId, ParameterFact, SourceLanguage};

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

        let mut callee = TestBody::default();
        let mut signature = callable("Read", Type::Int, false);
        signature.parameters.push(ParameterFact {
            name: "value".into(),
            ty: Type::Int,
            default: ParameterDefault::Required,
            span: span(),
        });
        let value = |callee: &mut TestBody| {
            callee.bound(
                "value",
                Type::Int,
                ExpressionKind::Place(Place::Frame),
                Symbol::Parameter {
                    owner: Box::new(signature.symbol.clone()),
                    name: "value".into(),
                },
            )
        };
        let first = value(&mut callee);
        let second = value(&mut callee);
        let twice = callee.expr(
            Type::Int,
            ExpressionKind::Binary {
                left: first,
                right: second,
                operator: BinaryOperator::Add.at(span()),
            },
        );
        let condition = callee.literal(Type::Bool, enabled);
        let early = callee.nodes.push_stmt(Statement::Return {
            span: span(),
            value: Some(twice),
        });
        let then_branch = callee.expr(
            Type::Never,
            ExpressionKind::Block {
                statements: vec![early],
                tail: None,
            },
        );
        let fallback = callee.literal(Type::Int, 5);
        let choice = callee.expr(
            Type::Int,
            ExpressionKind::If {
                condition,
                then_branch,
                else_if: vec![],
                else_branch: Some(fallback),
            },
        );
        let id = MemberId(input.members.len());
        callee.define(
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
