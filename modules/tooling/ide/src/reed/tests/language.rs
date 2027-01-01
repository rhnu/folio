use super::{FileId, SourceLanguage, completion, hover, semantic_tokens, sources};
use crate::SemanticTokenKind;

#[test]
fn import_group_completion_and_rename_follow_each_member_independently() {
    let api = "module Tools; pub fn Read(): Int => 1; pub fn Save(); fn Secret();";
    let source = "script Counter; import Tools.{Read, /* alias */ Save as Write,}; fn Run() { Write(); Read(); }";
    let view = sources(&[api, source]);
    let file = FileId(1);
    for needle in ["Read,", "Save as", "};"] {
        let at = source.find(needle).unwrap();
        let options = completion(view.analysis(), file, at, &|| false).unwrap();
        let names: Vec<_> = options.iter().map(|option| option.label.as_str()).collect();
        assert_eq!(names, ["Read", "Save"]);
    }
    let alias = source.rfind("Write").unwrap();
    let def = super::definition(&view, file, alias).unwrap();
    assert_eq!(def.range.start, api.find("Save").unwrap());
    let edits = super::rename(&view, file, source.find("Save").unwrap(), "Store").unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].span, def);
    assert_eq!(edits[1].span.range.start, source.find("Save").unwrap());
    let edits = super::rename(&view, file, source.find("Read").unwrap(), "Fetch").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2].span.range.start, source.rfind("Read").unwrap());
}

#[test]
fn extension_uses_keep_aliases_and_map_arguments_after_the_receiver() {
    let api =
        "module Tools; pub fn Read(who: Client, key: Int): Int => key; pub fn Zero(): Int => 0;";
    let source = "script Client; import extension Tools.{Read as Read};
        fn Get(c: Client): Int => c.Read(1) + Tools.Read(c, 2);";
    let file = FileId(1);
    let view = sources(&[api, source]);
    let at = source.find("Read(1)").unwrap();
    let options = completion(
        view.analysis(),
        file,
        source.find("Read as").unwrap(),
        &|| false,
    )
    .unwrap();
    assert_eq!(
        options.iter().map(|o| &o.label).collect::<Vec<_>>(),
        ["Read"]
    );
    let options = completion(view.analysis(), file, at + 2, &|| false).unwrap();
    let read = options.iter().find(|item| item.label == "Read").unwrap();
    assert!(read.detail.contains("Tools.Read"));
    let item = hover(&view, file, at).unwrap();
    assert_eq!(item.owner_script.as_deref(), Some("Tools"));
    assert!(item.details.iter().any(|line| line.contains("Tools")));
    let help = super::signature_help(&view, file, source.find('1').unwrap()).unwrap();
    assert_eq!(help.parameters[help.active_parameter], "key: Int");
    let hints = crate::parameter_hints(
        view.analysis(),
        file,
        folio_source::TextRange {
            start: 0,
            end: source.len(),
        },
    );
    assert!(
        !hints
            .iter()
            .any(|h| h.byte == source.find("c.Read").unwrap())
    );
    assert!(hints.iter().any(|h| h.byte == source.find('1').unwrap()));
    let edits = super::rename(&view, file, source.find("Read as").unwrap(), "Lookup").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2].span.range.start, source.rfind("Read").unwrap());
}

#[test]
fn hover_explains_extension_imports_and_nullable_updates() {
    let source = "script S; import extension M.F; var item: S?;
       fn Use(n: Int) { item ??= self; if n !in 0..=3 { self.F(); } }";
    let view = sources(&[source, "module M; pub fn F(x: S);"]);
    for word in ["extension", "??=", "!in", "..="] {
        let help = hover(&view, FileId(0), source.find(word).unwrap()).unwrap();
        assert!(help.declaration.contains(word), "{word}");
        assert!(help.language.unwrap().example.is_some());
    }
}

#[test]
fn array_match_slots_navigate_as_constants_discards_and_arm_local_bindings() {
    let source = "script S;
        enum Action: Int { NoneSet = 0, Lethal = 1 }
        fn Clear();
        fn Read(xs: Int[]?, arg: Int): Int {
            const Code = 2;
            match xs {
                [Action.Lethal] => 1,
                [(Code)] => 2,
                [_, first, .., last] => first + last,
                _ => arg,
            }
        }";
    let file = FileId(0);
    let view = sources(&[source]);
    assert!(!view.analysis().has_errors());
    let options = |needle: &str| {
        completion(view.analysis(), file, source.find(needle).unwrap(), &|| {
            false
        })
        .unwrap()
    };
    let has = |needle: &str, name: &str| options(needle).iter().any(|item| item.label == name);
    assert!(has("Lethal]", "NoneSet"));
    assert!(has("_, first", "_") && !has("_, first", ".."));
    assert!(has("Action.Lethal", ".."));
    assert!(!has("_, first", "arg") && !has("_, first", "Clear"));
    assert!(has("first +", "last") && !has("arg,", "last"));
    for (needle, insertion) in [("_, first", "(Code)"), ("Code)]", "Code")] {
        let items = options(needle);
        let constant = items.iter().find(|item| item.label == "Code").unwrap();
        assert_eq!(constant.insert_text, insertion);
    }
    let read = source.find("first +").unwrap();
    let info = hover(&view, file, read).unwrap();
    assert_eq!(info.declaration, "[_, first, .., last]");
    assert_eq!(info.type_info.unwrap().value(), "Int");
    for name in ["Lethal", "Code", "first"] {
        let at = source.rfind(name).unwrap();
        assert_eq!(
            super::definition(&view, file, at).unwrap().range.start,
            source.find(name).unwrap()
        );
        assert_eq!(super::rename(&view, file, at, "Changed").unwrap().len(), 2);
    }
    let ignored = source.find("_, first").unwrap();
    assert!(
        semantic_tokens(&view, file).iter().any(|token| {
            token.range.start == ignored && token.kind == SemanticTokenKind::Keyword
        })
    );
    assert_ne!(
        hover(&view, file, ignored).unwrap().documentation,
        hover(&view, file, source.rfind('_').unwrap())
            .unwrap()
            .documentation
    );
    let empty = source.find("();").unwrap() + 2;
    assert!(
        hover(&view, file, empty)
            .unwrap()
            .documentation
            .unwrap()
            .contains("no result")
    );
}

#[test]
fn guards_masks_and_condition_storage_have_contextual_help() {
    let source = "@conditional script Tracker;
        @conditional @unmangled var ready: Bool;
        flags Bits: Int { A = 1, B = 2 }
        fn Run(items: Tracker[]?) {
            let actors = items else return;
            var mask = Bits.A;
            mask |= Bits.B;
            mask &= Bits.A;
            for actor in actors { if none in actors { break; } }
        }";
    let view = sources(&[source]);
    let file = FileId(0);
    let inspect = |s: &str| hover(&view, file, source.find(s).unwrap()).unwrap();
    assert_eq!(inspect("conditional").declaration, "@conditional");
    assert_ne!(
        inspect("in actors { if").documentation,
        inspect("in actors { break").documentation
    );
    for op in ["|=", "&="] {
        let item = inspect(op);
        assert_eq!(item.declaration, op);
        assert!(item.language.unwrap().example.is_some());
    }
    let items = completion(view.analysis(), file, 3, &|| false).unwrap();
    assert!(items.iter().any(|item| item.label == "conditional"));
}

#[test]
fn inherited_event_slot_names_show_inferred_types_without_binding_discarded_inputs() {
    let source = "script Listener; export event OnSignal(sender: Listener?, id: Int);
        state Ready { event OnSignal(_, number) { let message = number; } }";
    let view = sources(&[source]);
    let file = FileId(0);
    let ignored = source.find('_').unwrap();
    let binding = source.find("number").unwrap();
    let read = source.rfind("number").unwrap();
    assert_eq!(hover(&view, file, ignored).unwrap().declaration, "_");
    assert_eq!(
        super::definition(&view, file, read).unwrap().range.start,
        binding
    );
    let info = hover(&view, file, read).unwrap();
    assert_eq!(info.type_info.unwrap().value(), "Int");
    let hints = crate::inferred_type_hints(
        view.analysis(),
        file,
        folio_source::TextRange {
            start: ignored,
            end: source.find("let").unwrap(),
        },
    );
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].byte, binding + "number".len());
    assert_eq!(hints[0].label, ": Int");
}

#[test]
fn compound_flag_assignments_require_writable_completion_candidates() {
    let source = "script Demo; flags Access: Int { Read = 1 } fn Change() {
        var mask = Access.Read;
        let maskLimit = Access.Read;
        mask |= Access.Read;
        mask &= maskLimit;
    }";
    let view = sources(&[source]);
    for op in ["mask |=", "mask &="] {
        let at = source.find(op).unwrap() + 2;
        let items = completion(view.analysis(), FileId(0), at, &|| false).unwrap();
        assert!(items.iter().any(|item| item.label == "mask"));
        assert!(!items.iter().any(|item| item.label == "maskLimit"));
    }
}

#[test]
fn calls_to_short_event_implementations_show_the_inherited_argument_names() {
    let base = "script Base; export event Received(sender: Base?, id: Int);";
    let child = "script Listener : Base; override event Received(_, number);
        fn Announce() { Received(none, 3); }";
    let view = sources(&[base, child]);
    let file = FileId(1);
    assert!(
        !view.analysis().has_errors(),
        "{:?}",
        view.analysis().project_diagnostics()
    );
    let at = child.find("none").unwrap();
    let signature = super::signature_help(&view, file, at).unwrap();
    assert_eq!(signature.parameters, ["sender: Base?", "id: Int"]);
    assert!(signature.label.contains("Received(sender: Base?, id: Int)"));
    let hints = crate::parameter_hints(
        view.analysis(),
        file,
        folio_source::TextRange {
            start: at,
            end: child.len(),
        },
    );
    assert_eq!(
        hints
            .iter()
            .map(|hint| hint.label.as_str())
            .collect::<Vec<_>>(),
        ["sender:", "id:"]
    );
}

fn reed_host(source: &str) -> super::AnalysisHost {
    let mut host = super::AnalysisHost::new();
    host.apply_batch([super::InputEdit::Upsert {
        file: FileId(0),
        revision: super::Revision(1),
        source: super::SourceContent::Text(source.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    host
}

#[test]
fn skse_controls_library_and_module_event_completion_without_hiding_script_events() {
    let source = r#"module Events {
        pub event Added(id: Int) = "Added";
        pub const Count: Int = 1;
    }
    script Listener {
        import Events.{Added as Signal, Count};
        event OnInit() { let n = Events.Count; }
    }"#;
    let mut host = reed_host(source);
    for enabled in [false, true, false] {
        host.set_reed_skse(enabled);
        let view = host.view();
        let options = |needle: &str| {
            completion(&view, FileId(0), source.find(needle).unwrap(), &|| false).unwrap()
        };
        let owners = options("Events.Count");
        let contains = |name: &str| owners.iter().any(|item| item.label == name);
        assert!(contains("CK"));
        for name in ["Menus", "CameraStates", "Signal"] {
            assert_eq!(contains(name), enabled, "{name}");
        }
        for needle in ["Added as", "Count; }"] {
            let items = options(needle);
            assert!(items.iter().any(|item| item.label == "Count"));
            assert_eq!(items.iter().any(|item| item.label == "Added"), enabled);
        }
        let script = options("event OnInit");
        assert!(script.iter().any(|item| item.label == "event"));
        let module = options("event Added");
        assert!(!module.iter().any(|item| item.label == "native"));
        let event = module.iter().find(|item| item.label == "event");
        assert_eq!(event.is_some(), enabled);
        if let Some(event) = event {
            assert!(
                event
                    .documentation
                    .as_ref()
                    .unwrap()
                    .contains("RegisterForModEvent")
            );
        }
    }
}

#[test]
fn native_and_explicit_visibility_do_not_suggest_each_other() {
    let unfinished = "script Bridge; global native";
    let view = sources(&[unfinished]);
    let words = completion(view.analysis(), FileId(0), unfinished.len(), &|| false).unwrap();
    assert!(words.iter().any(|item| item.label == "native"));
    for prefix in ["export", "pub", "private"] {
        let source = format!("script Bridge; {prefix} /* access */ global na");
        let view = sources(&[&source]);
        let items = completion(view.analysis(), FileId(0), source.len(), &|| false).unwrap();
        assert!(!items.iter().any(|item| item.label == "native"), "{prefix}");
    }
    let source = "script Bridge; native fn Read(): Int; global native fn Store();";
    let view = sources(&[source]);
    let options = |needle: &str| {
        completion(
            view.analysis(),
            FileId(0),
            source.find(needle).unwrap(),
            &|| false,
        )
        .unwrap()
    };
    for needle in ["fn Read", "global native", "fn Store"] {
        let items = options(needle);
        assert!(items.iter().any(|item| item.label == "fn"));
        assert!(
            items
                .iter()
                .all(|item| !matches!(item.label.as_str(), "export" | "pub" | "private"))
        );
    }
    assert!(
        options("native fn Store")
            .iter()
            .any(|item| item.label == "native")
    );
}

#[test]
fn native_members_complete_as_exports_for_reed_and_papyrus_without_skse() {
    let api = "script Bridge; native fn Read(): Int; global native fn Store();
        pub global fn Internal(); fn Hidden();";
    let reed = "script Caller; fn Save(b: Bridge) { Bridge.Store(); let value = b.Read(); }";
    let papyrus = "ScriptName Client\nFunction Save(Bridge b)\n Bridge.Store()\n Int value = b.Read()\nEndFunction\n";
    let view = super::project([
        (api, SourceLanguage::Reed),
        (reed, SourceLanguage::Reed),
        (
            papyrus,
            SourceLanguage::Papyrus(folio_papyrus::PapyrusDialect::Skyrim),
        ),
    ]);
    for (file, source) in [(FileId(1), reed), (FileId(2), papyrus)] {
        let has = |needle: &str, name: &str| {
            completion(view.analysis(), file, source.find(needle).unwrap(), &|| {
                false
            })
            .unwrap()
            .iter()
            .any(|item| item.label == name)
        };
        assert!(has("Store", "Store") && !has("Store", "Read"));
        assert!(has("Read", "Read") && !has("Read", "Hidden"));
        assert_eq!(has("Store", "Internal"), file == FileId(1));
    }
}

#[test]
fn module_event_registration_links_to_its_contract_and_preserves_the_runtime_string() {
    let source = r#"module Events {
        pub event Added(actor: Form?, id: Int) = "Added";
    }
    script Form { native fn RegisterForModEvent(eventName: String, callback: String); }
    script Listener : Form {
        export event OnAdd(actor: Form?, id: Int);
        event OnInit() { RegisterForModEvent(Events.Added, nameof(OnAdd)); }
    }"#;
    let file = FileId(0);
    let mut host = reed_host(source);
    host.set_reed_skse(true);
    let view = super::IdeSnapshot::new(host.view(), false);
    assert!(
        !view.analysis().has_errors(),
        "{:?}",
        view.analysis().project_diagnostics()
    );
    let at = source.rfind("Added").unwrap();
    let info = hover(&view, file, at).unwrap();
    assert_eq!(
        info.declaration,
        r#"pub event Added(actor: Form?, id: Int) = "Added""#
    );
    assert!(
        semantic_tokens(&view, file)
            .iter()
            .any(|token| token.range.start == at && token.kind == SemanticTokenKind::Event)
    );
    let edits = super::rename(&view, file, at, "Joined").unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(edits[0].span.range.start, source.find("Added").unwrap());
    assert_eq!(edits[1].span.range.start, at);
}

#[test]
fn match_and_mask_operators_explain_their_own_syntactic_role() {
    let source = r#"script Panel;
        enum Mode: Int { Auto = 0, Manual = 1 }
        flags Access: Int { Read = 1, Write = 2 }
        form Shield: Spell = "Magic.esp" @ 0x801;
        fn Run(choice: Int) {
            let flags = Access.Read | Access.Write;
            let form = flags & Access.Read;
            let ok = match choice { Mode.Auto | Mode.Manual => true, _ => false };
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let tokens = semantic_tokens(&view, file);
    let at = |word: &str| source.find(word).unwrap();
    let inspect = |word| hover(&view, file, at(word)).unwrap();
    for word in ["enum", "flags", "form", "match", "_"] {
        let token = tokens.iter().find(|t| t.range.start == at(word)).unwrap();
        assert_eq!(token.kind, SemanticTokenKind::Keyword, "{word}");
        let help = inspect(word);
        assert_eq!(help.span.unwrap().range, token.range);
        assert_eq!(help.declaration, word);
        assert!(help.language.unwrap().example.is_some());
        if word != "_" {
            let items = completion(view.analysis(), file, at(word) + 2, &|| false).unwrap();
            let keyword = items.iter().find(|item| item.label == word).unwrap();
            assert_eq!(keyword.documentation, help.documentation);
        }
    }
    for word in ["flags =", "form ="] {
        assert_eq!(inspect(word).language, None);
    }
    for word in ["| Access", "| Mode", "& Access", "=> true", "@ 0x"] {
        let help = inspect(word);
        assert!(help.language.unwrap().example.is_some());
        assert!(help.documentation.is_some());
    }
    assert_ne!(
        inspect("| Access").documentation,
        inspect("| Mode").documentation
    );
    assert_eq!(inspect("0x801").details, ["Value of literal: 2049"]);
}

#[test]
fn signed_literal_previews_preserve_spelling_ranges_and_skip_trivia() {
    let source = r#"script Sample;
        fn Test(items: Int[]?) {
            let n = -2147483648;
            let f = -1.25;
            let mask = 0xFFFFFFFF - 4;
            let name = "雪\n🦊";
            let ok = true && !false;
            let empty = items == none;
            let bad = 2147483649;
            let invalid = "\q";
            // for i in 0..10
            /* defer { return; } */
        }"#;
    let view = sources(&[source]);
    let inspect = |needle: &str| hover(&view, FileId(0), source.find(needle).unwrap());
    for (needle, title, value) in [
        ("2147483648", "Int", "-2147483648"),
        ("1.25", "Float", "-1.25"),
        ("0xFF", "Int", "-1"),
        ("4;", "Int", "4"),
        ("雪", "String", r#""雪\n🦊""#),
        ("true", "Bool", "true"),
        ("false", "Bool", "false"),
        ("none", "none", "none"),
    ] {
        let item = inspect(needle).unwrap();
        assert_eq!(item.declaration, title);
        assert_eq!(item.details, [format!("Value of literal: {value}")]);
        assert_eq!(item.source, SourceLanguage::Reed);
    }
    let span = inspect("2147483648").unwrap().span.unwrap().range;
    assert_eq!(&source[span.start..span.end], "-2147483648");
    assert_eq!(inspect("Int[]?").unwrap().declaration, "Int[]?");
    for needle in ["2147483649", r#""\q"#] {
        assert!(inspect(needle).unwrap().details[0].starts_with("Invalid"));
    }
    for needle in ["for i", "defer", "/*", " = "] {
        assert!(inspect(needle).is_none(), "{needle}");
    }
}

#[test]
fn keyword_highlighting_and_help_cover_patterns_cleanup_names_and_iteration() {
    let source = r#"script Tracker;
        @unmangled var active: Bool;
        state Ready {}
        export event OnStart();
        fn Run(items: Int[]?) {
            defer { active = false; }
            if let [first, .., last] = items {
                for i in (first..last).Reversed() {
                    if i < 0 { continue; }
                    if i > 5 { break; }
                    let label = $"state {stateof(Ready)} at {i}";
                    let name = nameof(OnStart);
                }
            }
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let tokens = semantic_tokens(&view, file);
    let at = |needle: &str| source.find(needle).unwrap();
    for word in [
        "if let", "let [", "defer", "for i", "in (", "continue", "break", "stateof", "nameof",
    ] {
        let byte = at(word);
        let index = tokens.iter().find(|t| t.range.start == byte).unwrap();
        assert_eq!(index.kind, SemanticTokenKind::Keyword, "{word}");
        let help = hover(&view, file, byte).unwrap();
        assert_eq!(help.span.unwrap().range, index.range);
        assert!(help.language.unwrap().example.is_some());
        assert!(help.documentation.is_some());
    }
    let inspect = |needle| hover(&view, file, at(needle)).unwrap();
    assert_eq!(inspect("let [").declaration, "if let");
    assert_eq!(
        inspect("[first").declaration,
        inspect(".., last").declaration
    );
    assert_ne!(
        inspect(".., last").documentation,
        inspect("..last").documentation
    );
    assert_eq!(inspect("Reversed()").declaration, "Reversed()");
    assert_eq!(inspect("unmangled").declaration, "@unmangled");
    assert!(inspect("state {").declaration.contains("String"));
    assert!(inspect("i}").declaration.starts_with("for i in"));
    assert!(inspect("Ready)").symbol.is_some());
    assert!(inspect("OnStart)").symbol.is_some());
    let options = completion(view.analysis(), file, at("defer") + 3, &|| false).unwrap();
    let option = options.iter().find(|item| item.label == "defer").unwrap();
    assert!(option.documentation.is_some());
}

#[test]
fn contextual_words_do_not_hide_symbols_or_leak_into_text() {
    let source = r#"script Tracker;
        var count: Int;
        property Count: Int {
            get => count;
            set(get) { count = get; }
        }
        fn Reversed(): Int[] => [count];
        fn Run() {
            let label = "defer";
            let msg = $"for {self.Count}";
            for i in self.Reversed() { count += i; }
        }"#;
    let view = sources(&[source]);
    let file = FileId(0);
    let inspect = |needle: &str| hover(&view, file, source.find(needle).unwrap()).unwrap();
    assert_eq!(inspect("defer").declaration, "String");
    assert!(inspect("get =>").documentation.is_some());
    assert!(inspect("set(").documentation.is_some());
    assert!(inspect("get;").language.is_none());
    assert!(inspect("Reversed() {").declaration.contains("fn Reversed"));
    let receiver = inspect("self.Count");
    assert_eq!(receiver.declaration, "self: Tracker");
    assert!(receiver.symbol.is_some());
    assert!(receiver.documentation.is_some());
    let tokens = semantic_tokens(&view, file);
    for needle in ["get)", "for {", "defer", "Reversed() {"] {
        let start = source.find(needle).unwrap();
        assert!(
            !tokens
                .iter()
                .any(|t| t.range.start == start && t.kind == SemanticTokenKind::Keyword)
        );
    }
}
