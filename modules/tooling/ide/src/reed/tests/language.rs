use super::{FileId, SourceLanguage, completion, hover, semantic_tokens, sources};
use crate::SemanticTokenKind;

#[test]
fn match_and_mask_operators_explain_their_own_syntactic_role() {
    let source = r#"script Panel;
        enum Mode: Int { Auto = 0, Manual = 1 }
        flags Access: Int { Read = 1, Write = 2 }
        form Shield: Spell = "Magic.esp" @ 0x801;
        fn Run(choice: Int) {
            let flags = Access.Read | Access.Write;
            let form = flags & Access.Read;
            let ok = match choice { Mode.Auto | Mode.Manual => true, _ => false };
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let tokens = semantic_tokens(&view, file);
    let at = |word: &str| source.find(word).unwrap();
    let inspect = |word| hover(&view, file, at(word)).unwrap();
    for word in ["enum", "flags", "form", "match", "_"] {
        let token = tokens.iter().find(|t| t.range.start == at(word)).unwrap();
        assert_eq!(token.kind, SemanticTokenKind::Keyword, "{word}");
        let help = inspect(word);
        assert_eq!(help.span.unwrap().range, token.range);
        assert_eq!(help.declaration, word);
        assert!(help.language.unwrap().example.is_some());
        if word != "_" {
            let items = completion(view.analysis(), file, at(word) + 2, &|| false).unwrap();
            let keyword = items.iter().find(|item| item.label == word).unwrap();
            assert_eq!(keyword.documentation, help.documentation);
        }
    }
    for word in ["flags =", "form ="] {
        assert_eq!(inspect(word).language, None);
    }
    for word in ["| Access", "| Mode", "& Access", "=> true", "@ 0x"] {
        let help = inspect(word);
        assert!(help.language.unwrap().example.is_some());
        assert!(help.documentation.is_some());
    }
    assert_ne!(
        inspect("| Access").documentation,
        inspect("| Mode").documentation
    );
    assert_eq!(inspect("0x801").details, ["Value of literal: 2049"]);
}

#[test]
fn signed_literal_previews_preserve_spelling_ranges_and_skip_trivia() {
    let source = r#"script Sample;
        fn Test(items: Int[]?) {
            let n = -2147483648;
            let f = -1.25;
            let mask = 0xFFFFFFFF - 4;
            let name = "雪\n🦊";
            let ok = true && !false;
            let empty = items == none;
            let bad = 2147483649;
            let invalid = "\q";
            // for i in 0..10
            /* defer { return; } */
        }"#;
    let view = sources(&[source]);
    let inspect = |needle: &str| hover(&view, FileId(0), source.find(needle).unwrap());
    for (needle, title, value) in [
        ("2147483648", "Int", "-2147483648"),
        ("1.25", "Float", "-1.25"),
        ("0xFF", "Int", "-1"),
        ("4;", "Int", "4"),
        ("雪", "String", r#""雪\n🦊""#),
        ("true", "Bool", "true"),
        ("false", "Bool", "false"),
        ("none", "none", "none"),
    ] {
        let item = inspect(needle).unwrap();
        assert_eq!(item.declaration, title);
        assert_eq!(item.details, [format!("Value of literal: {value}")]);
        assert_eq!(item.language.unwrap().source, SourceLanguage::Reed);
    }
    let span = inspect("2147483648").unwrap().span.unwrap().range;
    assert_eq!(&source[span.start..span.end], "-2147483648");
    assert_eq!(inspect("Int[]?").unwrap().declaration, "Int[]?");
    for needle in ["2147483649", r#""\q"#] {
        assert!(inspect(needle).unwrap().details[0].starts_with("Invalid"));
    }
    for needle in ["for i", "defer", "/*", " = "] {
        assert!(inspect(needle).is_none(), "{needle}");
    }
}

#[test]
fn keyword_highlighting_and_help_cover_patterns_cleanup_names_and_iteration() {
    let source = r#"script Tracker;
        @unmangled var active: Bool;
        state Ready {}
        export event OnStart() {}
        fn Run(items: Int[]?) {
            defer { active = false; }
            if let [first, .., last] = items {
                for i in (first..last).rev() {
                    if i < 0 { continue; }
                    if i > 5 { break; }
                    let label = $"state {stateof(Ready)} at {i}";
                    let name = nameof(OnStart);
                }
            }
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let tokens = semantic_tokens(&view, file);
    let at = |needle: &str| source.find(needle).unwrap();
    for word in [
        "if let", "let [", "defer", "for i", "in (", "continue", "break", "stateof", "nameof",
    ] {
        let byte = at(word);
        let index = tokens.iter().find(|t| t.range.start == byte).unwrap();
        assert_eq!(index.kind, SemanticTokenKind::Keyword, "{word}");
        let help = hover(&view, file, byte).unwrap();
        assert_eq!(help.span.unwrap().range, index.range);
        assert!(help.language.unwrap().example.is_some());
        assert!(help.documentation.is_some());
    }
    let inspect = |needle| hover(&view, file, at(needle)).unwrap();
    assert_eq!(inspect("let [").declaration, "if let");
    assert_eq!(
        inspect("[first").declaration,
        inspect(".., last").declaration
    );
    assert_ne!(
        inspect(".., last").documentation,
        inspect("..last").documentation
    );
    assert_eq!(inspect("rev()").declaration, "rev()");
    assert_eq!(inspect("unmangled").declaration, "@unmangled");
    assert!(inspect("state {").declaration.contains("String"));
    assert!(inspect("i}").declaration.starts_with("for i in"));
    assert!(inspect("Ready)").symbol.is_some());
    assert!(inspect("OnStart)").symbol.is_some());
    let options = completion(view.analysis(), file, at("defer") + 3, &|| false).unwrap();
    let option = options.iter().find(|item| item.label == "defer").unwrap();
    assert!(option.documentation.is_some());
}

#[test]
fn contextual_words_do_not_hide_symbols_or_leak_into_text() {
    let source = r#"script Tracker;
        var count: Int;
        property Count: Int {
            get => count;
            set(get) { count = get; }
        }
        fn rev(): Int[] => [count];
        fn Run() {
            let label = "defer";
            let msg = $"for {self.Count}";
            for i in self.rev() { count += i; }
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let inspect = |needle: &str| hover(&view, file, source.find(needle).unwrap()).unwrap();
    assert_eq!(inspect("defer").declaration, "String");
    assert!(inspect("get =>").documentation.is_some());
    assert!(inspect("set(").documentation.is_some());
    assert!(inspect("get;").language.is_none());
    assert!(inspect("rev() {").declaration.contains("fn rev"));
    let receiver = inspect("self.Count");
    assert_eq!(receiver.declaration, "self: Tracker");
    assert!(receiver.symbol.is_some());
    assert!(receiver.documentation.is_some());
    let tokens = semantic_tokens(&view, file);
    for needle in ["get)", "for {", "defer", "rev() {"] {
        let start = source.find(needle).unwrap();
        assert!(
            !tokens
                .iter()
                .any(|t| t.range.start == start && t.kind == SemanticTokenKind::Keyword)
        );
    }
}
