use super::*;

#[test]
fn outline_presents_source_types_signatures_and_form_read_types() {
    let source = r#"script Demo: Base {
        flags Tags: Int { Read = 1 }
        form Shield: Spell = "Demo.esp" @ 0x801;
        var count: Int = 0;
        property Owner: Actor?;
        fn Get(actors: Actor[]?, index: Int = 0): Actor? => none;
    }"#;
    let outline = syntax_outline(source, SourceLanguage::Reed);
    assert!(outline[0].detail.contains("Base"));
    let items = &outline[0].children;
    assert_eq!(items[0].detail, "flags: Int");
    assert_eq!(items[0].children[0].detail, "= 1");
    assert_eq!(items[1].detail, "form Spell?");
    assert_eq!(items[2].detail, "var: Int");
    assert_eq!(items[3].detail, "Actor?");
    assert_eq!(
        items[4].detail,
        "(actors: Actor[]?, index: Int = 0): Actor?"
    );
}

#[test]
fn readonly_modifiers_follow_uses_across_bindings_and_files() {
    let api = "module Math; pub const Bonus: Int = 9;";
    let owner = "script Demo; var total: Int = 1; let start: Int = 2;";
    let source = "impl Demo; import Math.Bonus;
        fn Add(delta: Int): Int {
            var saved = total;
            let amount = start + delta;
            saved += amount;
            saved + Bonus
        }";
    let view = sources(&[api, owner, source]);
    let tokens = semantic_tokens(&view, FileId(2));
    for (name, expected) in [
        ("total", false),
        ("start", true),
        ("amount", true),
        ("saved", false),
        ("delta", true),
        ("Bonus", true),
    ] {
        let at = source.rfind(name).unwrap();
        let token = tokens.iter().find(|token| token.range.start == at).unwrap();
        assert!(!token.declaration);
        assert_eq!(token.readonly, expected, "{name}");
    }
}
