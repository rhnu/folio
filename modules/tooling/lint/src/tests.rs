use folio_hir::{BodyNodes, MemberId, Place};
use folio_source::{FileId, SourceSpan, TextRange};

use super::*;

fn fact(ty: Type, kind: ExpressionKind, start: usize, end: usize) -> ExpressionFact {
    ExpressionFact {
        span: SourceSpan {
            file: FileId(0),
            range: TextRange { start, end },
        },
        ty,
        binding: None,
        conversion: None,
        kind,
    }
}

/// A typed `(obj != None)` whose surrounding expression varies by test.
fn condition() -> (Body, ExprId) {
    let mut nodes = BodyNodes::default();
    let left = nodes.push_expr(fact(
        Type::Script("Actor".into()),
        ExpressionKind::Place(Place::Frame),
        1,
        4,
    ));
    let right = nodes.push_expr(fact(
        Type::None,
        ExpressionKind::Literal("None".into()),
        8,
        12,
    ));
    let comparison = nodes.push_expr(fact(
        Type::Bool,
        ExpressionKind::Binary {
            operator: BinaryOperator::NotEqual.at(SourceSpan {
                file: FileId(0),
                range: TextRange { start: 5, end: 7 },
            }),
            left,
            right,
        },
        1,
        12,
    ));
    let group = nodes.push_expr(fact(
        Type::Bool,
        ExpressionKind::Parenthesized(comparison),
        0,
        13,
    ));
    (
        Body {
            nodes,
            entry: Vec::new(),
            member: MemberId(0),
        },
        group,
    )
}

fn warnings(body: &Body, condition: ExprId) -> Vec<Diagnostic> {
    let mut issues = Vec::new();
    visit_condition(body, condition, &LintConfig::default(), &mut issues);
    issues
}

#[test]
fn logical_operators_preserve_the_boolean_context_through_parentheses() {
    let (mut body, operand) = condition();
    let negated = body.nodes.push_expr(fact(
        Type::Bool,
        ExpressionKind::Unary {
            operator: UnaryOperator::Not,
            operand,
        },
        0,
        13,
    ));
    for operator in [BinaryOperator::And, BinaryOperator::Or] {
        let boolean = body.nodes.push_expr(fact(
            Type::Bool,
            ExpressionKind::Literal("True".into()),
            17,
            21,
        ));
        let condition = body.nodes.push_expr(fact(
            Type::Bool,
            ExpressionKind::Binary {
                operator: operator.at(body[boolean].span),
                left: negated,
                right: boolean,
            },
            0,
            21,
        ));
        let issues = warnings(&body, condition);
        assert_eq!(issues.len(), 1);
        assert_eq!(
            issues[0].primary.unwrap().range,
            TextRange { start: 1, end: 12 }
        );
    }
}

#[test]
fn comparisons_and_explicit_casts_keep_the_inner_boolean_result() {
    let (mut body, group) = condition();
    let right = body.nodes.push_expr(fact(
        Type::Bool,
        ExpressionKind::Literal("True".into()),
        17,
        21,
    ));
    for operator in [BinaryOperator::Equal, BinaryOperator::NotEqual] {
        let condition = body.nodes.push_expr(fact(
            Type::Bool,
            ExpressionKind::Binary {
                operator: operator.at(body[right].span),
                left: group,
                right,
            },
            0,
            21,
        ));
        assert_eq!(
            warnings(&body, condition),
            [] as [folio_diagnostics::Diagnostic; 0]
        );
    }
    let cast = body.nodes.push_expr(fact(
        Type::Bool,
        ExpressionKind::Cast {
            value: group,
            target: Type::Bool,
        },
        0,
        21,
    ));
    assert_eq!(
        warnings(&body, cast),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}
