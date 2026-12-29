use folio_hir::{
    Binding, BodyNodes, CallTarget, DeclarationFact, ExpressionFact, MemberFact, NameRef, OwnerId,
    ParameterDefault, ParameterFact, Script, SourceLanguage, Type,
};
use folio_source::{FileId, TextRange};

use super::{
    super::{super::DefinitionIndex, Catalog, Names, Unit, UnitAnalysis, internal},
    *,
};

fn fixture() -> (WorkingAnalysis, World) {
    (
        WorkingAnalysis {
            units: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            index: DefinitionIndex::default(),
            project_diagnostics: Vec::new(),
        },
        World {
            folio: Catalog::default(),
            scripts: BTreeMap::new(),
        },
    )
}

fn symbol(owner: &str, name: &str) -> Symbol {
    Symbol::Member {
        namespace: MemberNamespace::Callable,
        script: owner.into(),
        name: internal(owner, name),
    }
}

fn synthetic_body(at: SourceSpan, member: MemberId, owner: &Symbol, target: (&str, &str)) -> Body {
    let name_ref = |text: &str| NameRef {
        text: text.into(),
        span: at,
    };
    let mut nodes = BodyNodes::default();
    let argument = nodes.push_expr(ExpressionFact {
        span: at,
        ty: Type::Int,
        kind: ExpressionKind::Place(folio_hir::Place::Frame),
        binding: Some(Binding {
            name: name_ref("arg"),
            symbol: Symbol::Parameter {
                owner: Box::new(owner.clone()),
                name: "arg".into(),
            },
            definition: Some(at),
        }),
        conversion: None,
    });
    let declare = nodes.push_stmt(Statement::Variable {
        declaration: DeclarationFact {
            symbol: Symbol::Local {
                owner: Box::new(owner.clone()),
                name: "value".into(),
                identity: 23,
            },
            ty: Type::Int,
            span: at,
        },
        value: Some(argument),
    });
    let (script_name, method) = target;
    let callee = nodes.push_expr(ExpressionFact {
        span: at,
        ty: Type::Void,
        kind: ExpressionKind::Reference(name_ref(method)),
        binding: Some(Binding {
            name: name_ref(method),
            symbol: symbol(script_name, method),
            definition: None,
        }),
        conversion: None,
    });
    let call = nodes.push_expr(ExpressionFact {
        span: at,
        ty: Type::Void,
        binding: None,
        conversion: None,
        kind: ExpressionKind::Call {
            callee,
            arguments: vec![],
            parameter_defaults: vec![Some((Type::Int, "1".into()))],
            target: Some(CallTarget {
                name: internal(script_name, method),
                dispatch: Dispatch::Global {
                    script: script_name.into(),
                },
                parameters: vec![Type::Int],
            }),
        },
    });
    let invoke = nodes.push_stmt(Statement::Expression(call));
    Body {
        member,
        nodes,
        entry: vec![declare, invoke],
    }
}

/// Every synthetic function has an optional parameter, a local initialized
/// from it and one call to a second function.
fn add(
    fixture: &mut (WorkingAnalysis, World),
    owner: &str,
    name: &str,
    policy: Option<InlinePolicy>,
    target: (&str, &str),
) -> OwnerId {
    let (analysis, world) = fixture;
    let file = FileId(u32::try_from(analysis.units.len()).unwrap());
    let unit = world
        .folio
        .units
        .entry(owner.into())
        .or_insert_with(|| Unit {
            id: OwnerId { file, ordinal: 0 },
            module: policy.is_some(),
            names: Names::default(),
            span: SourceSpan {
                file,
                range: TextRange { start: 0, end: 5 },
            },
        });
    let at = unit.span;
    let script = &mut analysis
        .units
        .entry(unit.id)
        .or_insert_with(|| UnitAnalysis {
            prior: None,
            diagnostics: Vec::new(),
            script: Script {
                language: SourceLanguage::Folio,
                name: Some(NameRef {
                    text: owner.into(),
                    span: at,
                }),
                ..Script::default()
            },
        })
        .script;
    let member = MemberId(script.members.len());
    let owner = symbol(owner, name);
    script
        .bodies
        .push(synthetic_body(at, member, &owner, target));
    script.members_mut().push(MemberFact {
        symbol: owner,
        ty: Type::Void,
        span: at,
        flags: vec![],
        initial_literal: None,
        kind: HirMemberKind::Function {
            global: true,
            native: false,
            event: false,
        },
        parameters: vec![ParameterFact {
            name: "arg".into(),
            ty: Type::Int,
            default: ParameterDefault::Literal("1".into()),
            span: at,
        }],
    });
    if let Some(policy) = policy {
        script.inline.insert(member, policy);
    }
    unit.id
}

#[test]
fn a_shared_recursive_helper_is_local_to_each_script_and_keeps_its_source() {
    let mut env = fixture();
    let left = add(&mut env, "First", "Main", None, ("Tools", "Outer"));
    let right = add(&mut env, "Second", "Main", None, ("Tools", "Outer"));
    let outer = add(
        &mut env,
        "Tools",
        "Outer",
        Some(InlinePolicy::Prefer),
        ("Extra", "Inner"),
    );
    add(
        &mut env,
        "Tools",
        "Unused",
        Some(InlinePolicy::Prefer),
        ("Tools", "Outer"),
    );
    let inner = add(
        &mut env,
        "Extra",
        "Inner",
        Some(InlinePolicy::Always),
        ("Tools", "Outer"),
    );
    let original = env.0.units[&outer].script.clone();
    attach_modules(&mut env.0, &env.1, &|| false).unwrap();
    assert_eq!(env.0.units[&outer].script, original);
    assert!(env.0.units.values().all(|unit| unit.diagnostics.is_empty()));
    for (id, owner) in [(left, "First"), (right, "Second")] {
        let script = &env.0.units[&id].script;
        assert_eq!(script.module_helpers.len(), 2);
        assert_eq!(script.members.len(), 3);
        for body in &script.bodies {
            let member = &script.members[body.member.0];
            if script.module_helpers.contains(&body.member) {
                let expected = if member.span.file == outer.file {
                    InlinePolicy::Prefer
                } else {
                    assert_eq!(member.span.file, inner.file);
                    InlinePolicy::Always
                };
                assert_eq!(script.inline[&body.member], expected);
            }
            assert!(matches!(&member.symbol,Symbol::Member{script,..} if script == owner));
            for expr in body.nodes.expressions() {
                if let ExpressionKind::Call {
                    target: Some(call),
                    callee,
                    ..
                } = &expr.kind
                {
                    assert!(matches!(&call.dispatch,Dispatch::Global{script} if script == owner));
                    assert!(matches!(&body[*callee].binding.as_ref().unwrap().symbol,
                        Symbol::Member{script,name,..} if script == owner && name == &call.name));
                }
            }
            let Statement::Variable {
                declaration,
                value: Some(arg),
            } = &body[body.entry[0]]
            else {
                panic!("expected local declaration");
            };
            assert!(
                matches!(&declaration.symbol,Symbol::Local{owner,..} if **owner == member.symbol)
            );
            assert!(
                matches!(&body[*arg].binding.as_ref().unwrap().symbol,Symbol::Parameter{owner,..} if **owner == member.symbol)
            );
        }
    }
}

#[test]
fn a_mandatory_cycle_is_an_error_without_any_consuming_script() {
    let mut env = fixture();
    let a = add(&mut env, "A", "Do", Some(InlinePolicy::Always), ("B", "Do"));
    let b = add(&mut env, "B", "Do", Some(InlinePolicy::Always), ("A", "Do"));
    attach_modules(&mut env.0, &env.1, &|| false).unwrap();
    let issues: Vec<_> = env
        .0
        .units
        .values()
        .flat_map(|unit| &unit.diagnostics)
        .collect();
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].code, "folio.recursive-inline");
    let primary = issues[0].primary.unwrap().file;
    assert!(primary == a.file || primary == b.file);
    assert_ne!(primary, issues[0].related[0].span.file);
}
