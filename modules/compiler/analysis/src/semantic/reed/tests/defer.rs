use super::{codes, host, valid};

#[test]
fn deferred_assignments_affect_only_exits_from_their_scope() {
    let source = "script S;
        fn Use() {}
        fn Run(item: S?) {
            var count: Int;
            { defer { count = 1; } }
            let copy = count;
            var current = item;
            if current != none {
                defer { current = none; }
                current.Use();
            }
            if item != none {
                defer { item.Use(); }
                defer { while true { break; } }
            }
        }";
    valid(&host(&[source]).view());
}

#[test]
fn cleanup_cannot_escape_or_rely_on_stale_flow_facts() {
    for (body, code) in [
        ("defer { if true { return; } }", "reed.defer-return"),
        ("while true { defer { break; } }", "reed.loop-required"),
        ("while true { defer { continue; } }", "reed.loop-required"),
        ("defer { 1 }", "reed.defer-value"),
        (
            "defer { later.Use(); } let later = self;",
            "reed.unknown-name",
        ),
        (
            "var n: Int; defer { n = 1; } let copy = n;",
            "reed.uninitialized",
        ),
        (
            "if x != none { defer { x.Use(); } x = none; }",
            "reed.nullable-receiver",
        ),
        (
            "if x != none { { defer { x = none; } } x.Use(); }",
            "reed.nullable-receiver",
        ),
        (
            "while x == none { x = self; if x != none { defer { x = none; } break; } } x.Use();",
            "reed.nullable-receiver",
        ),
    ] {
        let text = format!("script S; fn Use() {{}} fn F(item: S?) {{ var x = item; {body} }}");
        let issues = codes(&host(&[&text]).view(), 0);
        assert!(issues.iter().any(|c| c == code), "{text}: {issues:?}");
    }
}
