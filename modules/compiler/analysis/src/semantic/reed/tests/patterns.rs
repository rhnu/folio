use super::{FileId, Type, codes, host, valid};

#[test]
fn match_and_guards_resolve_constants_and_scope_only_their_captures() {
    let source = "script Menu;
        enum TargetAction: Int { Lethal = 1, Ignore = 2 }
        fn Decode(actions: TargetAction[]?) => match actions {
            none => -1,
            [TargetAction.Lethal] => 1,
            [first, .., last] => if first == last { 2 } else { 3 },
            [..] => actions.Length,
        };
        fn Handle(items: Int[]?): Int {
            const Code = 5;
            let [1, _, more, ..] = items else return -1;
            if let [(Code), _, _, .., value] = items { value } else { more }
        }
        fn Choices(items: Int[]?) => match items {
            [1] | [2] => 3,
            [_, .., 3] => 4,
            [_, .., 0, end] => items.Length + end,
            _ => -1,
        };
        fn EndsInThree(items: Int[]?) =>
            if let [_, .., 3] = items { true } else { false };
        fn Find(items: Menu[]?) => match items {
            [none, item] => item,
            _ => none,
        };";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    for name in ["Decode", "Choices"] {
        assert_eq!(
            view.type_at(file, source.find(name).unwrap()),
            Some(Type::Int)
        );
    }
    assert_eq!(
        view.type_at(file, source.find("Find").unwrap()),
        Some(Type::Nullable(Box::new(Type::Script("Menu".into()))))
    );
    for name in ["Lethal", "first", "last", "Code", "more", "value"] {
        let use_site = source.rfind(name).unwrap();
        assert_eq!(
            view.definition(file, use_site).unwrap().range.start,
            source.find(name).unwrap(),
            "{name}"
        );
    }
    assert!(
        view.definition(file, source.find("_, more").unwrap())
            .is_none()
    );
}

#[test]
fn array_constraints_read_only_the_required_slots_once_without_a_slice() {
    use folio_hir::{ExpressionKind, Place};
    let source = "script Reader;
        native fn Items(): Int[]?;
        fn Score() => match Items() {
            [x, _, 1, .., last, 2] => x + last,
            _ => 0,
        };";
    let view = host(&[source]).view();
    valid(&view);
    let script = view.script("Reader").unwrap();
    let mut calls = 0;
    let mut lengths = 0;
    let mut reads = Vec::new();
    for (_, expression) in script.expressions() {
        match expression.kind {
            ExpressionKind::Call { .. } => calls += 1,
            ExpressionKind::ArrayLength { .. } => lengths += 1,
            ExpressionKind::Place(Place::Element { .. }) => {
                let range = expression.span.range;
                reads.push(&source[range.start..range.end]);
            },
            ExpressionKind::NewArray { .. } => panic!("unexpected pattern allocation"),
            _ => {},
        }
    }
    assert_eq!((calls, lengths), (1, 1));
    assert_eq!(reads, ["x", "1", "last", "2"]);
}

#[test]
fn single_choice_arms_share_the_bounds_test_and_value() {
    use folio_hir::{ExpressionKind, Place};
    let source = "script Menu;
        enum TargetAction: Int { Lethal = 1, Seduce = 2 }
        native fn Read(): Int[]?;
        fn Choose() => match Read() {
            none => -1,
            [TargetAction.Lethal] => 1,
            [TargetAction.Seduce] => 2,
            _ => 0,
        };";
    let view = host(&[source]).view();
    valid(&view);
    let script = view.script("Menu").unwrap();
    let mut calls = 0;
    let mut lengths = 0;
    let mut reads = 0;
    for (_, expression) in script.expressions() {
        match expression.kind {
            ExpressionKind::Call { .. } => calls += 1,
            ExpressionKind::ArrayLength { .. } => lengths += 1,
            ExpressionKind::Place(Place::Element { .. }) => reads += 1,
            _ => {},
        }
    }
    assert_eq!((calls, lengths, reads), (1, 1, 1));
}

#[test]
fn a_rejected_guard_can_follow_an_alternative_that_skipped_the_slot_read() {
    use folio_hir::{ExpressionKind, Place};
    let source = "script S;
        fn Read(xs: Int[], ok: Bool): Int => match xs {
            [.., 2] | [1] if ok => 1,
            [2] => 2,
            _ => 0,
        };";
    let view = host(&[source]).view();
    valid(&view);
    let script = view.script("S").unwrap();
    let second = source.find("[2] =>").unwrap() + 1;
    assert!(script.expressions().any(|(_, fact)| {
        fact.span.range.start == second
            && matches!(fact.kind, ExpressionKind::Place(Place::Element { .. }))
    }));
}

#[test]
fn array_slots_compare_existing_values_and_share_captures_across_alternatives() {
    let source = "script Actor;
        fn Rank(): Int => 1;
        fn Pick(xs: Actor[]?, player: Actor): Int => match xs {
            [(player), partner] | [partner, (player)] if partner != none => partner.Rank(),
            [a, b] if a == player => 0,
            _ => -1,
        };
        fn Read(xs: Actor[]?, input: Actor?): Actor? {
            let actor = input, [(actor), other] = xs else return none;
            if let [(other), last] = xs { last } else { other }
        }
        fn Pair(xs: Int[]) => match xs {
            [1, a, b] | [b, 2, a] if a > 0 => a - b,
            _ => 0,
        };";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    let captured = source.find("partner").unwrap();
    for (offset, _) in source.match_indices("partner") {
        assert_eq!(view.definition(file, offset).unwrap().range.start, captured);
    }
    assert_eq!(
        view.type_at(file, source.find("partner.Rank").unwrap()),
        Some(Type::Script("Actor".into()))
    );
    for name in ["actor", "player", "other"] {
        let at = source.find(&format!("({name})")).unwrap() + 1;
        assert_eq!(
            view.definition(file, at).unwrap().range.start,
            source.find(name).unwrap()
        );
    }
}

#[test]
fn invalid_array_patterns_reject_ambiguous_bindings_and_unchecked_access() {
    for (body, code) in [
        (
            "match xs { [x] | [y, _] => 1, _ => 2 }",
            "reed.alternative-binding",
        ),
        (
            "match xs { none | [x] => 1, _ => 0 }",
            "reed.alternative-binding",
        ),
        (
            "match xs { [x] | [x, y] => 1, _ => 0 }",
            "reed.alternative-binding",
        ),
        (
            "match xs { [(arg)] => 1, [(arg)] => 2, _ => 0 }",
            "reed.duplicate-pattern",
        ),
        (
            "match xs { [x] if x > 0 => x, _ => x }",
            "reed.unknown-name",
        ),
        (
            "match xs { [x] if x > 0 => x, [_] if x > 1 => 1, _ => 0 }",
            "reed.unknown-name",
        ),
        (
            "match xs { [x] => x, [1] if true => 0, _ => 1 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [..] if true => 0, none => 1 }",
            "reed.non-exhaustive-match",
        ),
        (
            "{ var y: Int; if let [(y)] = xs { 1 } else { 0 } }",
            "reed.uninitialized",
        ),
        (
            "match xs { [x, .., x] => x, _ => 0 }",
            "reed.duplicate-pattern-binding",
        ),
        (
            "match xs { [x] => x, [_, z] => x, _ => 0 }",
            "reed.unknown-name",
        ),
        (
            "match xs { [x] => x, [_] => 2, _ => 0 }",
            "reed.duplicate-pattern",
        ),
        (
            "match xs { [1] | [0x1] => 1, _ => 0 }",
            "reed.duplicate-pattern",
        ),
        ("match xs { [..] => 0 }", "reed.non-exhaustive-match"),
        (
            "match xs { [..] => 0, [1] => 1, none => 2 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [x] => x, [1] => 1, _ => 0 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [_, ..] => 1, [1, 2] => 2, _ => 0 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [.., 2] => 1, [1, 2] => 2, _ => 0 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [1, ..] => 1, [1, 2, ..] => 2, _ => 0 }",
            "reed.unreachable-arm",
        ),
        (
            "match xs { [Read()] => 1, _ => 0 }",
            "reed.constant-required",
        ),
        ("match xs { [(xs)] => 1, _ => 0 }", "reed.type-mismatch"),
        ("if let [none] = xs { 1 } else { 0 }", "reed.constant-type"),
        ("match arg { [1] => 1, _ => 0 }", "reed.array-required"),
        ("match xs { [a] => { a = 2; a }, _ => 0 }", "reed.immutable"),
    ] {
        let source =
            format!("script S; fn Read() => 1; fn Score(xs: Int[]?, arg: Int): Int => {body};");
        let issues = codes(&host(&[&source]).view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{source}: {issues:?}"
        );
    }
}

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
fn conditional_chains_bind_in_order_and_share_one_failure_arm() {
    use folio_hir::ExpressionKind;
    let source = "script S;
        native fn Read(): S[]?;
        native fn Next(): S?;
        native fn Miss(): S?;
        fn Pick(input: S?): S? {
            let root = input, [slot, ..] = root.Read(), item: S = slot
            else return Miss();
            if let child = item.Next(), found = child.Next() { found } else { item }
        }";
    let view = host(&[source]).view();
    valid(&view);
    let file = FileId(0);
    for name in ["root", "slot", "item", "child", "found"] {
        let at = source.rfind(name).unwrap();
        assert_eq!(
            view.definition(file, at).unwrap().range.start,
            source.find(name).unwrap()
        );
        if name != "slot" {
            assert_eq!(view.type_at(file, at), Some(Type::Script("S".into())));
        }
    }
    let script = view.script("S").unwrap();
    let calls = script
        .expressions()
        .filter(|(_, expr)| matches!(expr.kind, ExpressionKind::Call { .. }))
        .count();
    assert_eq!(calls, 4);
}

#[test]
fn an_exiting_initializer_runs_only_after_previous_bindings_succeed() {
    valid(
        &host(&["script S;
        fn Pick(arg: S?): Int {
            let first = arg, other = { return 1; } else return 0;
        }
        fn Choose(arg: S?): Int =>
            if let first = arg, other = { return 1; } {} else { 0 };"])
        .view(),
    );
}

#[test]
fn successful_chain_keeps_its_flow_while_failure_sees_outer_names() {
    let source = "script S;
        fn Use();
        fn Pick(input: S?): S? {
            var assigned: Int;
            let input = input, [slot] = { assigned = 1; [input] }, choice = slot
            else { return input; };
            assigned + 1;
            choice
        }
        fn Run(items: S[]?) {
            while true {
                defer { Use(); }
                let [first, ..] = items, value = first else continue;
                let a = items, b = a[0] else break;
                defer { b.Use(); }
                value.Use();
            }
        }";
    let view = host(&[source]).view();
    valid(&view);
    let at = source.find("return input").unwrap() + "return ".len();
    assert_eq!(
        view.definition(FileId(0), at).unwrap().range.start,
        source.find("input:").unwrap()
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
        (
            "let a = maybe, b = maybe else { a; return; };",
            "reed.unknown-name",
        ),
        (
            "if let x = maybe, y = maybe {} else { x; }",
            "reed.unknown-name",
        ),
        ("if let x = maybe, y = maybe {} y;", "reed.unknown-name"),
        ("let x = y, y = maybe else return;", "reed.unknown-name"),
        (
            "let x = maybe, x = maybe else return;",
            "reed.duplicate-pattern-binding",
        ),
        (
            "if let a = maybe, [a] = xs {}",
            "reed.duplicate-pattern-binding",
        ),
        (
            "let a = maybe, b = a else return;",
            "reed.expected-nullable",
        ),
        ("let a = maybe, b = maybe else {};", "reed.let-else-exit"),
        (
            "var n: Int; let a = maybe, b = { n = 1; maybe } else { n; return; };",
            "reed.uninitialized",
        ),
        (
            "var n: Int; if let a = maybe, b = { n = 1; maybe } {} else { n; }",
            "reed.uninitialized",
        ),
        (
            "var x = maybe; if x != none { if let a = maybe, b = { x = none; maybe } {} else { x.Use(); } }",
            "reed.nullable-receiver",
        ),
        ("if let [x] = [self] { x.Use(); }", "reed.nullable-receiver"),
        (
            "var y: Int; if let [x] = xs { y = x; } y;",
            "reed.uninitialized",
        ),
    ] {
        let text = format!("script S; fn Use(); fn Run(xs: Int[]?, maybe: S?) {{ {body} }}");
        let issues = codes(&host(&[&text]).view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{text}: {issues:?}"
        );
    }
}
