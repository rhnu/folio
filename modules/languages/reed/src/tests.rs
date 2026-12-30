use crate::{
    Body, ExprKind, FragmentKind, MemberKind, Parse, StmtKind, SyntaxErrorKind, SyntaxKind,
    is_identifier, lex, parse,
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
fn fragments_are_located_and_own_their_imports_and_members() {
    let source = r"// 不生成脚本
        module Tools { pub inline fn Add(x: Int): Int => x + 1; }
        @hidden script Charges : Quest {
            @editor export property Remaining: Int = 3 { private set; }
        }
        impl Charges {
            import Tools.Add as Next;
            pub property IsEmpty: Bool => Remaining == 0;
        }
        impl Charges { import Debug.Trace as Log; }
        script Other {}
    ";
    let parsed = checked(source);
    let [tools, charges, first, second, other] = parsed.fragments.as_slice() else {
        panic!()
    };
    assert_eq!(tools.kind, FragmentKind::Module);
    assert!(tools.members[0].modifiers.has("inline"));
    assert_eq!(charges.parent.as_ref().unwrap().text, "Quest");
    assert!(charges.modifiers.annotated("hidden"));
    assert_eq!(
        &source[charges.name.range.start..charges.name.range.end],
        "Charges"
    );
    assert_eq!(charges.imports.len(), 0);
    assert!(charges.members[0].modifiers.annotated("editor"));
    let MemberKind::Property(stored) = &charges.members[0].kind else {
        panic!()
    };
    assert!(stored.initializer.is_some());
    assert!(stored.accessors[0].modifiers.has("private"));
    assert_eq!(first.kind, FragmentKind::Impl);
    assert_eq!(first.imports[0].alias.as_ref().unwrap().text, "Next");
    assert_eq!(second.imports[0].alias.as_ref().unwrap().text, "Log");
    let MemberKind::Property(calculated) = &first.members[0].kind else {
        panic!()
    };
    assert!(calculated.computed.is_some());
    assert_eq!(other.name.text, "Other");
}

#[test]
fn file_scoped_fragments_extend_to_eof_and_cannot_mix() {
    for keyword in ["script", "impl", "module"] {
        let source = format!("{keyword} Example; import Tools;\n// trailing\n");
        let parsed = checked(&source);
        assert!(parsed.fragments[0].file_scoped);
        assert_eq!(parsed.fragments[0].range.end, source.len());
    }
    for source in [
        "script A; impl A {}",
        "module X {} script A;",
        "impl A; impl A;",
    ] {
        let parsed = parse(source);
        assert!(
            parsed
                .errors
                .iter()
                .any(|e| e.kind == SyntaxErrorKind::MixedScopes)
        );
        assert_eq!(parsed.fragments.len(), 2);
    }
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
    assert!(cost.parameters[0].ty.nullable);
    let Body::Block(block) = &cost.body else {
        panic!()
    };
    let StmtKind::Local {
        otherwise: Some(failure),
        ..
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
fn parse_accessors_states_and_papyrus_operations() {
    let parsed = checked(
        r#"script Child : Base {
        global native fn Resolve(id: Int = -1): Actor?;
        var data: Int[];
        property First: Int {
            get => data[0];
            set(next) { data[0] = next; }
        }
        override fn Start() {
            self.data = new Int[5];
            while data[0] < 5 { data[0] += 1; }
            parent.Start();
        }
        auto state Active {
            override event OnInit() { Debug.Trace("ready"); }
        }
    }"#,
    );
    let items = &parsed.fragments[0].members;
    let MemberKind::Function(function) = &items[0].kind else {
        panic!()
    };
    assert!(items[0].modifiers.has("native"));
    assert!(function.parameters[0].default.is_some());
    let MemberKind::Binding(binding) = &items[1].kind else {
        panic!()
    };
    assert!(binding.ty.as_ref().unwrap().array);
    let MemberKind::Property(property) = &items[2].kind else {
        panic!()
    };
    assert_eq!(
        property.accessors[1].parameter.as_ref().unwrap().text,
        "next"
    );
    let MemberKind::State(state) = &items[4].kind else {
        panic!()
    };
    assert!(matches!(&state[0].kind, MemberKind::Event(_)));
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
            for (i, item) in [1, 2, 3,].rev() { continue; }
            for n in -1..size + 2 { break; }
            for j in (0..size).rev() {}
        }",
    );
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::For {
        index: Some(index),
        item,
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
    assert_eq!(name.text, "rev");
    assert!(matches!(&receiver.kind, ExprKind::Array(items) if items.len() == 3));
    let StmtKind::For {
        index: None,
        iterable,
        body,
        ..
    } = &block.statements[1].kind
    else {
        panic!()
    };
    let ExprKind::Range { start, end } = &iterable.kind else {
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
        let [first, /* keep */ .., last,] = items else { return; };
        if let value = first {} else if let [.., recent] = more {}
    }";
    let parsed = checked(text);
    let MemberKind::Function(function) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &function.body else {
        panic!()
    };
    let StmtKind::Destructure { pattern, .. } = &block.statements[0].kind else {
        panic!()
    };
    assert_eq!(pattern.rest, Some(1));
    let last = pattern.names[1].range;
    assert_eq!(&text[last.start..last.end], "last");
    let ExprKind::If {
        condition,
        else_branch: Some(other),
        ..
    } = &block.tail.as_ref().unwrap().kind
    else {
        panic!()
    };
    assert!(matches!(&condition.pattern, Some(crate::Pattern::Name(name)) if name.text == "value"));
    let ExprKind::If { condition, .. } = &other.kind else {
        panic!()
    };
    assert!(matches!(&condition.pattern, Some(crate::Pattern::Array(p)) if p.rest == Some(0)));
}

#[test]
fn typed_declarations_keep_variant_values_and_form_operands_located() {
    let text = r#"module Shared;
        pub enum Channel: Int { All = -1, First = 0, }
        flags Mode: Int { Read = 1, Write = 2 }
        form Reward: Spell = "奖品.esp" /* local */ @ 0x951;
        fn Has(flags: Mode, form: Form?) => flags & Mode.Read | Mode.Write == flags;
    "#;
    let parsed = checked(text);
    let members = &parsed.fragments[0].members;
    let MemberKind::Enum {
        flags: false,
        base,
        variants,
    } = &members[0].kind
    else {
        panic!()
    };
    assert_eq!(base.name.text, "Int");
    assert_eq!(variants[0].name.text, "All");
    let range = variants[0].value.range;
    assert_eq!(&text[range.start..range.end], "-1");
    assert!(matches!(
        &members[1].kind,
        MemberKind::Enum { flags: true, .. }
    ));
    let MemberKind::Form { ty, plugin, id } = &members[2].kind else {
        panic!()
    };
    assert_eq!(ty.name.text, "Spell");
    assert_eq!(&text[plugin.range.start..plugin.range.end], r#""奖品.esp""#);
    assert_eq!(&text[id.range.start..id.range.end], "0x951");
    let MemberKind::Function(function) = &members[3].kind else {
        panic!()
    };
    let Body::Expr(expr) = &function.body else {
        panic!()
    };
    let ExprKind::Binary { op, left, .. } = &expr.kind else {
        panic!()
    };
    assert_eq!(op, "==");
    let ExprKind::Binary { op, left, .. } = &left.kind else {
        panic!()
    };
    assert_eq!(op, "|");
    assert!(matches!(&left.kind, ExprKind::Binary { op, .. } if op == "&"));
}

#[test]
fn match_keeps_alternatives_distinct_from_combined_masks_and_preserves_exits() {
    let source = r"script Menu;
        fn Select() {
            match Read() {
                a | b => total += 1,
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
    assert!(matches!(&arms[0].patterns[0].kind, ExprKind::Binary { op, .. } if op == "|"));
    for arm in arms {
        assert!(matches!(
            &arm.body.tail.as_ref().unwrap().kind,
            ExprKind::Literal(_)
        ));
    }
}

#[test]
fn malformed_input_retains_later_members_and_fragments() {
    let text = "script A { fn F() { let i = ; } fn G() {} }\nscript B { } /*";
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
        let text = format!("script A; fn Test() => {deep}; fn After() {{}}");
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
