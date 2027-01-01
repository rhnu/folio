use folio_hir::{ConstantValue, ExpressionKind, Symbol};

use super::{FileId, Type, codes, edit, host, valid};

const FORM: &str = "ScriptName Form\n";
const SPELL: &str = "ScriptName Spell extends Form\n";
const LIST: &str = "ScriptName FormList extends Form\nBool Function HasForm(Form item) Native\n";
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
        ("enum E: Int { A = 0 } export fn F(x: E);", "reed.enum-abi"),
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
            "reed.skse-disabled",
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
    assert!(
        codes(&analysis.view(), 0)
            .iter()
            .any(|c| c == "reed.skse-disabled")
    );
    analysis.set_reed_skse(true);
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
fn membership_checks_the_container_and_the_selected_form_list_declaration() {
    let source = "script Search;
        fn Match(items: Form[], forms: FormList, spell: Spell?): Bool =>
            (none in items) || (spell in forms) || (spell in items);
        fn Count(values: Int[]): Bool => 1 in values;";
    let mut analysis = host(&[source, FORM, SPELL, LIST]);
    valid(&analysis.view());
    for (revision, invalid) in [
        LIST.replace("Bool Function", "Int Function"),
        LIST.replace("Native", "Global Native"),
        LIST.replace("Form item", "Spell item"),
    ]
    .into_iter()
    .enumerate()
    {
        analysis
            .apply_batch([edit(3, u64::try_from(revision).unwrap() + 2, &invalid)])
            .unwrap();
        assert_eq!(codes(&analysis.view(), 0), ["reed.form-list-api"]);
    }
    for (expression, code) in [
        ("1 in items", "reed.type-mismatch"),
        ("none in ints", "reed.type-mismatch"),
        ("none in maybe", "reed.nullable-receiver"),
        ("none in list", "reed.nullable-receiver"),
        ("1 in 2", "reed.membership-type"),
        ("none in other", "reed.membership-type"),
    ] {
        let source = format!("script Search;
            fn Check(items: Form[], ints: Int[], maybe: Form[]?, list: FormList?, other: Spell): Bool => {expression};");
        assert_eq!(
            codes(&host(&[&source, FORM, SPELL, LIST]).view(), 0),
            [code],
            "{expression}"
        );
    }
}

#[test]
fn ranges_and_negated_masks_fold_at_their_boundaries() {
    for (expression, expected) in [
        ("-1 in -1..0", true),
        ("4 in 0..Limit", false),
        ("4 !in 0..Limit", true),
        ("4 !in 0..=Limit", false),
        ("4 in Limit..=Limit", true),
        ("4 in Limit..=0", false),
        ("2147483647 in -2147483648..=2147483647", true),
        ("Tag.Empty !in Tag.Hand", false),
        ("Tag.Hand | Tag.Foot !in Tag.Hand", true),
    ] {
        let source = format!(
            "script S;
            flags Tag: Int {{ Empty = 0, Hand = 1, Foot = 2 }}
            const Found = {expression};
            const Limit = 4;
            fn Read(): Bool => Found;"
        );
        let view = host(&[&source]).view();
        valid(&view);
        let script = view.script("S").unwrap();
        let (_, result) = script
            .expression_at(FileId(0), source.rfind("Found").unwrap())
            .unwrap();
        assert!(
            matches!(&result.kind, ExpressionKind::Literal(c) if c.value() == Some(&ConstantValue::Bool(expected))),
            "{expression}"
        );
    }
}

#[test]
fn negated_membership_uses_the_same_collection_contracts() {
    let source = "script Search;
        flags Tag: Int { Hand = 1 }
        fn Check(items: Form[], forms: FormList, spell: Spell?, active: Tag): Bool =>
            none !in items && spell !in forms && Tag.Hand !in active;";
    let mut analysis = host(&[source, FORM, SPELL, LIST, MATH]);
    assert_eq!(codes(&analysis.view(), 0), ["reed.skse-disabled"]);
    analysis.set_reed_skse(true);
    valid(&analysis.view());
}

#[test]
fn range_membership_guarantees_upper_bound_writes_only_on_a_hit() {
    let source = "script Ranges;
        fn Check(i: Int): Int {
            var low: Int;
            var high: Int;
            if i !in { low = 0; low }..={ high = 5; high } { return low; }
            high
        }
        fn Early(i: Int): Bool => i in 0..{ return false; };";
    valid(&host(&[source]).view());
    let invalid = source.replace("i !in", "i in");
    assert_eq!(codes(&host(&[&invalid]).view(), 0), ["reed.uninitialized"]);
    for condition in ["1.0 in 0..3", "0 !in false..=1", "0 in 0..2.5"] {
        let source = format!("script S; fn Check(): Bool => {condition};");
        assert_eq!(codes(&host(&[&source]).view(), 0), ["reed.type-mismatch"]);
    }
}

#[test]
fn masks_test_all_requested_bits_and_only_runtime_operations_require_skse() {
    let source = "script Bits;
        flags Tag: Int { Empty = 0, Hand = 1, Foot = 2 }
        const Both = Tag.Hand | Tag.Foot;
        const Missing: Bool = Both in Tag.Hand;
        fn Partial(): Bool => Missing;
        fn Empty(): Bool => Tag.Empty in Tag.Hand;
        fn Complete(): Bool => Tag.Hand in Both;";
    let view = host(&[source]).view();
    valid(&view);
    let script = view.script("Bits").unwrap();
    for (needle, expected) in [
        ("Missing;", false),
        ("Tag.Empty in", true),
        ("Tag.Hand in", true),
    ] {
        let (_, expr) = script
            .expression_at(
                FileId(0),
                source.find(needle).unwrap() + if needle == "Missing;" { 0 } else { 10 },
            )
            .unwrap();
        assert!(
            matches!(&expr.kind, ExpressionKind::Literal(c) if c.value() == Some(&ConstantValue::Bool(expected))),
            "{needle}: {expr:?}"
        );
    }
    let dynamic = format!(
        "{source} fn Check(value: Tag): Bool {{
        var active = value;
        active |= Tag.Hand;
        active &= Both;
        Both in active
    }}"
    );
    let mut analysis = host(&[&dynamic, MATH]);
    assert_eq!(codes(&analysis.view(), 0), ["reed.skse-disabled"; 3]);
    analysis.set_reed_skse(true);
    valid(&analysis.view());
    analysis.set_reed_skse(false);
    assert_eq!(codes(&analysis.view(), 0), ["reed.skse-disabled"; 3]);
}

#[test]
fn compound_masks_require_initialized_mutable_storage_and_matching_types() {
    for (body, expected) in [
        ("var bits: Tag; bits |= Tag.Hand;", "reed.uninitialized"),
        ("let bits = Tag.Hand; bits &= Tag.Hand;", "reed.immutable"),
        ("var bits = Tag.Hand; bits |= 1;", "reed.flag-type"),
        ("var bits = Tag.Hand; bits &= Due.Hand;", "reed.flag-type"),
        ("let found = Due.Hand in Tag.Hand;", "reed.flag-type"),
        ("let found = 1 in Tag.Hand;", "reed.flag-type"),
    ] {
        let source = format!(
            "script Bits; flags Tag: Int {{ Hand = 1 }} flags Due: Int {{ Hand = 1 }} fn Check() {{ {body} }}"
        );
        let mut analysis = host(&[&source, MATH]);
        analysis.set_reed_skse(true);
        let issues = codes(&analysis.view(), 0);
        assert!(issues.iter().any(|c| c == expected), "{body}: {issues:?}");
    }
}

#[test]
fn conditional_marks_storage_independently_of_editor_visibility_and_spelling() {
    valid(
        &host(&["@conditional script QuestData;
        @conditional @unmangled var progress: Int;
        @conditional property Mark: Bool;
        @editor @conditional export property Stage: Int;"])
        .view(),
    );
    for (source, code) in [
        (
            "script S; @conditional var seen: Bool;",
            "reed.conditional-owner",
        ),
        (
            "script S; @conditional property Seen: Bool;",
            "reed.conditional-owner",
        ),
        (
            "@conditional script S; @conditional property Seen: Bool => true;",
            "reed.conditional-storage",
        ),
    ] {
        assert_eq!(codes(&host(&[source]).view(), 0), [code]);
    }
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
