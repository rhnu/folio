use folio_analysis::{AnalysisHost, InputEdit, SourceContent};
use folio_source::Revision;

use super::*;

fn document(source: &str, language: SourceLanguage) -> IdeSnapshot {
    let mut host = AnalysisHost::new();
    host.apply_batch([InputEdit::Upsert {
        file: FileId(0),
        revision: Revision(1),
        source: SourceContent::Text(source.into(), language),
    }])
    .unwrap();
    IdeSnapshot::new(host.view(), false)
}

#[test]
fn only_direct_open_parentheses_and_commas_change_the_active_slot() {
    for (language, source) in [
        (
            SourceLanguage::default(),
            r#"ScriptName Example
            Int Function Inner(String value) Native
            Function Outer(Int left, Int right) Native
            Function Use()
                Outer(right = Inner("a,b")  , left = 2)
            EndFunction"#,
        ),
        (
            SourceLanguage::Reed,
            r#"script Example;
            fn Inner(value: String): Int => 0;
            fn Outer(left: Int, right: Int) {}
            fn Use() { Outer(right = Inner("a,b")  , left = 2); }"#,
        ),
    ] {
        let view = document(source, language);
        let help = |at| signature_help(&view, FileId(0), at);
        let start = source.find("Outer(right").unwrap();
        let inner = source.find("Inner(\"").unwrap();
        let after = source.find(")  ,").unwrap() + 1;
        let comma = source.find(", left").unwrap();
        assert!(help(start).is_none());
        for at in [start + "Outer(".len(), inner, after, after + 1, comma] {
            let info = help(at).unwrap();
            assert!(info.label.contains("Outer"), "{info:?}");
            assert_eq!(info.active_parameter, 1);
        }
        let current = help(source.find("b\"").unwrap()).unwrap();
        assert!(current.label.contains("Inner"));
        assert_eq!(current.active_parameter, 0);
        assert_eq!(help(comma + 1).unwrap().active_parameter, 0);
        assert!(help(source.find("2)").unwrap() + 2).is_none());
    }
}

#[test]
fn incomplete_call_uses_the_next_unused_slot_even_at_eof() {
    for (language, source) in [
        (
            SourceLanguage::default(),
            "ScriptName Example\nFunction F(Int a, Int b, Int c) Native\nFunction Use()\n F(b = 2,   ",
        ),
        (
            SourceLanguage::Reed,
            "script Example; fn F(a: Int, b: Int, c: Int) {} fn Use() { F(b = 2,   ",
        ),
    ] {
        let view = document(source, language);
        let info = signature_help(&view, FileId(0), source.len()).unwrap();
        assert_eq!(info.active_parameter, 0);
        assert_eq!(info.parameters.len(), 3);
    }
}

#[test]
fn papyrus_parameter_labels_preserve_source_spelling_and_literal_contents() {
    let source = r#"ScriptName Example
        function Work(int count=1, string tag="x, y") Native
        function Use()
            Work()
        EndFunction"#;
    let view = document(source, SourceLanguage::default());
    let info = signature_help(&view, FileId(0), source.rfind("Work(").unwrap() + 5).unwrap();
    assert_eq!(info.parameters, ["int count=1", r#"string tag="x, y""#]);
    assert!(info.parameters.iter().all(|p| info.label.contains(p)));
}

#[test]
fn reed_safe_call_excludes_fallback_and_retains_inferred_result() {
    let source = "script Example;
        fn Read(index: Int) => index;
        fn Use(x: Example?): Int => x?.Read(1) ?? 42;";
    let view = document(source, SourceLanguage::Reed);
    let info = signature_help(&view, FileId(0), source.find('1').unwrap()).unwrap();
    assert!(info.label.contains("Read(index: Int): Int"), "{info:?}");
    assert_eq!(info.parameters, ["index: Int"]);
    assert!(signature_help(&view, FileId(0), source.find("42").unwrap()).is_none());
}
