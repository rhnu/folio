use super::{FileId, Type, codes, edit, host, valid};

#[test]
fn match_subjects_and_patterns_keep_their_types_and_declarations() {
    let source = "script Menu;
        enum Channel: Int { Start = -1, Hands = 1, Feet = 2 }
        const Default = 0;
        fn Label(kind: Channel) => match kind {
            Channel.Start => 1,
            Channel.Hands | Channel.Feet => 0.5,
        };
        fn Decode(kind: Int): Int => match kind {
            Channel.Start => 1,
            Default => 2,
            _ => 3,
        };
        fn Select(choice: Int, start: Int, stop: Int) {
            var count = 0;
            let add = start + 1;
            while count < 10 {
                match choice {
                    add => count += 1,
                    start => break,
                    stop => continue,
                    _ => return,
                }
            }
        }";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    assert_eq!(
        view.type_at(file, source.find("Label").unwrap()),
        Some(Type::Float)
    );
    for name in ["add", "stop", "Start", "Feet", "Default"] {
        let use_site = source.rfind(name).unwrap();
        assert_eq!(
            view.definition(file, use_site).unwrap().range.start,
            source.find(name).unwrap()
        );
    }
}

#[test]
fn only_continuing_arms_contribute_flow_facts() {
    let source = "script S;
        fn Tick() {}
        fn Run(ok: Bool, maybe: S?) {
            var n: Int;
            match ok { true => n = 1, false => return }
            n + 1;
            match maybe { none => return, _ => maybe.Tick() }
            maybe.Tick();
        }
        fn RunAgain(x: S?, y: S) {
            match x { y => x.Tick(), _ => return }
        }
        fn Value(ok: Bool): Int {
            match ok { true => return 1, false => return 2 }
        }";
    valid(&host(&[source]).view());
    let partial = source.replace("false => return }", "false => {} }");
    assert!(
        codes(&host(&[&partial]).view(), 0)
            .iter()
            .any(|c| c == "reed.uninitialized")
    );
    let reset = source.replace("none => return", "none => {}");
    assert!(
        codes(&host(&[&reset]).view(), 0)
            .iter()
            .any(|c| c == "reed.nullable-receiver")
    );
}

#[test]
fn invalid_cases_are_diagnosed_even_with_a_valid_fallback() {
    for (expression, code) in [
        ("match n { 1 => 1 }", "reed.non-exhaustive-match"),
        ("match ok { true => 1 }", "reed.non-exhaustive-match"),
        ("match n { _ => 1, 0 => 2 }", "reed.unreachable-arm"),
        (
            "match ok { true | false => 1, _ => 2 }",
            "reed.unreachable-arm",
        ),
        ("match n { n | n => 1, _ => 2 }", "reed.duplicate-pattern"),
        (
            "match n { 1 => 1, 0x1 => 2, _ => 3 }",
            "reed.duplicate-pattern",
        ),
        (
            "match 1.0 { -0.0 | 0 => 1, _ => 3 }",
            "reed.duplicate-pattern",
        ),
        (
            r#"match "ok" { "OK" => 1, "ok" => 2, _ => 3 }"#,
            "reed.duplicate-pattern",
        ),
        ("match n { ok => 1, _ => 2 }", "reed.type-mismatch"),
        ("match n { 0 => false, _ => 2 }", "reed.branch-type"),
        ("match n { Next() => 1, _ => 2 }", "reed.match-pattern"),
        ("match n { field => 1, _ => 2 }", "reed.match-pattern"),
        ("match Tick() { _ => 1 }", "reed.match-subject"),
    ] {
        let source = format!(
            "script S; var field: Int; fn Tick() {{}} fn Next(): Int => 1;
            fn Run(n: Int, ok: Bool): Int => {expression};"
        );
        let issues = codes(&host(&[&source]).view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{expression}: {issues:?}"
        );
    }
}

#[test]
fn closed_enum_coverage_tracks_new_variants_in_another_fragment() {
    let primary = "script S; enum Choice: Int { Cancel = -1, Next = 1 }";
    let implementation = "impl S; fn Read(value: Choice): Bool => match value {
        Choice.Cancel => false,
        Choice.Next => true,
    };";
    let mut host = host(&[primary, implementation]);
    valid(&host.view());
    let expanded = primary.replace("Next = 1", "Next = 1, Back = 2");
    host.apply_batch([edit(0, 2, &expanded)]).unwrap();
    assert!(
        codes(&host.view(), 1)
            .iter()
            .any(|issue| issue == "reed.non-exhaustive-match")
    );
}

#[test]
fn open_masks_and_integers_require_a_wildcard_and_nominal_values_cannot_mix() {
    for (subject, patterns, code) in [
        ("bits", "Bits.A | Bits.B => 0", "reed.non-exhaustive-match"),
        ("bits", "(Bits.A | Bits.B) => 0, _ => 1", ""),
        (
            "number",
            "Kind.A | Kind.B => 0",
            "reed.non-exhaustive-match",
        ),
        (
            "number",
            "Kind.A | 1 => 0, _ => 1",
            "reed.duplicate-pattern",
        ),
        ("kind", "Bits.A => 0, _ => 1", "reed.type-mismatch"),
        ("kind", "1 => 0, _ => 1", "reed.type-mismatch"),
    ] {
        let source = format!(
            "script S;
            flags Bits: Int {{ A = 1, B = 2 }}
            enum Kind: Int {{ A = 1, B = 2 }}
            fn Read(kind: Kind, bits: Bits, number: Int): Int => match {subject} {{ {patterns} }};"
        );
        let view = host(&[&source]).view();
        if code.is_empty() {
            valid(&view);
        } else {
            let issues = codes(&view, 0);
            assert!(
                issues.iter().any(|issue| issue == code),
                "{source}: {issues:?}"
            );
        }
    }
}
