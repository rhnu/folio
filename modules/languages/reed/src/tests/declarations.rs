use super::checked;
use crate::{Body, ExprKind, FragmentKind, MemberKind, SyntaxErrorKind, parse};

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
fn semicolons_distinguish_empty_implementations_from_native_declarations() {
    let text =
        "script Demo; fn Clear(); native fn Read(): Int; event OnInit(); fn Note() { /* keep */ }";
    let parsed = checked(text);
    let members = &parsed.fragments[0].members;
    let MemberKind::Function(clear) = &members[0].kind else {
        panic!()
    };
    let Body::Block(block) = &clear.body else {
        panic!()
    };
    assert_eq!(&text[block.range.start..block.range.end], ";");
    assert!(block.statements.is_empty() && block.tail.is_none());
    let MemberKind::Function(read) = &members[1].kind else {
        panic!()
    };
    assert_eq!(read.body, Body::Declaration);
    let MemberKind::Event(init) = &members[2].kind else {
        panic!()
    };
    assert!(matches!(&init.body, Body::Block(block) if block.statements.is_empty()));
}

#[test]
fn grouped_imports_keep_owner_member_and_alias_positions() {
    let text = "script Shop; import Tools.{Init, /* slot */ Fill as Load,}; import Game.GetPlayer;";
    let parsed = checked(text);
    let [init, fill, player] = parsed.fragments[0].imports.as_slice() else {
        panic!()
    };
    assert_eq!(init.path[0], fill.path[0]);
    assert_eq!(init.path[0].text, "Tools");
    assert_eq!(init.path[1].text, "Init");
    assert_eq!(fill.path[1].text, "Fill");
    assert_eq!(fill.alias.as_ref().unwrap().text, "Load");
    assert_eq!(&text[fill.range.start..fill.range.end], "Fill as Load");
    for import in [init, fill, player] {
        let owner = parsed.import_owner(import.path[1].range.start).unwrap();
        assert_eq!(owner.text(), import.path[0].text);
    }
    assert!(parsed.import_owner(text.find("Load").unwrap()).is_none());
    let empty = "script S; import Game.{ ";
    assert_eq!(
        parse(empty).import_owner(empty.len()).unwrap().text(),
        "Game"
    );
}

#[test]
fn event_declarations_and_inherited_parameters_keep_distinct_syntax() {
    let text = r#"module Events {
        pub event Added(actor: Form?, threadId: Int) = "PlayerTrack_Added";
    }
    script Effect {
        event OnEffectStart(_, caster);
        event OnOther(_: Int, _: Form?);
    }"#;
    let parsed = checked(text);
    let MemberKind::Event(declaration) = &parsed.fragments[0].members[0].kind else {
        panic!()
    };
    let Body::EventName(key) = &declaration.body else {
        panic!()
    };
    assert_eq!(
        &text[key.range.start..key.range.end],
        r#""PlayerTrack_Added""#
    );
    assert!(declaration.parameters[0].ty.as_ref().unwrap().nullable);
    let MemberKind::Event(handler) = &parsed.fragments[1].members[0].kind else {
        panic!()
    };
    assert_eq!(handler.parameters[0].name.text, "_");
    assert_eq!(handler.parameters[1].name.text, "caster");
    assert!(handler.parameters.iter().all(|p| p.ty.is_none()));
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
