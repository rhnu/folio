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

#[test]
fn numbers_select_the_first_parameter_even_when_written_last() {
    let code = "script Client; import extension Numbers.{Min, Max, Clamp};
        fn Small(value: Int) => value.Clamp(0, 8).Min(4).Max(1);
        fn Fraction(value: Float) => Numbers.Clamp(maximum = 1.0, minimum = 0.0, .value).Min(0.5).Max(0.1);";
    let mut inputs = host(&[code, "script Other;"]);
    for revision in 1..=2 {
        if revision == 2 {
            inputs
                .apply_batch([edit(1, revision, "script Other; fn Value() => 3;")])
                .unwrap();
        }
        let view = inputs.view();
        valid(&view);
        let module = view.reed_module_file("Numbers").unwrap();
        for (name, expected) in [("Clamp(0", Type::Int), ("Clamp(maximum", Type::Float)] {
            let at = code.find(name).unwrap();
            assert_eq!(view.definition(FileId(0), at).unwrap().file, module);
            assert_eq!(view.type_at(FileId(0), at), Some(expected));
        }
        // The body cache must replay all the concrete signatures needed by the caller.
        let script = view.script("Client").unwrap();
        for ty in [Type::Int, Type::Float] {
            assert!(script.module_helpers.iter().any(|id| {
                let helper = &script.members[id.0];
                helper.ty == ty
                    && helper.parameters.len() == 3
                    && helper.parameters.iter().all(|parameter| parameter.ty == ty)
            }));
        }
    }
}

#[test]
fn array_helpers_preserve_object_types_across_qualified_and_extension_calls() {
    let code = "script Client;
        import extension Arrays.{FirstOrNone, LastOrNone, CountPresent, ContainsNone, IsEmpty};
        fn ActorAt(items: Actor[]?) => Arrays.FirstOrNone(.items) ?? Arrays.LastOrNone(.items);
        fn RefAt(items: ObjectReference[]) => items.LastOrNone() ?? items.FirstOrNone();
        fn Total(items: Actor[]): Int =>
            if items.IsEmpty() || !items.ContainsNone() { 0 } else { items.CountPresent() };
        fn Empty(items: Int[]?): Bool => Arrays.IsEmpty(items);";
    let inputs = host(&[code, REFERENCE, ACTOR]);
    let view = inputs.view();
    valid(&view);
    for (name, element) in [
        ("FirstOrNone(.items)", "Actor"),
        ("FirstOrNone()", "ObjectReference"),
    ] {
        let at = code.find(name).unwrap();
        assert_eq!(
            view.type_at(FileId(0), at),
            Some(Type::Nullable(Box::new(Type::Script(element.into()))))
        );
        assert_eq!(
            view.definition(FileId(0), at).unwrap().file,
            view.reed_module_file("Arrays").unwrap()
        );
    }
}

#[test]
fn helper_families_reject_untyped_or_incompatible_values() {
    for call in [
        "Numbers.Min(true, false)",
        "Numbers.Max(1, 1.5)",
        "Arrays.IsEmpty(none)",
        "Arrays.CountPresent(items)",
        "Arrays.FirstOrNone(items)",
    ] {
        let code = format!("script Client; fn F(items: Int[]) => {call};");
        assert!(
            codes(&host(&[&code]).view(), 0)
                .iter()
                .any(|code| code == "reed.type-mismatch"),
            "{call}"
        );
    }
    valid(
        &host(&[
            "module Numbers; pub fn Min(a: Bool, b: Bool): Bool => a && b;",
            "script Client; fn Value() => Numbers.Min(true, false);",
        ])
        .view(),
    );
}

#[test]
fn sdk_requirements_are_local_to_each_helper() {
    let code = "script Client; import extension Actors.IsAlive;
        fn Live(actor: Actor) => actor.IsAlive();
        fn Label(item: Form) => Forms.GetEditorID(item);
        fn Search(text: String) => Strings.Contains(text, \"tag\");";
    let mut inputs = host(&[
        code,
        "ScriptName Form\n",
        "ScriptName Actor extends Form\nBool Function IsDead() Native\n",
        "ScriptName StringUtil\nInt Function Find(String s, String part, Int start = 0) Global Native\n",
    ]);
    assert!(
        codes(&inputs.view(), 0)
            .iter()
            .any(|code| code == "reed.skse-disabled")
    );
    inputs.set_reed_skse(true);
    let missing = inputs.view();
    let diagnostics = missing.diagnostics(FileId(0)).unwrap();
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == "reed.library-api" && d.message.contains("PO3_SKSEFunctions"))
    );
    inputs.apply_batch([edit(4, 1, "ScriptName PO3_SKSEFunctions\nString Function GetFormEditorID(Form item) Global Native\n")]).unwrap();
    valid(&inputs.view());
}
