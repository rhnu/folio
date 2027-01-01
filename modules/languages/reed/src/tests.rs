mod declarations;

use crate::{
    Body, ExprKind, MemberKind, Parse, StmtKind, SyntaxErrorKind, SyntaxKind, is_identifier, lex,
    parse,
};

fn checked(text: &str) -> Parse {
    let result = parse(text);
    assert_eq!(result.syntax().text().to_string(), text);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    result
}

#[test]
fn tokens_keep_utf8_comments_escapes_and_operator_boundaries() {
    let text = r#"var title = "名称 \" //"; /* 层 /* 内 */ */ x?.a ?? 0xFf + 0.25"#;
    let tokens = lex(text);
    assert_eq!(
        tokens.iter().map(|t| t.text(text)).collect::<String>(),
        text
    );
    let operators = tokens
        .iter()
        .filter(|t| matches!(t.kind, SyntaxKind::SafeDot | SyntaxKind::Coalesce))
        .map(|t| t.text(text))
        .collect::<Vec<_>>();
    assert_eq!(operators, ["?.", "??"]);
    assert_eq!(
        tokens
            .iter()
            .filter(|t| t.kind == SyntaxKind::Comment)
            .count(),
        1
    );
    assert!(is_identifier("Script"));
    assert!(!is_identifier("script"));
}

#[test]
fn shorthand_arguments_accept_only_a_name_in_a_call() {
    let parsed = checked("script S; fn F() => Send(1, .count, extra = 5);");
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Expr(expr) = &function.body else {
        panic!()
    };
    let ExprKind::Call { arguments, .. } = &expr.kind else {
        panic!()
    };
    let ExprKind::Name(value) = &arguments[1].value.kind else {
        panic!()
    };
    assert_eq!(value.text, "count");
    assert_eq!(arguments[1].label.as_ref(), Some(value));
    for expr in [
        "Send(.)",
        "Send(.count.x)",
        "Send(.count + 1)",
        "Send(.return)",
        ".count",
    ] {
        assert!(
            !parse(&format!("script S; fn F() => {expr};"))
                .errors
                .is_empty(),
            "{expr}"
        );
    }
}

#[test]
fn direct_guard_exits_share_the_declaration_terminator() {
    let parsed = checked(
        r#"script S; fn Read() {
        let [.., a, b] = X() else return "";
        let x = next else return;
        let y = other else continue;
        let z = last else break;
    }"#,
    );
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let exits: Vec<_> = block
        .statements
        .iter()
        .map(|s| {
            let StmtKind::LetElse { otherwise, .. } = &s.kind else {
                panic!()
            };
            &otherwise.statements[0].kind
        })
        .collect();
    assert!(matches!(
        exits.as_slice(),
        [
            StmtKind::Return(Some(_)),
            StmtKind::Return(None),
            StmtKind::Continue,
            StmtKind::Break
        ]
    ));
}

#[test]
fn membership_binds_after_flag_union_and_before_boolean_conjunction() {
    let parsed = checked(
        "script S; fn Has() {
        mask |= A;
        mask &= B;
        A | B in mask && none in actors
    }",
    );
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    for (stmt, operator) in block.statements.iter().zip(["|=", "&="]) {
        assert!(matches!(&stmt.kind, StmtKind::Assign { op, .. } if op == operator));
    }
    let ExprKind::Binary {
        op, left, right, ..
    } = &block.tail.as_ref().unwrap().kind
    else {
        panic!()
    };
    assert_eq!(op, "&&");
    assert!(matches!(&right.kind, ExprKind::Binary { op, .. } if op == "in"));
    let ExprKind::Binary { op, left, .. } = &left.kind else {
        panic!()
    };
    assert_eq!(op, "in");
    assert!(matches!(&left.kind, ExprKind::Binary { op, .. } if op == "|"));
}

#[test]
fn negated_membership_takes_a_range_without_splitting_identifiers() {
    let source = "script S; fn Check() => !input && i !in -1..=count - 1;";
    let parsed = checked(source);
    let MemberKind::Function(f) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Expr(expr) = &f.body else { panic!() };
    let ExprKind::Binary {
        op, left, right, ..
    } = &expr.kind
    else {
        panic!()
    };
    assert_eq!(op, "&&");
    assert!(
        matches!(&left.kind, ExprKind::Unary { operand, .. } if matches!(&operand.kind, ExprKind::Name(n) if n.text == "input"))
    );
    let ExprKind::Binary {
        op,
        op_range,
        right,
        ..
    } = &right.kind
    else {
        panic!()
    };
    assert_eq!(op, "!in");
    assert_eq!(&source[op_range.start..op_range.end], "!in");
    let ExprKind::Range {
        start,
        end,
        inclusive: true,
    } = &right.kind
    else {
        panic!()
    };
    assert!(matches!(&start.kind, ExprKind::Unary { op, .. } if op == "-"));
    assert!(matches!(&end.kind, ExprKind::Binary { op, .. } if op == "-"));
}

#[test]
fn statements_keep_early_exit_and_tail_values_distinct() {
    let source = r"script Costs;
        fn Cost(actor: Actor?): Int {
            let target = actor else { return 0; };
            let x = if target.IsInCombat() { 2 } else { 1 };
            target.GetLevel()
                 * x
        }
        fn Update() { Cost(none); }
    ";
    let parsed = checked(source);
    let members = &parsed.fragments[0].members;
    let MemberKind::Function(cost) = &members[0].kind else {
        panic!()
    };
    assert!(cost.parameters[0].ty.as_ref().unwrap().nullable);
    let Body::Block(block) = &cost.body else {
        panic!()
    };
    let StmtKind::LetElse {
        otherwise: failure, ..
    } = &block.statements[0].kind
    else {
        panic!()
    };
    assert!(matches!(
        failure.statements[0].kind,
        StmtKind::Return(Some(_))
    ));
    let StmtKind::Local { binding, .. } = &block.statements[1].kind else {
        panic!()
    };
    assert!(matches!(
        binding.initializer.as_ref().unwrap().kind,
        ExprKind::If { .. }
    ));
    assert!(matches!(&block.tail.as_ref().unwrap().kind, ExprKind::Binary { op, .. } if op == "*"));
    let MemberKind::Function(update) = &members[1].kind else {
        panic!()
    };
    let Body::Block(block) = &update.body else {
        panic!()
    };
    assert!(block.tail.is_none());
    assert_eq!(block.statements.len(), 1);
}

#[test]
fn preserve_labels_safe_receivers_and_expression_precedence() {
    let parsed = checked(
        r"module Helpers;
        fn Probe() => (Find(id = 2) as Actor?)?.Query() ?? 2 + 3 * 4 ?? 5;
    ",
    );
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Expr(expr) = &function.body else {
        panic!()
    };
    let ExprKind::Binary {
        left, right, op, ..
    } = &expr.kind
    else {
        panic!()
    };
    assert_eq!(op, "??");
    let ExprKind::Call { callee, .. } = &left.kind else {
        panic!()
    };
    let ExprKind::Member {
        receiver,
        safe: true,
        ..
    } = &callee.kind
    else {
        panic!()
    };
    let ExprKind::Cast { value, ty } = &receiver.kind else {
        panic!()
    };
    assert!(ty.nullable);
    let ExprKind::Call { arguments, .. } = &value.kind else {
        panic!()
    };
    assert_eq!(arguments[0].label.as_ref().unwrap().text, "id");
    let ExprKind::Binary { left, op, .. } = &right.kind else {
        panic!()
    };
    assert_eq!(op, "??");
    let ExprKind::Binary { right, op, .. } = &left.kind else {
        panic!()
    };
    assert_eq!(op, "+");
    assert!(matches!(&right.kind, ExprKind::Binary { op, .. } if op == "*"));
}

#[test]
fn for_bindings_ranges_and_transfers_preserve_source_order() {
    let parsed = checked(
        "script X; fn Run() {
            for let (i, item) in [self, none,].Reversed() { continue; }
            for n in -1..size + 2 { break; }
            for j in (0..size).Reversed() {}
        }",
    );
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::For {
        binding:
            crate::ForBinding {
                index: Some(index),
                item,
                skip_none: true,
            },
        iterable,
        body,
    } = &block.statements[0].kind
    else {
        panic!()
    };
    assert_eq!((&*index.text, &*item.text), ("i", "item"));
    assert!(matches!(body.statements[0].kind, StmtKind::Continue));
    let ExprKind::Call { callee, .. } = &iterable.kind else {
        panic!()
    };
    let ExprKind::Member { receiver, name, .. } = &callee.kind else {
        panic!()
    };
    assert_eq!(name.text, "Reversed");
    assert!(matches!(&receiver.kind, ExprKind::Array(items) if items.len() == 2));
    let StmtKind::For {
        binding:
            crate::ForBinding {
                index: None,
                skip_none: false,
                ..
            },
        iterable,
        body,
        ..
    } = &block.statements[1].kind
    else {
        panic!()
    };
    let ExprKind::Range {
        start,
        end,
        inclusive: false,
    } = &iterable.kind
    else {
        panic!()
    };
    assert!(matches!(start.kind, ExprKind::Unary { .. }));
    assert!(matches!(end.kind, ExprKind::Binary { .. }));
    assert!(matches!(body.statements[0].kind, StmtKind::Break));
}

#[test]
fn interpolations_recover_quoted_chunks_and_locate_nested_expressions() {
    let source = r#"script X; fn F() => $"雪 {{\"{xs[0]}\"}} {if ok { $"{n}" } else { "}" }}";"#;
    let parsed = checked(source);
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Expr(expr) = &function.body else {
        panic!()
    };
    let ExprKind::Interpolated(parts) = &expr.kind else {
        panic!()
    };
    let [head, value, middle, branch] = parts.as_slice() else {
        panic!()
    };
    assert!(matches!(&head.kind, ExprKind::Literal(raw) if raw == r#""雪 {\"""#));
    assert_eq!(&source[value.range.start..value.range.end], "xs[0]");
    assert!(matches!(&middle.kind, ExprKind::Literal(raw) if raw == r#""\"} ""#));
    let ExprKind::If { then_branch, .. } = &branch.kind else {
        panic!()
    };
    assert!(matches!(
        then_branch.tail.as_ref().unwrap().kind,
        ExprKind::Interpolated(_)
    ));
    checked(r#"script X; fn F() => $""; fn G() => $"{a /* } */}{b}";"#);
}

#[test]
fn pattern_bindings_keep_rest_position_and_source_ranges() {
    let text = "script X; fn Run() {
        let [first, /* keep */ .., last,] = items, next: X = Read(first, last) else { return; };
        if let value = first, [key, ..] = value.Keys() {} else if let [.., recent] = more {}
    }";
    let parsed = checked(text);
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::LetElse { bindings, .. } = &block.statements[0].kind else {
        panic!()
    };
    assert_eq!(bindings.len(), 2);
    assert!(
        matches!(&bindings[1].pattern, Some(crate::Pattern::Name {name, ty: Some(ty)}) if name.text == "next" && ty.name.text == "X")
    );
    let Some(crate::Pattern::Array(pattern)) = &bindings[0].pattern else {
        panic!()
    };
    assert_eq!(pattern.rest, Some(1));
    let crate::ArraySlot::Binding(last) = &pattern.slots[1] else {
        panic!()
    };
    let last = last.range;
    assert_eq!(&text[last.start..last.end], "last");
    let ExprKind::If {
        condition,
        else_branch: Some(other),
        ..
    } = &block.tail.as_ref().unwrap().kind
    else {
        panic!()
    };
    assert_eq!(condition.len(), 2);
    assert!(
        matches!(&condition[0].pattern, Some(crate::Pattern::Name { name, .. }) if name.text == "value")
    );
    assert!(matches!(&condition[1].pattern, Some(crate::Pattern::Array(p)) if p.rest == Some(1)));
    let ExprKind::If { condition, .. } = &other.kind else {
        panic!()
    };
    assert!(matches!(&condition[0].pattern, Some(crate::Pattern::Array(p)) if p.rest == Some(0)));
}

#[test]
fn guards_keep_each_binding_distinct_from_boolean_clauses() {
    let text = "script S; fn Read() {
        guard Ready() else return;
        guard enabled, let [slot, ..] = ReadPair(1, 2), let item: S = slot,
              item.Valid() else { Warn(); return; }
        guard let child = item.Next() else return;
    }";
    let parsed = checked(text);
    assert!(!is_identifier("guard"));
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::Guard { clauses, otherwise } = &block.statements[1].kind else {
        panic!()
    };
    assert_eq!(clauses.len(), 4);
    assert!(clauses[0].pattern.is_none() && clauses[3].pattern.is_none());
    assert!(
        matches!(&clauses[1].pattern, Some(crate::Pattern::Array(pattern)) if pattern.rest == Some(1))
    );
    assert!(
        matches!(&clauses[2].pattern, Some(crate::Pattern::Name { name, ty: Some(_) }) if name.text == "item")
    );
    assert!(matches!(
        &otherwise.statements[1].kind,
        StmtKind::Return(None)
    ));
    assert_eq!(block.statements.len(), 3);
}

#[test]
fn conditional_lists_require_an_initializer_per_entry_and_a_shared_exit() {
    for statement in [
        "let a = arg, b = arg;",
        "let a = arg, b else return;",
        "if let a = arg, b {}",
        "var a = arg, b = arg else return;",
        "guard else return;",
        "guard true;",
        "guard true else return",
        "guard let a = arg, b = arg else return;",
        "guard true, else return;",
    ] {
        let text = format!("script S; fn F(arg: S?) {{ {statement} }} fn Next();");
        let parsed = parse(&text);
        assert!(!parsed.errors.is_empty(), "{statement}");
        assert_eq!(parsed.syntax().text().to_string(), text);
        assert_eq!(
            parsed.fragments[0].members.last().unwrap().name.text,
            "Next",
            "{statement}: {:?}",
            parsed.errors
        );
    }
}

#[test]
fn match_keeps_alternatives_distinct_from_combined_masks_and_preserves_exits() {
    let source = r"script Menu;
        fn Select() {
            match Read() {
                a | b if ready && cost > 0 => total += 1,
                c => { Reset(); }
                d => break,
                e => continue,
                _ => return,
            }
            match flags { (Bits.A | Bits.B) => 3, _ => { 0 } }
        }";
    let parsed = checked(source);
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::Expr(statement) = &block.statements[0].kind else {
        panic!()
    };
    let ExprKind::Match { subject, arms } = &statement.kind else {
        panic!()
    };
    assert!(matches!(subject.kind, ExprKind::Call { .. }));
    assert_eq!(arms[0].patterns.len(), 2);
    let guard = arms[0].guard.as_ref().unwrap();
    assert_eq!(
        &source[guard.range.start..guard.range.end],
        "ready && cost > 0"
    );
    assert!(arms[1].guard.is_none());
    assert!(matches!(&arms[0].body.statements[0].kind, StmtKind::Assign { op, .. } if op == "+="));
    assert!(matches!(
        &arms[1].body.statements[0].kind,
        StmtKind::Expr(_)
    ));
    assert!(matches!(&arms[2].body.statements[0].kind, StmtKind::Break));
    assert!(matches!(
        &arms[3].body.statements[0].kind,
        StmtKind::Continue
    ));
    assert_eq!(arms[4].patterns, []);
    assert!(matches!(
        &arms[4].body.statements[0].kind,
        StmtKind::Return(None)
    ));
    let ExprKind::Match { arms, .. } = &block.tail.as_ref().unwrap().kind else {
        panic!()
    };
    assert_eq!(arms[0].patterns.len(), 1);
    let crate::MatchPattern::Value(value) = &arms[0].patterns[0] else {
        panic!()
    };
    assert!(matches!(&value.kind, ExprKind::Binary { op, .. } if op == "|"));
    for arm in arms {
        assert!(matches!(
            &arm.body.tail.as_ref().unwrap().kind,
            ExprKind::Literal(_)
        ));
    }
}

#[test]
fn malformed_input_retains_later_members_and_fragments() {
    let text = "script A { fn F() { let i = ; } fn G(); }\nscript B { } /*";
    let parsed = parse(text);
    assert_eq!(parsed.syntax().text().to_string(), text);
    assert!(
        parsed
            .errors
            .iter()
            .any(|e| e.kind == SyntaxErrorKind::Missing)
    );
    assert!(
        parsed
            .errors
            .iter()
            .any(|e| e.kind == SyntaxErrorKind::UnclosedComment)
    );
    assert_eq!(parsed.fragments[0].members[1].name.text, "G");
    assert_eq!(parsed.fragments[1].name.text, "B");
    assert!(
        parsed
            .syntax()
            .descendants()
            .any(|n| n.kind() == SyntaxKind::Error)
    );
    for invalid in [
        "script X; import Owner.{};",
        "script X; import Owner.{A,, B};",
        "script X; import Owner.{A as };",
        "script X; import Owner.{A, B} as Both;",
        "script X; fn F(value);",
        "module X; pub event Added() = Name;",
        "script X; fn F() { let a = x else DoSomething(); }",
        "script X; fn F() { let [a] = x else break }",
        "script X { fn F(){ x()\ny(); } }",
        "impl X; fn F() => \"unterminated\n;",
        "script X { fn F() { return 0 } }",
        "script X; @ fn F() { , @ }",
        "impl X { property P: Int { set(next { value = next; }",
        "script X; fn F() { for (item) in items {} }",
        "script X; fn F() { for item items {} }",
        "script X; fn F() { while true { continue } }",
        "script X; fn F() => [1,,2];",
        "script X; fn F() => 1..;",
        "script X; fn F() { let [x] = items; }",
        "script X; fn F() { if let [.., ..] = items {} }",
        "script X; fn F() { if let [a,, b] = items {} }",
        "script X; fn F() { if let x items {} }",
        "script X; fn F() { var [x] = items else { return; }; }",
        "script X; enum X: Int { A, B = 1 }",
        "script X; flags Bits { A = 1 }",
        r#"script X; form X: Spell = "File.esp" 0x800;"#,
        "script X; fn F() => match x { a | _ => 1 };",
        "script X; fn F() => match x { _ | a => 1 };",
        "script X; fn F() => match x { a | => 1, };",
        "script X; fn F() => match x { a => 1 b => 2 };",
        "script X; fn F() => match x { a => , };",
        "script X; fn F() => match x { a, b => 1 };",
        r#"script X; fn F() => $"{}";"#,
        r#"script X; fn F() => $"oops }";"#,
        r#"script X; fn F() => $"{x";"#,
        r#"script X; fn F() => $"oops"#,
    ] {
        let result = parse(invalid);
        assert_eq!(result.syntax().text().to_string(), invalid);
        assert!(!result.errors.is_empty(), "{invalid}");
    }
}

#[test]
fn nesting_recovery_is_local_to_the_offending_expression() {
    let levels = 250;
    for deep in [
        format!("{}1", "-".repeat(levels)),
        format!("{}1{}", "F(".repeat(levels), ")".repeat(levels)),
        format!("1{}", "+1".repeat(levels)),
        format!("x{}", ".y".repeat(levels)),
        format!("{}1{}", "{".repeat(levels), "}".repeat(levels)),
        format!("{}1{}", "if x {".repeat(levels), "}".repeat(levels)),
        format!(
            "{}1{}",
            "match x { _ => ".repeat(levels),
            "}".repeat(levels)
        ),
        format!("{}1{}", "[".repeat(levels), "]".repeat(levels)),
        format!("{}1{}", "$\"{".repeat(levels), "}\"".repeat(levels)),
    ] {
        let text = format!("script A; fn Test() => {deep}; fn After();");
        let result = parse(&text);
        assert_eq!(result.syntax().text().to_string(), text);
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.kind == SyntaxErrorKind::NestingLimit)
        );
        assert_eq!(result.fragments[0].members[1].name.text, "After");
    }
    checked(&format!("script A; fn F() {{ {} }}", "x();".repeat(levels)));
}
