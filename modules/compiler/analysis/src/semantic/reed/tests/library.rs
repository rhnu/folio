use folio_hir::{ConstantValue, ExpressionKind};

use super::{FileId, Type, codes, edit, host, valid};

const REFERENCE: &str = "ScriptName ObjectReference\n";
const ACTOR: &str = "ScriptName Actor extends ObjectReference\n";
const GAME: &str = "ScriptName Game\nActor Function GetPlayer() Global Native\n";

#[test]
fn ck_requires_the_selected_sdk_only_at_a_use_and_tracks_edits() {
    valid(&host(&["script Independent; fn Cost() => 3;"]).view());
    let code = "script Client; import CK.AsPlayer as Player;
        fn Local(subject: ObjectReference?) => Player(subject);
        fn Qualified(subject: ObjectReference?) => CK.AsPlayer(subject);";
    let mut inputs = host(&[code, REFERENCE, ACTOR, "ScriptName Game\n"]);
    assert!(
        codes(&inputs.view(), 0)
            .iter()
            .any(|code| code == "reed.library-api")
    );
    inputs.apply_batch([edit(3, 2, GAME)]).unwrap();
    let view = inputs.view();
    valid(&view);
    let module = view.reed_module_file("CK").unwrap();
    for needle in ["Player(subject)", "AsPlayer(subject)"] {
        let at = code.find(needle).unwrap();
        assert_eq!(view.definition(FileId(0), at).unwrap().file, module);
        assert_eq!(
            view.type_at(FileId(0), at),
            Some(Type::Nullable(Box::new(Type::Script("Actor".into()))))
        );
    }
    assert!(view.script("CK").is_none());
    inputs
        .apply_batch([edit(
            3,
            3,
            &GAME.replace("GetPlayer()", "GetPlayer(Int index)"),
        )])
        .unwrap();
    assert!(
        codes(&inputs.view(), 0)
            .iter()
            .any(|code| code == "reed.library-api")
    );
    valid(&view);
}

#[test]
fn skse_modules_follow_the_policy_and_explicit_calls_remain_available() {
    let source = "script Client; import Menus.Dialogue; fn Menu() => Dialogue;
        fn Camera() => CameraStates.Dragon; fn Call() => UI.IsMenuOpen(Menus.Crafting);";
    let ui = "ScriptName UI\nBool Function IsMenuOpen(String name) Global Native\n";
    let mut inputs = host(&[source, ui]);
    let before = inputs.view();
    assert!(
        codes(&before, 0)
            .iter()
            .any(|code| code == "reed.skse-disabled")
    );
    inputs.set_reed_skse(true);
    let enabled = inputs.view();
    valid(&enabled);
    let script = enabled.script("Client").unwrap();
    for (needle, expected) in [
        ("Dialogue;", ConstantValue::String("Dialogue Menu".into())),
        ("Crafting", ConstantValue::String("Crafting Menu".into())),
        ("Dragon", ConstantValue::Int(12)),
    ] {
        let at = source.rfind(needle).unwrap();
        let (_, expr) = script.expression_at(FileId(0), at).unwrap();
        assert!(
            matches!(&expr.kind, ExpressionKind::Literal(c) if c.value() == Some(&expected)),
            "{needle}: {expr:?}"
        );
    }
    let members = |view: &crate::AnalysisView| {
        view.completion_candidates(
            FileId(0),
            source.find("Crafting").unwrap(),
            None,
            "",
            &|| false,
        )
        .unwrap()
        .into_iter()
        .filter_map(|candidate| candidate.spelling)
        .collect::<Vec<_>>()
    };
    for name in ["Crafting", "Dialogue", "Inventory"] {
        assert!(members(&enabled).iter().any(|member| member == name));
    }
    inputs.set_reed_skse(false);
    assert_eq!(members(&inputs.view()), [] as [String; 0]);
    assert!(before.reed_module_file("Menus").is_none());
    assert!(enabled.reed_module_file("Menus").is_some());
    inputs
        .apply_batch([edit(
            0,
            2,
            "script Client; fn Call() => UI.IsMenuOpen(\"Dialogue Menu\");",
        )])
        .unwrap();
    valid(&inputs.view());
}

#[test]
fn reed_library_values_have_the_sdk_spelling_and_numeric_ids_without_sdk_scripts() {
    let code = "script Client; fn Hit() => ActorValues.Health;
        fn Searching() => CombatStates.Searching; fn Sit() => SitStates.Sitting;
        fn Sleep() => SleepStates.WantsToWake; fn Key() => Keys.F12;
        fn Item() => ControlNames.QuickInventory; fn Open() => Menus.Inventory;
        fn Camera() => CameraStates.Horse;";
    let mut inputs = host(&[code]);
    assert!(codes(&inputs.view(), 0).contains(&"reed.skse-disabled".to_owned()));
    inputs.set_reed_skse(true);
    let view = inputs.view();
    valid(&view);
    let script = view.script("Client").unwrap();
    for (spelling, expected) in [
        ("Health", ConstantValue::String("Health".into())),
        ("Searching", ConstantValue::Int(2)),
        ("Sitting", ConstantValue::Int(3)),
        ("WantsToWake", ConstantValue::Int(4)),
        ("F12", ConstantValue::Int(88)),
        (
            "QuickInventory",
            ConstantValue::String("Quick Inventory".into()),
        ),
        ("Inventory", ConstantValue::String("InventoryMenu".into())),
        ("Horse", ConstantValue::Int(10)),
    ] {
        let (_, expr) = script
            .expression_at(FileId(0), code.rfind(spelling).unwrap())
            .unwrap();
        assert!(
            matches!(&expr.kind, ExpressionKind::Literal(c) if c.value() == Some(&expected)),
            "{spelling}: {expr:?}"
        );
    }
}

#[test]
fn an_existing_owner_keeps_its_members_without_merging_library_names() {
    let code = "script Client; fn Get() => CK.Number; fn Name() => Menus.Name;";
    let mut inputs = host(&[
        code,
        "module CK; pub const Number: Int = 9;",
        "module Menus; pub const Name: String = \"My Menu\";",
    ]);
    inputs.set_reed_skse(true);
    let view = inputs.view();
    valid(&view);
    assert_eq!(
        view.definition(FileId(0), code.find("Number").unwrap())
            .unwrap()
            .file,
        FileId(1)
    );
    assert!(view.reed_module_file("CK").is_none());
    assert!(view.reed_module_file("Menus").is_none());
}
