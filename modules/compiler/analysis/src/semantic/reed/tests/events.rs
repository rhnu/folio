use folio_hir::{ExpressionKind, Symbol};

use super::{FileId, Type, codes, edit, host, valid};

const SDK: &str =
    "ScriptName Form\nFunction RegisterForModEvent(String eventName, String callbackName) Native\n";
const EVENTS: &str =
    r#"module Signals; pub event Joined(actor: Form?, threadId: Int) = "Team_Joined";"#;
const LISTENER: &str = "script Listener: Form;
    export event OnJoin(actor: Form?, id: Int);
    fn Register() { RegisterForModEvent(Signals.Joined, nameof(OnJoin)); }";

#[test]
fn raw_registration_checks_only_a_known_callback_owner_on_the_actual_sdk_method() {
    let other = "script Other: Form; export fn OnCall();";
    let source = r#"script Listener: Form;
        fn Start() { RegisterForModEvent("Any", nameof(Other.OnCall)); }"#;
    assert_eq!(
        codes(&host(&[source, other, SDK]).view(), 0),
        ["reed.callback-target"]
    );
    valid(
        &host(&[
            &source.replace("nameof(Other.OnCall)", "\"OnCall\""),
            other,
            SDK,
        ])
        .view(),
    );
    let inherited = source.replace("Listener: Form", "Listener: Other");
    valid(&host(&[&inherited, other, SDK]).view());
    let fake = SDK.replace("Form", "Custom");
    valid(
        &host(&[
            &source.replace("Listener: Form", "Listener: Custom"),
            other,
            SDK,
            &fake,
        ])
        .view(),
    );
}

#[test]
fn typed_unregistration_uses_the_one_string_native_and_preserves_explicit_calls() {
    let api = "ScriptName Form\nFunction UnregisterForModEvent(String eventName) Native\n";
    let source =
        "script Listener: Form; fn Stop() { UnregisterForModEvent(eventName = Signals.Joined); }";
    let mut project = host(&[source, EVENTS, api]);
    assert_eq!(codes(&project.view(), 0), ["reed.skse-disabled"]);
    project.set_reed_skse(true);
    valid(&project.view());
    project
        .apply_batch([edit(2, 2, &api.replace(" Native", "\nEndFunction"))])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.mod-event-context"]);
    valid(&host(&[&source.replace("Signals.Joined", "\"Unknown\""), api]).view());
}

#[test]
fn callback_completion_tracks_the_receiver_and_selected_contract_even_while_typing() {
    let listener = "script Listener: Form;
        export event OnJoin(actor: Form?, id: Int);
        export event OnDrop(actor: Form?, id: Float);
        export fn OnFunction(actor: Form?, id: Int);";
    let source = "script Client; import Listener as Target;
        fn Register(target: Target) { target.RegisterForModEvent(Signals.Joined, nameof(Target.OnJoin)); }";
    let mut project = host(&[source, listener, EVENTS, SDK]);
    project.set_reed_skse(true);
    valid(&project.view());
    for (revision, name) in [(1, "OnJoin"), (2, "On"), (3, "")] {
        let text = source.replace("OnJoin", name);
        if revision > 1 {
            project.apply_batch([edit(0, revision, &text)]).unwrap();
        }
        let view = project.view();
        let byte = text.find("Target.").unwrap() + "Target.".len() + name.len();
        let entries = view
            .completion_candidates(FileId(0), byte, None, name, &|| false)
            .unwrap();
        assert_eq!(
            entries
                .iter()
                .filter_map(|e| e.spelling.as_deref())
                .collect::<Vec<_>>(),
            ["OnJoin"],
            "{text}"
        );
    }
    project
        .apply_batch([edit(
            0,
            4,
            &source.replace("target: Target", "target: Form"),
        )])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.mod-event-signature"]);
}

#[test]
fn engine_event_aliases_keep_runtime_slots_and_nullable_types() {
    let source = "script Effect: ActiveMagicEffect;
        event OnEffectStart(_, caster) { let actor:Actor? = caster; }
        state Disabled { event OnEffectStart(_, _); }";
    let mut project = host(&[source]);
    project.set_external_declarations(vec![folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Actor"},{"name":"ActiveMagicEffect","members":[
            {"name":"OnEffectStart","kind":"event","parameters":[
                {"name":"akTarget","ty":"Actor"},{"name":"akCaster","ty":"Actor"}
            ]}
        ]}]
    }"#).unwrap()]);
    let view = project.view();
    valid(&view);
    let file = FileId(0);
    let use_site = source.rfind("caster").unwrap();
    assert_eq!(
        view.definition(file, use_site).unwrap().range.start,
        source.find("caster").unwrap()
    );
    assert_eq!(
        view.type_at(file, use_site),
        Some(Type::Nullable(Box::new(Type::Script("Actor".into()))))
    );
    let api = &view.reed_exports()[0];
    for event in [&api.members[0], &api.states[0].members[0]] {
        let parameters = event.parameters();
        assert_eq!(parameters.len(), 2);
        assert_eq!(parameters[0].name, "akTarget");
        assert_eq!(parameters[1].name, "akCaster");
    }
    project
        .apply_batch([edit(0, 2, &source.replacen("caster", "target", 1))])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.unknown-name"]);
}

#[test]
fn ignored_and_inferred_bindings_require_an_actual_event_slot() {
    let base = "script Base; export event Ready(id: Int, ok: Bool);";
    let child = "script Child: Base; override event Ready(number, _) { let n: Int = number; }
        state Active { event Ready(_, enabled) { if enabled { return; } } }";
    valid(&host(&[base, child]).view());
    for (member, code) in [
        ("export event Extra(value);", "reed.event-parameter"),
        ("export event Extra(_: Int);", "reed.event-parameter"),
        (
            "override event Ready(_, _) { let n = _; }",
            "reed.unknown-name",
        ),
        ("override event Ready(id, id);", "reed.duplicate-parameter"),
        (
            "override event Ready(id, ok: Int);",
            "reed.signature-mismatch",
        ),
        ("override event Ready(_);", "reed.signature-mismatch"),
        ("override event Ready(_, _, _);", "reed.event-parameter"),
        ("override event Ready(_, ok = true);", "reed.event-default"),
        ("export event Extra() = \"Other\";", "reed.module-event"),
    ] {
        let source = format!("script Child: Base; {member}");
        let issues = codes(&host(&[base, &source]).view(), 1);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{member}: {issues:?}"
        );
    }
}

#[test]
fn native_bindings_publish_their_exact_name_and_reject_explicit_visibility() {
    let api = "script Bridge; global native fn Record(value: Int); native fn Read(): Int;";
    let reed = "script User; fn Use(b: Bridge) { Bridge.Record(b.Read()); }";
    let papyrus =
        "ScriptName Legacy\nFunction Run(Bridge b)\nBridge.Record(b.Read())\nEndFunction\n";
    let view = host(&[api, reed, papyrus]).view();
    valid(&view);
    let api = &view.reed_exports()[0];
    for (name, global) in [("Record", true), ("Read", false)] {
        let function = api.members.iter().find(|m| m.name == name).unwrap();
        assert!(function.is_native());
        assert_eq!(function.is_global(), global);
    }
    for modifier in ["export", "pub", "private"] {
        for declaration in [
            "global native fn Record(value: Int);",
            "native event Ready();",
        ] {
            let text = format!("script Bridge; {modifier} {declaration}");
            assert_eq!(codes(&host(&[&text]).view(), 0), ["reed.native-access"]);
        }
    }
}

#[test]
fn native_bindings_cannot_supply_a_body_or_replace_a_state_or_internal_abi() {
    let base = "script Base; pub fn Read(): Int => 1;";
    for (source, code) in [
        (
            "script Bridge; native fn Read() { return; }",
            "reed.function-body",
        ),
        (
            "script Bridge; inline native fn Read();",
            "reed.inline-dispatch",
        ),
        ("module Bridge; native fn Read();", "reed.modifier"),
        (
            "script Bridge: Base; override native fn Read(): Int;",
            "reed.native-abi",
        ),
        (
            "script Bridge; native fn Read(); state Busy { native fn Read(); }",
            "reed.state-modifier",
        ),
    ] {
        let issues = codes(&host(&[base, source]).view(), 1);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{source}: {issues:?}"
        );
    }
}

#[test]
fn registration_uses_named_slots_and_rechecks_changed_contracts() {
    let source = LISTENER
        .replace(
            "export event",
            "import Signals.Joined as Join; export event",
        )
        .replace(
            "Signals.Joined, nameof(OnJoin)",
            "callbackName = nameof(OnJoin), eventName = Join",
        );
    let mut project = host(&[&source, EVENTS, SDK]);
    assert_eq!(codes(&project.view(), 0), ["reed.skse-disabled"]);
    assert_eq!(codes(&project.view(), 1), ["reed.skse-disabled"]);
    project.set_reed_skse(true);
    for (revision, key) in [(1, "Team_Joined"), (2, "Team_Change")] {
        if revision > 1 {
            project
                .apply_batch([edit(1, revision, &EVENTS.replace("Team_Joined", key))])
                .unwrap();
        }
        let view = project.view();
        valid(&view);
        let file = FileId(0);
        assert_eq!(
            view.definition(file, source.rfind("Join").unwrap())
                .unwrap()
                .file,
            FileId(1)
        );
        assert!(view.script("Signals").is_none());
        let script = view.script("Listener").unwrap();
        assert!(script.module_helpers.is_empty());
        assert!(script.expressions().any(|(_, expr)| {
            matches!(&expr.kind, ExpressionKind::Literal(c) if c.spelling() == format!("\"{key}\""))
                && matches!(&expr.binding, Some(b) if matches!(b.symbol, Symbol::ModEvent { .. }))
        }));
    }
    project
        .apply_batch([edit(1, 3, &EVENTS.replace("Int", "Bool"))])
        .unwrap();
    assert_eq!(codes(&project.view(), 0), ["reed.mod-event-signature"]);
}

#[test]
fn contracts_require_the_skse_method_and_a_matching_named_callback_on_its_receiver() {
    let mut project = host(&[LISTENER, EVENTS, SDK]);
    project.set_reed_skse(true);
    valid(&project.view());
    for (before, after, code) in [
        ("nameof(OnJoin)", "\"OnJoin\"", "reed.mod-event-callback"),
        ("id: Int", "id: Float", "reed.mod-event-signature"),
        ("export event", "export fn", "reed.mod-event-signature"),
        ("export event", "fn", "reed.callback-required"),
        (
            "Register() { RegisterFor",
            "Register(other: Form) { other.RegisterFor",
            "reed.mod-event-signature",
        ),
        (
            "fn Register()",
            "fn Use() { let s = Signals.Joined; } fn Register()",
            "reed.mod-event-context",
        ),
        (
            "fn Register()",
            "fn Use() { const s = Signals.Joined; } fn Register()",
            "reed.constant-required",
        ),
    ] {
        let text = LISTENER.replace(before, after);
        let mut project = host(&[&text, EVENTS, SDK]);
        project.set_reed_skse(true);
        let issues = codes(&project.view(), 0);
        assert!(
            issues.iter().any(|issue| issue == code),
            "{text}: {issues:?}"
        );
    }
    let fake = SDK.replace("Form", "Impostor");
    let mut project = host(&[
        &LISTENER.replace(": Form;", ": Impostor;"),
        EVENTS,
        SDK,
        &fake,
    ]);
    project.set_reed_skse(true);
    assert_eq!(codes(&project.view(), 0), ["reed.mod-event-context"]);
    let plain = LISTENER.replace("Signals.Joined, nameof(OnJoin)", "\"Unknown\", \"OnJoin\"");
    valid(&host(&[&plain, SDK]).view());
}

#[test]
fn only_the_native_instance_signature_accepts_module_events() {
    for sdk in [
        SDK.replace(" Native", "\nEndFunction"),
        SDK.replace("Function", "Int Function"),
        SDK.replace("callbackName", "callbackName = \"\""),
        SDK.replace("callbackName", "callbackName, Int count = 0"),
    ] {
        let mut project = host(&[LISTENER, EVENTS, &sdk]);
        project.set_reed_skse(true);
        assert_eq!(
            codes(&project.view(), 0),
            ["reed.mod-event-context"],
            "{sdk}"
        );
    }
    let ordinary = LISTENER.replace(
        "fn Register() { RegisterForModEvent(Signals.Joined, nameof(OnJoin)); }",
        "fn Register(eventName: String, callback: String) { RegisterForModEvent(eventName, callback); }",
    );
    let mut project = host(&[&ordinary, SDK]);
    valid(&project.view());
    project.set_reed_skse(true);
    valid(&project.view());
}

#[test]
fn module_events_cannot_supply_a_dispatch_modifier_or_implementation() {
    for (declaration, expected) in [
        ("native event Done() = \"Done\";", "reed.modifier"),
        ("global event Done() = \"Done\";", "reed.modifier"),
        ("export event Done() = \"Done\";", "reed.modifier"),
        ("inline event Done() = \"Done\";", "reed.modifier"),
        ("override event Done() = \"Done\";", "reed.modifier"),
        ("event Done() { return; }", "reed.module-event"),
        ("event Done();", "reed.module-event"),
        ("event Done(): Int = \"Done\";", "reed.event-return"),
    ] {
        let source = format!("module Signals; {declaration}");
        let mut project = host(&[&source]);
        project.set_reed_skse(true);
        assert_eq!(codes(&project.view(), 0), [expected], "{source}");
    }
    let invalid = r#"module Signals; state Busy { pub event Joined() = "Busy"; }"#;
    let mut project = host(&[LISTENER, invalid, SDK]);
    project.set_reed_skse(true);
    let view = project.view();
    assert_eq!(codes(&view, 1), ["reed.module-member"]);
    assert_eq!(codes(&view, 0), ["reed.unknown-member"]);
}

#[test]
fn event_contracts_require_named_typed_parameters_and_a_runtime_key() {
    let private = EVENTS.replace("pub event", "private event");
    let mut project = host(&[LISTENER, &private, SDK]);
    assert_eq!(codes(&project.view(), 0), ["reed.inaccessible-member"]);
    project.set_reed_skse(true);
    assert_eq!(codes(&project.view(), 0), ["reed.inaccessible-member"]);
    for (before, after, code) in [
        ("actor: Form?", "actor", "reed.event-parameter"),
        ("actor: Form?", "_: Form?", "reed.event-parameter"),
        ("actor: Form?", "actor: Form", "reed.nullable-input"),
        ("threadId: Int", "threadId: Int = 0", "reed.event-default"),
        ("Team_Joined", "", "reed.mod-event-name"),
    ] {
        let mut project = host(&[LISTENER, &EVENTS.replace(before, after), SDK]);
        project.set_reed_skse(true);
        let view = project.view();
        let mut issues = codes(&view, 0);
        issues.extend(codes(&view, 1));
        assert!(
            issues.iter().any(|issue| issue == code),
            "{after}: {issues:?}"
        );
    }
}
