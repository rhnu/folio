use folio_hir::{
    BodyNodes, CallTarget, ExpressionFact, ExpressionKind, InlinePolicy, MemberFact,
    MemberNamespace, NameRef, ParameterDefault, ParameterFact, SourceLanguage, Statement,
};
use folio_source::{FileId, TextRange};

use super::*;

fn span(file: u32) -> SourceSpan {
    SourceSpan {
        file: FileId(file),
        range: TextRange { start: 4, end: 12 },
    }
}

fn name(text: &str, file: u32) -> NameRef {
    NameRef {
        text: text.into(),
        span: span(file),
    }
}

fn definition(text: &str, file: u32) -> MemberFact {
    MemberFact {
        symbol: Symbol::Member {
            namespace: MemberNamespace::Callable,
            script: "Sample".into(),
            name: text.into(),
        },
        ty: Type::Int,
        kind: MemberKind::Function {
            global: true,
            native: false,
            event: false,
        },
        parameters: Vec::new(),
        flags: Vec::new(),
        span: span(file),
        initial_literal: None,
    }
}

fn expression(ty: Type, kind: ExpressionKind, file: u32) -> ExpressionFact {
    ExpressionFact {
        ty,
        kind,
        span: span(file),
        binding: None,
        conversion: None,
    }
}

fn add_function(
    script: &mut Script,
    file: u32,
    text: &str,
    call: Option<&str>,
    policy: Option<InlinePolicy>,
) {
    let member = MemberId(script.members.len());
    let mut nodes = BodyNodes::default();
    let kind = if let Some(method) = call {
        let callee = nodes.push_expr(expression(
            Type::Int,
            ExpressionKind::Reference(name(method, file)),
            file,
        ));
        ExpressionKind::Call {
            callee,
            target: Some(CallTarget {
                name: method.into(),
                dispatch: folio_hir::Dispatch::Global {
                    script: "Sample".into(),
                },
                parameters: Vec::new(),
            }),
            arguments: Vec::new(),
            parameter_defaults: Vec::new(),
        }
    } else {
        ExpressionKind::Literal("7".into())
    };
    let value = nodes.push_expr(expression(Type::Int, kind, file));
    let ret = nodes.push_stmt(Statement::Return {
        span: span(file),
        value: Some(value),
    });
    script.members_mut().push(definition(text, file));
    script.bodies.push(folio_hir::Body {
        member,
        nodes,
        entry: vec![ret],
    });
    if let Some(policy) = policy {
        script.inline.insert(member, policy);
        script.module_helpers.insert(member);
    }
}

fn source() -> Script {
    Script {
        language: SourceLanguage::Reed,
        name: Some(name("Sample", 1)),
        ..Default::default()
    }
}

#[test]
fn nested_expansion_tracks_the_entire_call_site_chain() {
    let mut script = source();
    add_function(&mut script, 1, "Main", Some("Read"), None);
    add_function(
        &mut script,
        2,
        "Read",
        Some("Constant"),
        Some(InlinePolicy::Prefer),
    );
    add_function(&mut script, 3, "Constant", None, Some(InlinePolicy::Always));
    let result = build(&script, &|| false).unwrap();
    assert_eq!(result.bodies.len(), 1);
    assert_eq!(result.inlining[&MemberId(1)], InlineDecision::Automatic);
    assert_eq!(result.inlining[&MemberId(2)], InlineDecision::Required);
    let main = &result.bodies[&MemberId(0)];
    let origin = main
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .find(|instruction| instruction.source.file == FileId(3))
        .unwrap()
        .expansion
        .unwrap();
    let nested = &main.expansions[origin.0];
    assert_eq!(nested.call_site.file, FileId(2));
    assert_eq!(
        main.expansions[nested.parent.unwrap().0].call_site.file,
        FileId(1)
    );
}

#[test]
fn recursion_retains_preferred_helpers_and_rejects_mandatory_cycles() {
    let mut script = source();
    add_function(&mut script, 1, "Main", Some("A"), None);
    add_function(&mut script, 2, "A", Some("B"), Some(InlinePolicy::Prefer));
    add_function(&mut script, 3, "B", Some("A"), Some(InlinePolicy::Prefer));
    let result = build(&script, &|| false).unwrap();
    assert_eq!(result.bodies.len(), 3);
    assert_eq!(
        result.inlining[&MemberId(1)],
        InlineDecision::RecursiveDependency
    );
    script
        .inline
        .values_mut()
        .for_each(|p| *p = InlinePolicy::Always);
    let Err(Error::Rejected(issues)) = build(&script, &|| false) else {
        panic!("recursive expansion must fail")
    };
    assert!(
        issues
            .iter()
            .any(|issue| issue.code == "lowering.recursive-inline")
    );
}

#[test]
fn a_nullable_receiver_needs_a_proof_before_array_length() {
    let mut script = source();
    let mut member = definition("Count", 1);
    let array = Type::Array(Box::new(Type::Int));
    let nullable = Type::Nullable(Box::new(array.clone()));
    member.parameters.push(ParameterFact {
        name: "items".into(),
        ty: nullable.clone(),
        default: ParameterDefault::Required,
        span: span(1),
    });
    let mut nodes = BodyNodes::default();
    let mut reference = expression(nullable, ExpressionKind::Place(folio_hir::Place::Frame), 1);
    reference.binding = Some(folio_hir::Binding {
        name: name("items", 1),
        symbol: Symbol::Parameter {
            owner: Box::new(member.symbol.clone()),
            name: "items".into(),
        },
        definition: Some(span(1)),
    });
    let read = nodes.push_expr(reference);
    let checked = nodes.push_expr(expression(array, ExpressionKind::AssumeSome(read), 1));
    let len = nodes.push_expr(expression(
        Type::Int,
        ExpressionKind::ArrayLength {
            array: read,
            name: name("Length", 1),
        },
        1,
    ));
    let ret = nodes.push_stmt(Statement::Return {
        span: span(1),
        value: Some(len),
    });
    script.members_mut().push(member);
    let mut body = folio_hir::Body {
        member: MemberId(0),
        nodes,
        entry: vec![ret],
    };
    let Err(Error::Rejected(issues)) = build_body(&script, &body, &|| false) else {
        panic!("missing proof")
    };
    assert!(
        issues
            .iter()
            .any(|issue| issue.code == "lowering.nullable-receiver")
    );
    body.nodes[len].kind = ExpressionKind::ArrayLength {
        array: checked,
        name: name("Length", 1),
    };
    assert!(build_body(&script, &body, &|| false).is_ok());
}

#[test]
fn shared_helpers_bound_transitive_expansion_even_when_each_body_is_small() {
    let mut script = source();
    add_function(&mut script, 1, "Main", Some("Outer"), None);
    add_function(
        &mut script,
        2,
        "Outer",
        Some("Leaf"),
        Some(InlinePolicy::Prefer),
    );
    add_function(&mut script, 3, "Leaf", None, Some(InlinePolicy::Prefer));
    // Each function has a modest number of calls. Duplicating both levels
    // would create more than sixty-five thousand copies of the innermost body.
    for body in &mut script.bodies[..2] {
        let ret = body.entry.pop().unwrap();
        let Statement::Return {
            value: Some(value), ..
        } = body[ret]
        else {
            panic!("expected returned call")
        };
        for _ in 0..256 {
            let call = body.nodes.push_expr(body[value].clone());
            body.entry
                .push(body.nodes.push_stmt(Statement::Expression(call)));
        }
        body.entry.push(ret);
    }
    let program = build(&script, &|| false).unwrap();
    assert_eq!(program.bodies.len(), 3);
    assert!(matches!(program.inlining[&MemberId(1)],
        InlineDecision::AboveThreshold { cost, limit } if cost > limit));
    for policy in script.inline.values_mut() {
        *policy = InlinePolicy::Always;
    }
    let Err(Error::Rejected(issues)) = build(&script, &|| false) else {
        panic!("mandatory expansion should exceed the script budget")
    };
    assert!(
        issues
            .iter()
            .any(|item| item.code == "lowering.inline-limit")
    );
}
