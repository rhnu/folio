use super::*;

#[test]
fn recovered_event_parameters_keep_their_definitions_and_call_slots() {
    let file = FileId(0);
    let source = "ScriptName Example
Event Receive(Int, Int amount = 4, Int scale = 8)
 Int result = amount + scale
EndEvent
Function Run()
 Receive(scale = 5)
 Receive(2)
EndFunction
";
    let mut host = crate::AnalysisHost::new();
    host.upsert(
        file,
        folio_source::Revision(1),
        source.into(),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let view = host.view();
    let issues = view.diagnostics(file).unwrap();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].code, "papyrus.syntax");
    let script = view.hir(file).unwrap();
    let mut calls = script
        .expressions()
        .filter_map(|(_, expr)| match &expr.kind {
            ExpressionKind::Call {
                arguments,
                parameter_defaults,
                ..
            } => Some((arguments, parameter_defaults)),
            _ => None,
        });
    let (named, defaults) = calls.next().unwrap();
    assert_eq!(named[0].parameter, Some(1));
    assert_eq!(defaults, &[Some((Type::Int, "4".into())), None]);
    let (positional, defaults) = calls.next().unwrap();
    assert_eq!(positional[0].parameter, Some(0));
    assert_eq!(defaults, &[None, Some((Type::Int, "8".into()))]);
    for name in ["amount", "scale"] {
        let reference = source.match_indices(name).nth(1).unwrap().0;
        let definition = view.definition(file, reference).unwrap();
        assert_eq!(definition.range.start, source.find(name).unwrap(), "{name}");
        assert_eq!(&source[definition.range.start..definition.range.end], name);
    }
}

#[test]
fn omitted_arguments_reuse_the_declarations_decoded_string() {
    let file = FileId(0);
    let mut host = crate::AnalysisHost::new();
    let source = r#"ScriptName Example
Function Note(String value = "a\nb") Native
String Property Label = "雪\t!" AutoReadOnly
Function Run()
 Note()
 Note()
EndFunction
"#;
    host.upsert(
        file,
        folio_source::Revision(1),
        source.into(),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let view = host.view();
    assert_eq!(view.diagnostics(file).unwrap(), []);
    let located = view.located_declarations(file).unwrap();
    let script = view.hir(file).unwrap();
    let Declaration::Function { parameters, .. } = &located[1].declaration else {
        panic!("missing function declaration")
    };
    let ParameterDefault::Literal(default) = &script.members[0].parameters[0].default else {
        panic!("missing default")
    };
    for (syntax, hir) in [
        (parameters[0].default.as_ref().unwrap(), default),
        (
            located[2].initializer.as_ref().unwrap(),
            script.members[1].initial_literal.as_ref().unwrap(),
        ),
    ] {
        assert!(std::ptr::eq(syntax.value().unwrap(), hir.value().unwrap()));
    }
    assert_eq!(default.spelling(), r#""a\nb""#);
    let Some(folio_hir::ConstantValue::String(decoded)) = default.value() else {
        panic!("expected string")
    };
    assert_eq!(decoded.as_ref(), "a\nb");
    let mut calls = 0;
    for (_, expr) in script.expressions() {
        if let ExpressionKind::Call {
            parameter_defaults, ..
        } = &expr.kind
        {
            let Some((Type::String, argument)) = &parameter_defaults[0] else {
                panic!("missing applied default")
            };
            let Some(folio_hir::ConstantValue::String(actual)) = argument.value() else {
                panic!("expected string")
            };
            assert!(Arc::ptr_eq(decoded, actual));
            calls += 1;
        }
    }
    assert_eq!(calls, 2);
}

/// Exercise the same call contract through source and decoded dependency declarations.
fn host_with_calls(calls: &str, external: bool) -> crate::AnalysisHost {
    let mut host = crate::AnalysisHost::new();
    if external {
        host.set_external_declarations(vec![decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"Api","members":[{"name":"Travel","kind":"function","parameters":[{"name":"destination","ty":"Int","default":{"kind":"literal","value":"-1"}},{"name":"driver","ty":"Api"}]}]}]}"#).unwrap()]);
    } else {
        host.upsert(
            FileId(1),
            folio_source::Revision(1),
            std::sync::Arc::from(
                "ScriptName Api\nFunction Travel(Int destination = -1, Api driver) Native\n",
            ),
            folio_papyrus::PapyrusDialect::Skyrim,
        )
        .unwrap();
    }
    host.upsert(
        FileId(0),
        folio_source::Revision(1),
        std::sync::Arc::from(format!(
            "ScriptName Demo Extends Api\nFunction Run(Api driver)\n{calls}\nEndFunction\n"
        )),
        folio_papyrus::PapyrusDialect::Skyrim,
    )
    .unwrap();
    host
}

#[test]
fn nontrailing_defaults_bind_named_and_positional_calls_by_parameter_slot() {
    for external in [false, true] {
        let host = host_with_calls(
            "Travel(driver = driver)\nTravel(-1, driver)\nTravel(driver = driver, destination = 5)\nTravel(5, driver = driver)",
            external,
        );
        let view = host.view();
        assert_eq!(
            view.project_diagnostics(),
            [] as [folio_diagnostics::Diagnostic; 0]
        );
        let issues = view.diagnostics(FileId(0)).unwrap();
        assert!(issues.is_empty(), "{issues:?}");
        if !external {
            assert_eq!(
                view.diagnostics(FileId(1)).unwrap(),
                [] as [folio_diagnostics::Diagnostic; 0]
            );
        }
        let script = view.hir(FileId(0)).unwrap();
        let body = &script.bodies[0];
        let calls = &body.entry;
        assert_eq!(calls.len(), 4);
        for (statement, ordinals, defaults) in [
            (
                &calls[0],
                vec![1],
                vec![Some((Type::Int, "-1".into())), None],
            ),
            (&calls[1], vec![0, 1], vec![None, None]),
            (&calls[2], vec![1, 0], vec![None, None]),
            (&calls[3], vec![0, 1], vec![None, None]),
        ] {
            let Statement::Expression(call) = &body[*statement] else {
                panic!("expected call")
            };
            let ExpressionKind::Call {
                arguments,
                parameter_defaults,
                ..
            } = &body[*call].kind
            else {
                panic!("expected call")
            };
            assert_eq!(
                arguments
                    .iter()
                    .map(|arg| arg.parameter)
                    .collect::<Option<Vec<_>>>(),
                Some(ordinals)
            );
            assert_eq!(parameter_defaults, &defaults);
        }
    }
}

#[test]
fn nontrailing_defaults_do_not_hide_required_gaps_or_invalid_bindings() {
    for external in [false, true] {
        for (call, expected) in [
            ("Travel()", vec!["semantic.argument-count"]),
            ("Travel(5)", vec!["semantic.argument-count"]),
            (
                "Travel(driver)",
                vec!["semantic.argument-count", "semantic.argument-type"],
            ),
            ("Travel(driver = 5)", vec!["semantic.argument-type"]),
            (
                "Travel(driver = driver, driver = driver)",
                vec!["semantic.duplicate-argument"],
            ),
            (
                "Travel(driver = driver, missing = 5)",
                vec!["semantic.unknown-argument"],
            ),
        ] {
            let host = host_with_calls(call, external);
            let issues = host.view().diagnostics(FileId(0)).unwrap();
            let mut codes: Vec<_> = issues.iter().map(|issue| issue.code.as_str()).collect();
            codes.sort_unstable();
            assert_eq!(codes, expected, "{call}, external={external}: {issues:?}");
        }
    }
}
