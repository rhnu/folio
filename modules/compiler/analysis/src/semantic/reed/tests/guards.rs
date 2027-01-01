use folio_hir::ExpressionKind;

use super::{FileId, Type, codes, host, valid};

#[test]
fn guarded_bindings_and_boolean_facts_flow_only_to_following_clauses_and_success() {
    let source = "script S;
        native fn Read(): S[]?;
        native fn Valid(): Bool;
        native fn Miss(): S?;
        fn Pick(input: S?, ready: Bool): S? {
            guard ready, input != none, let [first, ..] = input.Read(),
                  let item: S = first, item.Valid() else return Miss();
            guard input.Valid() else { return none; }
            item
        }";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    for name in ["input.Read", "input.Valid", "item.Valid"] {
        assert_eq!(
            view.type_at(file, source.find(name).unwrap()),
            Some(Type::Script("S".into()))
        );
    }
    for name in ["first", "item"] {
        assert_eq!(
            view.definition(file, source.rfind(name).unwrap())
                .unwrap()
                .range
                .start,
            source.find(name).unwrap()
        );
    }
    let script = view.script("S").unwrap();
    let calls = script
        .expressions()
        .filter(|(_, expr)| matches!(expr.kind, ExpressionKind::Call { .. }))
        .count();
    assert_eq!(calls, 4);
}

#[test]
fn guard_exits_preserve_shadowing_loop_transfers_and_cleanup() {
    let source = "script S;
        fn Use();
        fn Pick(item: S?, ready: Bool): S? {
            guard let item = item, ready else { return item; }
            defer { item.Use(); }
            item
        }
        fn Loop(values: S[]?) {
            guard let slots = values else return;
            for slot in slots {
                defer { Use(); }
                guard let value = slot else continue;
                guard value != self else break;
                value.Use();
            }
        }
        fn Assigned(input: S?): Int {
            var n: Int;
            guard input != none, { n = 2; true } else return 0;
            n
        }";
    let view = host(&[source]).view();
    valid(&view);
    let location = source.find("return item").unwrap() + "return ".len();
    assert_eq!(
        view.definition(FileId(0), location).unwrap().range.start,
        source.find("item:").unwrap()
    );
}

#[test]
fn guards_reject_incomplete_exits_and_facts_not_shared_by_all_paths() {
    for (body, code) in [
        ("guard 1 else return;", "reed.type-mismatch"),
        (
            "guard ready else { if ready { return; } }",
            "reed.guard-exit",
        ),
        (
            "guard let a = input, ready else { a.Use(); return; }",
            "reed.unknown-name",
        ),
        (
            "guard let a = input, ready, let a = input else return;",
            "reed.duplicate-pattern-binding",
        ),
        (
            "guard ready, let a = self else return;",
            "reed.expected-nullable",
        ),
        ("guard ready else continue;", "reed.loop-required"),
        ("defer { guard ready else return; }", "reed.defer-return"),
        (
            "guard ready, input == none else { input.Use(); return; }",
            "reed.nullable-receiver",
        ),
        (
            "var n: Int; guard ready, { n = 2; ready } else { n; return; }",
            "reed.uninitialized",
        ),
        (
            "var x = input; guard x != none, { x = none; ready } else return; x.Use();",
            "reed.nullable-receiver",
        ),
    ] {
        let source = format!("script S; fn Use(); fn Run(input: S?, ready: Bool) {{ {body} }}");
        let issues = codes(&host(&[&source]).view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{body}: {issues:?}"
        );
    }
}
