use super::{
    AnalysisHost, FileId, IdeSnapshot, InputEdit, Revision, SourceContent, SourceLanguage, hover,
    sources,
};

pub(super) fn details(view: &IdeSnapshot, client: &str, needle: &str) -> String {
    assert!(
        !view.analysis.has_errors(),
        "{:?}",
        view.analysis.diagnostics(FileId(0))
    );
    hover(view, FileId(0), client.find(needle).unwrap())
        .unwrap()
        .details
        .join(" ")
}

#[test]
fn inline_notes_show_the_bound_api_and_do_not_annotate_imports() {
    let client = "script Panel; import CK.AsPlayer as Check;
        fn Read(target: Actor?): Actor? => Check(target);";
    let api = "script ObjectReference {} script Actor : ObjectReference {}
        script Game { global native fn GetPlayer(): Actor?; }";
    let view = sources(&[client, api]);
    let call = details(&view, client, "Check(target)");
    assert!(
        call.contains("Expanded") && call.contains("Game.GetPlayer × 1"),
        "{call}"
    );
    assert!(!details(&view, client, "AsPlayer").contains("Expanded"));
}

#[test]
fn expansion_follows_the_current_consumer_and_its_call_count() {
    let client = "script Panel; fn A(): Int => Helpers.Add(3);";
    let library = "module Helpers; pub fn Add(x: Int): Int => x + 1;";
    let many = format!(
        "script Another; fn Use() {{ {} }}",
        "Helpers.Add(1);".repeat(15)
    );
    let view = sources(&[client, library, &many]);
    let call = details(&view, client, "Add(3)");
    assert!(call.contains("Automatically expanded"), "{call}");
    let other = hover(&view, FileId(2), many.find("Add").unwrap())
        .unwrap()
        .details
        .join(" ");
    assert!(
        other.contains("Shared helper") && other.contains("limit"),
        "{other}"
    );
}

#[test]
fn menu_waits_propagate_across_helpers_and_distinguish_receiver_storage() {
    let client = "script Panel; var counter: Int;
        property Size: Int;
        fn Read(other: Panel): Int {
            Actions.Open();
            if Size > 0 { return counter; }
            other.Size
        }";
    let helper = "script Actions; import Utility.WaitMenuMode as Delay;
        pub global fn Open() { WaitForMenu(); }
        global fn WaitForMenu() { Delay(0.1); }";
    let api = "script Utility; global native fn WaitMenuMode(seconds: Float);";
    let view = sources(&[client, helper, api]);
    let call = details(&view, client, "Open()");
    for expected in [
        "Utility.WaitMenuMode",
        "even in menu mode",
        "instance fields",
        "properties on this instance",
        "properties on other objects",
    ] {
        assert!(call.contains(expected), "{call}");
    }
}

#[test]
fn a_sibling_branch_and_a_captured_value_are_not_later_shared_reads() {
    let client = "script Panel; var counter: Int;
        fn Read(flag: Bool): Int {
            let saved = counter;
            if flag { Utility.Wait(0.3); return saved; }
            counter
        }
        fn Update() { Utility.WaitGameTime(1.0); }";
    let api = "script Utility; global native fn Wait(seconds: Float);
        global native fn WaitGameTime(hours: Float);";
    let view = sources(&[client, api]);
    let call = details(&view, client, "Wait(");
    assert!(
        call.contains("outside menu mode") && !call.contains("instance fields"),
        "{call}"
    );
    assert!(details(&view, client, "WaitGameTime").contains("in-game hours"));
}

#[test]
fn a_script_function_named_wait_is_not_an_engine_clock() {
    let client = "script Panel; fn Read() { Utility.Wait(1.0); }";
    let api = "script Utility; pub global fn Wait(seconds: Float) { let ignored = seconds; }";
    let view = sources(&[client, api]);
    assert!(!details(&view, client, "Wait(").contains("suspend"));
}

#[test]
fn a_selected_native_wait_survives_nested_expansion_and_a_loop_back_edge() {
    let client = "script Panel {
        import extension Utility.Wait as Sleep;
        var busy: Bool;
        fn Run() { while busy { Steps.Pause(); } }
        fn Rest(seconds: Float) { seconds.Sleep(); }
    }
    module Steps {
        pub inline fn Pause() { Delay(); }
        inline fn Delay() { Utility.Wait(0.2); }
    }";
    let mut host = AnalysisHost::new();
    let mut sdk = folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Utility","members":[
            {"name":"Wait","kind":"function","global":true,"native":true,
             "parameters":[{"name":"seconds","ty":"Float"}]}
        ]}]
    }"#).unwrap();
    host.set_external_declarations(vec![sdk.clone()]);
    host.apply_batch([InputEdit::Upsert {
        file: FileId(0),
        revision: Revision(1),
        source: SourceContent::Text(client.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    let view = IdeSnapshot::new(host.view(), false);
    let extension = details(&view, client, "Sleep()");
    assert!(
        extension.contains("Papyrus global Utility.Wait") && extension.contains("suspend"),
        "{extension}"
    );
    let call = details(&view, client, "Pause()");
    for expected in ["Utility.Wait × 1", "outside menu mode", "instance fields"] {
        assert!(call.contains(expected), "{call}");
    }

    // A different provider can supply a script implementation of the same API.
    let folio_format_declarations::MemberData::Function { native, .. } =
        &mut sdk.scripts[0].members[0].data
    else {
        unreachable!()
    };
    *native = false;
    host.set_external_declarations(vec![sdk]);
    let changed = IdeSnapshot::with_previous(host.view(), false, Some(&view));
    let call = details(&changed, client, "Pause()");
    assert!(call.contains("Utility.Wait × 1"), "{call}");
    assert!(!details(&changed, client, "Sleep()").contains("suspend"));
    assert!(
        !call.contains("suspend") && !call.contains("instance fields"),
        "{call}"
    );
}

#[test]
fn form_reads_are_counted_by_declaration_in_one_body() {
    let client = r#"script Panel;
        form Item: Form = "Example.esp" @ 1;
        fn First(): Form? { let previous = Item; return Item; }
        fn Second(): Form? => Item;"#;
    let api = "script Form {} script Game { global native fn GetFormFromFile(id: Int, file: String): Form?; }";
    let view = sources(&[client, api]);
    let first = details(&view, client, "Item; return");
    assert!(
        first.contains("2 read sites") && first.contains("Game.GetFormFromFile"),
        "{first}"
    );
    let second = hover(&view, FileId(0), client.rfind("Item").unwrap()).unwrap();
    assert!(
        !second
            .details
            .iter()
            .any(|note| note.contains("read sites"))
    );
}
