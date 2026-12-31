use folio_hir::{ConstantValue, ExpressionKind, Symbol};

use super::{FileId, Type, codes, edit, host, valid};

const FORM: &str = "ScriptName Form\n";
const SPELL: &str = "ScriptName Spell extends Form\n";
const GAME: &str =
    "ScriptName Game\nForm Function GetFormFromFile(Int id, String file) Global Native\n";
const MATH: &str = "ScriptName Math\nInt Function LogicalOr(Int a, Int b) Global Native\nInt Function LogicalAnd(Int a, Int b) Global Native\n";

#[test]
fn imported_enum_members_keep_their_identity_until_conversion_to_int() {
    let defs = "module Api; pub enum Channel: Int { Any = -1, Local = 0, Global = 7 }";
    let code = "script Panel; import Api.Channel as Choice;
        const First: Choice = Api.Channel.Local;
        var current: Choice = First;
        fn Read(value: Choice = Choice.Any): Int => value;
        fn Use(): Int {
            let values = [Choice.Any, Api.Channel.Global];
            current = values[0];
            Read(current)
        }";
    let view = host(&[defs, code]).view();
    valid(&view);
    let at = code.rfind("Global").unwrap();
    let definition = view.definition(FileId(1), at).unwrap();
    assert_eq!(definition.file, FileId(0));
    assert_eq!(definition.range.start, defs.find("Global").unwrap());
    assert!(
        matches!(view.type_at(FileId(1), at), Some(Type::Enum { name, flags: false, .. }) if name == "Channel")
    );
}

#[test]
fn invalid_enums_and_unchecked_integer_inputs_cannot_create_closed_values() {
    for (declaration, code) in [
        ("enum E: Float { A = 0 }", "reed.enum-base"),
        ("enum E: Int { A = 0, A = 1 }", "reed.duplicate-variant"),
        (
            "enum E: Int { A = 1, B = 0x1 }",
            "reed.duplicate-enum-value",
        ),
        ("enum E: Int { A = true }", "reed.enum-value"),
        ("flags E: Int { A = 3 }", "reed.flag-bit"),
        ("enum E: Int { A = 1 } var x: E;", "reed.enum-initializer"),
        (
            "enum E: Int { A = 1 } fn F() => new E[2];",
            "reed.enum-initializer",
        ),
        (
            "enum E: Int { A = 0 } export fn F(x: E) {}",
            "reed.enum-abi",
        ),
        (
            "enum E: Int { A = 0 } @editor property P: E;",
            "reed.enum-abi",
        ),
        (
            "enum E: Int { A = 0 } fn F(x: Int) => x as E;",
            "reed.invalid-cast",
        ),
        (
            "enum E: Int { A = 0 } fn F() => E.B;",
            "reed.unknown-variant",
        ),
        (
            "enum E: Int { A = 0 } fn F() => E;",
            "reed.variant-required",
        ),
        (
            "enum E: Int { A = 0 } fn F(): E => 0;",
            "reed.type-mismatch",
        ),
        (
            "flags E: Int { A = 1 } fn F() => E.A & 1;",
            "reed.flag-type",
        ),
        (
            "flags E: Int { A = 1 } flags B: Int { X = 1 } fn F() => E.A | B.X;",
            "reed.flag-type",
        ),
        (
            "flags E: Int { A = 1 } fn F(mask: E) => E.A | mask;",
            "reed.flag-api",
        ),
    ] {
        let issues = codes(&host(&[&format!("script S; {declaration}")]).view(), 0);
        assert!(
            issues.iter().any(|c| c == code),
            "{declaration}: {issues:?}"
        );
    }
}

#[test]
fn constant_masks_fold_without_an_sdk_and_dynamic_masks_track_the_selected_api() {
    let source = "script Overlay;
        flags Bits: Int { Empty = 0, First = 1, Last = 0x80000000 }
        const Both: Bits = Bits.Last | Bits.First;
        fn Result() => Both & Bits.Last;";
    let view = host(&[source]).view();
    valid(&view);
    let script = view.script("Overlay").unwrap();
    let (_, expr) = script
        .expression_at(FileId(0), source.find('&').unwrap())
        .unwrap();
    assert!(
        matches!(&expr.kind, ExpressionKind::Literal(c) if c.value() == Some(&ConstantValue::Int(i32::MIN)))
    );
    let dynamic = format!("{source} fn Apply(n: Int): Int => ((n as Bits) | Bits.First) & Both;");
    let mut analysis = host(&[&dynamic, MATH]);
    valid(&analysis.view());
    analysis
        .apply_batch([edit(1, 2, &MATH.replace("LogicalOr", "Other"))])
        .unwrap();
    assert!(
        codes(&analysis.view(), 0)
            .iter()
            .any(|c| c == "reed.flag-api")
    );
}

#[test]
fn forms_resolve_at_each_read_and_follow_changes_to_the_declared_id() {
    let defs = r#"module Catalog; pub form Ward: Spell = "Pack.esp" @ 0x951;"#;
    let code = "script User; import Catalog.Ward as Protection;
        fn First() => Protection;
        fn Second(): Spell? => Catalog.Ward;";
    let mut analysis = host(&[code, defs, FORM, SPELL, GAME]);
    for (revision, id) in [(1, 0x951), (2, 0x952)] {
        if revision == 2 {
            analysis
                .apply_batch([edit(1, revision, &defs.replace("951", "952"))])
                .unwrap();
        }
        let view = analysis.view();
        valid(&view);
        let file = FileId(0);
        assert_eq!(
            view.definition(file, code.rfind("Protection").unwrap())
                .unwrap()
                .file,
            FileId(1)
        );
        assert_eq!(
            view.type_at(file, code.find("First").unwrap()),
            Some(Type::Nullable(Box::new(Type::Script("Spell".into()))))
        );
        let script = view.script("User").unwrap();
        assert_eq!(script.bodies.len(), 2);
        for body in &script.bodies {
            let mut calls = body
                .nodes
                .expressions()
                .filter_map(|expr| match &expr.kind {
                    ExpressionKind::Call {
                        target: Some(target),
                        arguments,
                        ..
                    } if target.name == "GetFormFromFile" => Some(arguments),
                    _ => None,
                });
            let args = calls.next().unwrap();
            assert!(calls.next().is_none());
            assert!(
                matches!(&body.nodes[args[0].value].kind, ExpressionKind::Literal(c) if c.value() == Some(&ConstantValue::Int(id)))
            );
            assert!(
                matches!(&body.nodes[args[1].value].kind, ExpressionKind::Literal(c) if matches!(c.value(), Some(ConstantValue::String(s)) if s.as_ref() == "Pack.esp"))
            );
        }
        assert!(
            view.reed_occurrences(file)
                .iter()
                .any(|o| matches!(o.symbol, Symbol::Form { .. }))
        );
    }
}

#[test]
fn repairing_the_form_api_rebinds_reads_with_an_explicit_result_type() {
    let source = r#"script User; form Ward: Spell = "Pack.esp" @ 1; fn Use(): Spell? => Ward;"#;
    let invalid = GAME.replace("String file", "Int file");
    let mut analysis = host(&[source, FORM, SPELL, &invalid]);
    assert_eq!(codes(&analysis.view(), 0), ["reed.form-api"]);

    analysis.apply_batch([edit(3, 2, GAME)]).unwrap();
    let repaired = analysis.view();
    valid(&repaired);
    assert!(
        repaired
            .script("User")
            .unwrap()
            .expressions()
            .any(|(_, expr)| {
                matches!(&expr.kind, ExpressionKind::Call { target: Some(target), .. }
            if target.name == "GetFormFromFile")
            })
    );
}

#[test]
fn forms_require_a_compatible_api_and_preserve_nullability() {
    let source = r#"script User; form Ward: Spell = "Pack.esp" @ 1;"#;
    for (text, code) in [
        (source.replace("Spell", "Int"), "reed.form-type"),
        (source.replace("Spell", "User"), "reed.form-type"),
        (source.replace("Spell", "Spell?"), "reed.form-type"),
        (
            source.replace("Pack.esp", "../Pack.esp"),
            "reed.form-plugin",
        ),
        (source.replace("1;", "0;"), "reed.form-id"),
        (source.replace("1;", "0x1000000;"), "reed.form-id"),
        (
            format!("{source} fn Use(): Spell => Ward;"),
            "reed.type-mismatch",
        ),
        (
            format!("{source} fn Use() {{ Ward = none; }}"),
            "reed.inaccessible-member",
        ),
    ] {
        let issues = codes(&host(&[&text, FORM, SPELL, GAME]).view(), 0);
        assert!(issues.iter().any(|c| c == code), "{text}: {issues:?}");
    }
    let invalid_api = GAME.replace("String file", "Int file");
    assert!(
        codes(&host(&[source, FORM, SPELL, &invalid_api]).view(), 0)
            .iter()
            .any(|c| c == "reed.form-api")
    );
}
