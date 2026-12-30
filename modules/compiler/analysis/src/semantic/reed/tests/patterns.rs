use super::{FileId, Type, codes, host, valid};

#[test]
fn patterns_introduce_only_proven_values_and_preserve_nullable_slots() {
    let source = "script Actor;
        fn Value(): Int => 1;
        fn Pick(items: Actor[]?, fallback: Actor?): Int {
            let [first, .., last] = items else { return 0; };
            if let actor = first { actor.Value() }
            else if let actor = last { actor.Value() }
            else if let actor = fallback { actor.Value() }
            else { -1 }
        }
        fn Sum(numbers: Int[]?) =>
            if let [a, b] = numbers { a + b } else { 0 };";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    let actor = Type::Script("Actor".into());
    assert_eq!(
        view.type_at(file, source.find("first").unwrap()),
        Some(Type::Nullable(Box::new(actor.clone())))
    );
    assert_eq!(
        view.type_at(file, source.find("actor.Value").unwrap()),
        Some(actor)
    );
    assert_eq!(
        view.type_at(file, source.find("Sum").unwrap()),
        Some(Type::Int)
    );
    assert_eq!(
        view.definition(file, source.rfind("actor.Value").unwrap())
            .unwrap()
            .range
            .start,
        source.find("actor = fallback").unwrap()
    );
}

#[test]
fn pattern_guards_observe_shadowing_initialization_and_loop_exits() {
    valid(
        &host(&["script S;
        fn Run(items: Int[]?, ok: Bool) {
            var x: Int;
            if let [single] = items { x = single; } else { return; }
            let [x, ..] = [x] else { return; };
            while ok {
                let [.., last] = items else { continue; };
                let [a, b] = items else { break; };
                x + last + a + b;
            }
        }
        fn Shadow(x: S?): S? => if let x = x { x } else { x };
        fn NonEmpty(xs: Int[]?): Bool =>
            if let [] = xs { false } else if let [..] = xs { true } else { false };
    "])
        .view(),
    );
}

#[test]
fn invalid_pattern_guards_do_not_leak_bindings_or_flow_facts() {
    for (body, code) in [
        ("if let x = 3 {}", "reed.expected-nullable"),
        ("if let [x] = 3 {}", "reed.array-required"),
        ("let [x] = xs else {};", "reed.let-else-exit"),
        (
            "let [x, .., x] = xs else { return; };",
            "reed.duplicate-pattern-binding",
        ),
        ("if let [x] = xs { x = 2; }", "reed.immutable"),
        ("let [x] = xs else { x; return; };", "reed.unknown-name"),
        ("if let x = maybe {} else { x; }", "reed.unknown-name"),
        ("if let [x] = xs {} x;", "reed.unknown-name"),
        ("if let [x] = [self] { x.Use(); }", "reed.nullable-receiver"),
        (
            "var y: Int; if let [x] = xs { y = x; } y;",
            "reed.uninitialized",
        ),
    ] {
        let text = format!("script S; fn Use() {{}} fn Run(xs: Int[]?, maybe: S?) {{ {body} }}");
        let issues = codes(&host(&[&text]).view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{text}: {issues:?}"
        );
    }
}
