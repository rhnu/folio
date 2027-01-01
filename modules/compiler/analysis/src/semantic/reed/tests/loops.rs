use super::{FileId, Type, codes, host, valid};

#[test]
fn iteration_preserves_nullable_slots_and_scopes_bindings_to_the_body() {
    let source = "script Actor;
        fn Seen(index: Int, found: Actor);
        fn Scan(input: Actor[]?) {
            let actors = input else { return; };
            for (i, slot) in actors.Reversed() {
                let found = slot else { continue; };
                Seen(i, found);
            }
            for slot in actors {
                if slot == none { break; }
                Seen(0, slot);
            }
            for offset in (1..actors.Length).Reversed() {
                for i in 0..offset {
                    if i == 2 { break; }
                }
                continue;
            }
        }";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    assert_eq!(
        view.type_at(file, source.find("i, slot").unwrap()),
        Some(Type::Int)
    );
    assert_eq!(
        view.type_at(file, source.find("slot)").unwrap()),
        Some(Type::Nullable(Box::new(Type::Script("Actor".into()))))
    );
    assert_eq!(
        view.definition(file, source.rfind("slot").unwrap())
            .unwrap()
            .range
            .start,
        source.find("slot in actors").unwrap()
    );
}

#[test]
fn conditional_iteration_binds_present_objects_and_the_original_index() {
    let source = "script Actor;
        fn Inspect(index: Int, object: Actor);
        fn Scan(items: Actor[]) {
            for let (i, actor) in items.Reversed() {
                defer { Inspect(i, actor); }
                if i == 0 { continue; }
                items[i] = none;
                Inspect(i, actor);
            }
            for let actor in items { Inspect(0, actor); }
        }";
    let view = host(&[source]).view();
    valid(&view);
    assert_eq!(
        view.type_at(FileId(0), source.find("actor)").unwrap()),
        Some(Type::Script("Actor".into()))
    );
    assert_eq!(
        view.type_at(FileId(0), source.find("i, actor").unwrap()),
        Some(Type::Int)
    );
}

#[test]
fn inclusive_loops_accept_both_signed_endpoints_and_reverse_iteration() {
    let source = "script Counter;
        fn Visit(i: Int);
        fn Run(items: Int[]?) {
            for i in 0..items?.Length ?? 0 { Visit(i); }
            for i in 2147483646..=2147483647 { Visit(i); continue; }
            for i in (-2147483648..=-2147483647).Reversed() { Visit(i); }
        }";
    valid(&host(&[source]).view());
}

#[test]
fn invalid_loop_sources_and_transfers_are_rejected() {
    for (body, diagnostic) in [
        ("break;", "reed.loop-required"),
        ("continue;", "reed.loop-required"),
        ("for i in 1..3 {} break;", "reed.loop-required"),
        ("for i in 1 {}", "reed.not-iterable"),
        ("for i in maybe {}", "reed.nullable-receiver"),
        ("for let i in 0..=2 {}", "reed.for-let-source"),
        ("for let i in [1] {}", "reed.for-let-source"),
        ("for let a in [self] { a = self; }", "reed.immutable"),
        ("for let a in [self] {} a.Use();", "reed.unknown-name"),
        ("for i in 0..1.5 {}", "reed.type-mismatch"),
        ("let r = 0..3;", "reed.range-context"),
        ("for (k, i) in 1..2 {}", "reed.range-index"),
        ("for (i, i) in [1] {}", "reed.duplicate-loop-binding"),
        ("for i in [1] { i = 2; }", "reed.immutable"),
        ("for i in 1..2 {} let y = i;", "reed.unknown-name"),
        (
            "var y: Int; for i in 0..n { y = i; } let z = y;",
            "reed.uninitialized",
        ),
        ("for a in [self] { a.Use(); }", "reed.nullable-receiver"),
    ] {
        let text = format!("script S; fn Use(); fn F(n: Int, maybe: Int[]?) {{ {body} }}");
        let issues = codes(&host(&[&text]).view(), 0);
        assert!(
            issues.iter().any(|code| code == diagnostic),
            "{text}: {issues:?}"
        );
    }
}

#[test]
fn breaks_join_the_condition_exit_and_inner_transfers_stay_local() {
    let source = "script S; fn Use();
        fn Run(item: S?) {
            while item == none {
                for i in 0..5 { break; }
                continue;
            }
            item.Use();
        }";
    valid(&host(&[source]).view());
    let interrupted = source.replace("continue;", "break;");
    assert!(
        codes(&host(&[&interrupted]).view(), 0)
            .iter()
            .any(|code| code == "reed.nullable-receiver")
    );
}

#[test]
fn a_script_method_named_reversed_is_an_ordinary_array_producer() {
    let source = "script Source;
        fn Reversed(): Int[] => [1, 2];
        fn Run() { for item in self.Reversed() {} }";
    let view = host(&[source]).view();
    valid(&view);
    assert_eq!(
        view.definition(FileId(0), source.rfind("Reversed").unwrap())
            .unwrap()
            .range
            .start,
        source.find("Reversed").unwrap()
    );
}
