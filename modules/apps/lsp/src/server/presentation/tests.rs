use serde_json::json;

use super::*;

#[test]
fn trusted_markdown_treats_documentation_as_prose() {
    let escaped = prose("[run](command:evil) <img>");
    assert!(escaped.contains(r"\[run\]\(command:evil\)"));
    assert!(escaped.contains("&lt;img&gt;"));
}

#[test]
fn reed_help_uses_its_own_fences_and_guide_in_a_papyrus_project() {
    let hover = folio_ide::Hover {
        source: SourceLanguage::Reed,
        type_info: None,
        symbol: None,
        declaration: "defer".into(),
        documentation: Some("Runs cleanup.".into()),
        language: Some(folio_ide::LanguageHelp {
            example: Some("defer { Close(); }"),
            reference_url: "https://example.org/reed",
        }),
        details: Vec::new(),
        span: None,
        owner_script: None,
    };
    let mut settings = settings::EditorSettings::default();
    let render = |markdown, settings: &settings::EditorSettings| {
        hover_text(&hover, None, settings, markdown, &[])
    };
    let text = render(true, &settings);
    assert!(text.starts_with("Reed\n\n~~~reed\ndefer\n~~~"));
    assert!(text.contains("~~~reed\ndefer { Close(); }\n~~~"));
    assert!(text.contains("[Reed language guide](https://example.org/reed)"));
    let plain = render(false, &settings);
    assert!(plain.contains("Reed language guide: https://example.org/reed"));
    assert!(!plain.contains("~~~"));
    settings.hover.documentation = false;
    let header = render(true, &settings);
    assert!(header.contains("~~~reed\ndefer\n~~~"));
    assert!(!header.contains("Close()"));
    assert!(!header.contains("https:"));
}

#[test]
fn command_arguments_round_trip_unicode_and_reserved_characters() {
    let args = json!(["file:///D:/Mod%20API.psc", {"line":4,"character":2}, "说明"]);
    let link = command_link("Declaration", "folio.openLocation", &args);
    let encoded = link.split_once('?').unwrap().1.strip_suffix(')').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&percent_decode(encoded).unwrap()).unwrap(),
        args
    );
}

#[test]
fn virtual_uris_are_names_not_paths() {
    assert_ne!(virtual_uri("mod1", "Game"), virtual_uri("mod2", "Game"));
    assert_eq!(virtual_project(&virtual_uri("mod2", "Game")), Some("mod2"));
    assert_eq!(
        virtual_owner(&virtual_uri("mod1", "MyScript")),
        Some(("MyScript".into(), SourceLanguage::default()))
    );
    assert_eq!(
        virtual_owner("folio-declaration:/mod1/CK.REED"),
        Some(("CK".into(), SourceLanguage::Reed))
    );
    assert!(virtual_owner("folio-declaration:/mod1/..%2Fsecret.psc").is_none());
    assert!(virtual_owner("folio-declaration:/mod1/..%2Fsecret.reed").is_none());
}

#[test]
fn code_fences_cannot_be_terminated_by_string_defaults() {
    let rendered = code(
        "Function Run(String s = \"~~~p\")",
        SourceLanguage::Papyrus(PapyrusDialect::Skyrim),
    );
    assert!(rendered.starts_with("~~~~papyrus\n"));
    assert!(rendered.ends_with("\n~~~~"));
}

#[test]
fn long_signatures_wrap_only_between_parameters() {
    let declaration = "String Function LongFunctionName(String firstParameter = \"a,b with many characters in the literal\", Int secondParameter = 12) Native";
    let rendered = readable_declaration(declaration, PapyrusDialect::Skyrim);
    assert!(rendered.contains("\"a,b with many characters in the literal\""));
    assert!(rendered.contains("\n    Int secondParameter = 12"));
    assert!(rendered.ends_with(") Native"));
    let before = folio_papyrus::lex(declaration, PapyrusDialect::Skyrim)
        .into_iter()
        .filter(|token| {
            !matches!(
                token.kind,
                folio_papyrus::SyntaxKind::Whitespace
                    | folio_papyrus::SyntaxKind::Newline
                    | folio_papyrus::SyntaxKind::Continuation
            )
        })
        .map(|token| token.text(declaration).to_owned())
        .collect::<Vec<_>>();
    let after = folio_papyrus::lex(&rendered, PapyrusDialect::Skyrim)
        .into_iter()
        .filter(|token| {
            !matches!(
                token.kind,
                folio_papyrus::SyntaxKind::Whitespace
                    | folio_papyrus::SyntaxKind::Newline
                    | folio_papyrus::SyntaxKind::Continuation
            )
        })
        .map(|token| token.text(&rendered).to_owned())
        .collect::<Vec<_>>();
    assert_eq!(before, after);
}

#[test]
fn compact_views_keep_the_nullable_read_without_repeating_the_signature() {
    let item = folio_ide::Hover {
        source: SourceLanguage::Reed,
        symbol: None,
        declaration: r#"form Shield: Spell = "Magic.esp" @ 0x801"#.into(),
        type_info: Some(folio_ide::TypeInfo::Read(folio_hir::Type::Nullable(
            Box::new(folio_hir::Type::Script("Spell".into())),
        ))),
        documentation: Some("Lookup help".into()),
        language: None,
        details: vec![],
        span: None,
        owner_script: Some("Demo".into()),
    };
    let mut settings = settings::EditorSettings::default();
    settings.hover.details = false;
    settings.hover.documentation = false;
    for markdown in [true, false] {
        let text = hover_text(&item, Some("demo package"), &settings, markdown, &[]);
        assert!(text.contains("Spell?"));
        assert!(!text.contains("demo package"));
        assert!(!text.contains("Lookup help"));
    }
    let doc = completion_documentation(&item, &settings.hover).unwrap();
    assert!(doc.contains("Spell?"));
    assert!(!doc.contains(&item.declaration));
}
