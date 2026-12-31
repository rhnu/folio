use super::*;

fn external_declaration_range(
    text: &str,
    symbol: &Symbol,
    dialect: PapyrusDialect,
) -> Option<TextRange> {
    psc_document(symbol_script(symbol)?, text.into(), dialect).span(symbol)
}

#[test]
fn edited_dependency_replaces_its_index_but_older_readers_keep_the_original() {
    let view = crate::tests::project(&[("Main", "ScriptName Main\n")]);
    let symbol = Symbol::Member {
        namespace: MemberNamespace::Callable,
        script: "Api".into(),
        name: "Work".into(),
    };
    let read = |text: &str| view.psc_document("Api", text.into(), PapyrusDialect::Skyrim);
    let original = read("ScriptName Api\nFunction Work() Native\n");
    let edited = read("ScriptName Api\nFunction Other() Native\n");
    assert_eq!(edited.span(&symbol), None);
    let span = original.span(&symbol).unwrap();
    assert_eq!(original.symbol_at(span.start), Some(symbol));
    assert_eq!(
        edited.symbol_at(span.start),
        Some(Symbol::Member {
            namespace: MemberNamespace::Callable,
            script: "Api".into(),
            name: "Other".into()
        })
    );
    assert_eq!(&original.text[span.start..span.end], "Work");
}

#[test]
fn a_recovered_keyword_is_not_an_external_declaration() {
    let text = "ScriptName Api\nFunction If() Native\nFunction Work() Native\n";
    let document = psc_document("Api", text.into(), PapyrusDialect::Skyrim);
    assert_eq!(document.symbol_at(text.find("If").unwrap()), None);
    assert!(matches!(
        document.symbol_at(text.find("Work").unwrap()),
        Some(Symbol::Member { .. })
    ));
}

#[test]
fn inverse_declaration_navigation_preserves_state_and_type_owner() {
    let text = "Scriptname Child Extends Base\nState Busy\n Function Work()\n EndFunction\nEndState\nBase Property Owner Auto\n";
    let view = crate::tests::project(&[]);
    let source = view.psc_document("child", text.into(), PapyrusDialect::Skyrim);
    let state = Symbol::State {
        script: "Child".into(),
        name: "Busy".into(),
    };
    let span = source.span(&state).unwrap();
    assert_eq!(&text[span.start..span.end], "Busy");
    assert_eq!(source.symbol_at(span.start), Some(state));
    assert_eq!(
        source.symbol_at(text.find("Work").unwrap()),
        Some(Symbol::StateMember {
            script: "Child".into(),
            state: "Busy".into(),
            name: "Work".into()
        })
    );
    assert_eq!(
        source.symbol_at(text.find("Base").unwrap()),
        Some(Symbol::Script("Base".into()))
    );
    assert_eq!(
        source.symbol_at(text.find("Owner").unwrap()),
        Some(Symbol::Member {
            namespace: folio_hir::MemberNamespace::Property,
            script: "Child".into(),
            name: "Owner".into()
        })
    );
}

#[test]
fn locates_inherited_member_in_its_state_and_ignores_body_locals() {
    let text = "ScriptName Base\nFunction Pulse()\n Int value\nEndFunction\nState Busy\n Function Pulse() Native\nEndState\n";
    let symbol = Symbol::StateMember {
        script: "base".into(),
        state: "busy".into(),
        name: "pulse".into(),
    };
    let range = external_declaration_range(text, &symbol, PapyrusDialect::Skyrim).unwrap();
    assert_eq!(&text[range.start..range.end], "Pulse");
    assert_eq!(text[..range.start].lines().count(), 6);
    assert!(
        external_declaration_range(
            text,
            &Symbol::Member {
                namespace: folio_hir::MemberNamespace::Variable,
                script: "Base".into(),
                name: "value".into()
            },
            PapyrusDialect::Skyrim
        )
        .is_none()
    );
}

#[test]
fn locates_script_property_and_variable_name_spans() {
    let text = "ScriptName Base\nInt value\nInt Property Count Auto\n";
    for symbol in [
        Symbol::Script("base".into()),
        Symbol::Member {
            namespace: folio_hir::MemberNamespace::Variable,
            script: "Base".into(),
            name: "value".into(),
        },
        Symbol::Member {
            namespace: folio_hir::MemberNamespace::Property,
            script: "Base".into(),
            name: "count".into(),
        },
    ] {
        let range = external_declaration_range(text, &symbol, PapyrusDialect::Skyrim).unwrap();
        let expected = match &symbol {
            Symbol::Script(_) => "Base",
            Symbol::Member { name, .. } => name,
            _ => unreachable!(),
        };
        assert!(text[range.start..range.end].eq_ignore_ascii_case(expected));
    }
}

#[test]
fn exported_property_and_callable_with_same_spelling_round_trip_independently() {
    let text = "ScriptName Base\nInt Property Value Auto\nInt Function Value() Native\n";
    let view = crate::tests::project(&[]);
    let source = view.psc_document("Base", text.into(), PapyrusDialect::Skyrim);
    for (namespace, at) in [
        (MemberNamespace::Property, text.find("Value").unwrap()),
        (MemberNamespace::Callable, text.rfind("Value").unwrap()),
    ] {
        let symbol = Symbol::Member {
            namespace,
            script: "Base".into(),
            name: "Value".into(),
        };
        let range = external_declaration_range(text, &symbol, PapyrusDialect::Skyrim).unwrap();
        assert_eq!(range.start, at);
        assert_eq!(source.symbol_at(at), Some(symbol));
    }
}

#[test]
fn refuses_wrong_script_and_ambiguous_member() {
    let text = "ScriptName Base\nFunction Value() Native\nInt Function Value() Native\n";
    let view = crate::tests::project(&[]);
    let source = view.psc_document("Base", text.into(), PapyrusDialect::Skyrim);
    for byte in [text.find("Value").unwrap(), text.rfind("Value").unwrap()] {
        assert_eq!(source.symbol_at(byte), None);
    }
    assert!(
        external_declaration_range(
            text,
            &Symbol::Script("Other".into()),
            PapyrusDialect::Skyrim
        )
        .is_none()
    );
    assert!(
        external_declaration_range(
            text,
            &Symbol::Member {
                namespace: folio_hir::MemberNamespace::Callable,
                script: "Base".into(),
                name: "Value".into()
            },
            PapyrusDialect::Skyrim
        )
        .is_none()
    );
}

#[test]
fn flag_spellings_remain_navigable_only_in_type_and_script_positions() {
    let text = "ScriptName Example Extends Hidden Tag\nConditional Property Link Auto Hidden\n";
    let view = crate::tests::project(&[]);
    let source = view.psc_document("Example", text.into(), PapyrusDialect::Skyrim);
    for name in ["Hidden", "Conditional"] {
        assert_eq!(
            source.symbol_at(text.find(name).unwrap()),
            Some(Symbol::Script(name.into()))
        );
    }
    for flag in ["Tag", "Hidden"] {
        assert_eq!(source.symbol_at(text.rfind(flag).unwrap()), None);
    }
}

#[test]
fn direct_dependency_parameter_uses_the_correct_callable_and_span() {
    let text =
        "ScriptName Api\nFunction Other(Int count) Native\nFunction Fetch(Int count = 1) Native\n";
    let symbol = Symbol::Parameter {
        owner: Box::new(Symbol::Member {
            namespace: MemberNamespace::Callable,
            script: "Api".into(),
            name: "Fetch".into(),
        }),
        name: "count".into(),
    };
    let range = external_declaration_range(text, &symbol, PapyrusDialect::Skyrim).unwrap();
    assert_eq!(range.start, text.rfind("count").unwrap());
    let view = crate::tests::project(&[("Main", "ScriptName Main\n")]);
    let src = view.psc_document("Api", text.into(), PapyrusDialect::Skyrim);
    assert_eq!(src.symbol_at(range.start), Some(symbol));
}
