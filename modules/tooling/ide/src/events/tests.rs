use folio_analysis::{AnalysisHost, InputEdit, SourceContent, SourceLanguage};
use folio_source::Revision;

use super::*;

fn view(source: &str, skse: bool) -> IdeSnapshot {
    let mut host = AnalysisHost::new();
    host.set_reed_skse(skse);
    host.apply_batch([InputEdit::Upsert {
        file: FileId(0),
        revision: Revision(1),
        source: SourceContent::Text(source.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    IdeSnapshot::new(host.view(), false)
}

#[test]
fn state_headers_suggest_only_available_contracts_and_insert_all_parameter_slots() {
    let source = "script Base { export event OnSignal(value: Int, target: Base?); }
        script Child: Base {
            export event OnUsed();
            state Idle { event OnUsed(); event On }
        }";
    let snapshot = view(source, false);
    let at = source.rfind("event On").unwrap() + "event On".len();
    let options = crate::completion(snapshot.analysis(), FileId(0), at, &|| false).unwrap();
    let item = options.iter().find(|i| i.label == "OnSignal").unwrap();
    assert_eq!(item.insert_text, "OnSignal(value, target);");
    assert!(item.detail.contains("target: Base?"));
    assert!(!options.iter().any(|i| i.label == "OnUsed"));
    let source = source.replace("event On }", " }");
    let snapshot = view(&source, false);
    let inner = source.find("event OnUsed();  }").unwrap() + "event OnUsed();  ".len();
    let options = crate::completion(snapshot.analysis(), FileId(0), inner, &|| false).unwrap();
    assert!(
        options
            .iter()
            .any(|i| i.insert_text == "event OnSignal(value, target);"),
        "{options:?}"
    );
}

#[test]
fn state_parameter_completion_uses_the_actual_slot_and_preserves_nullability() {
    let source = "script Button; export event Changed(index: Int, source: Button?);
        state Active { event Changed(_, ); }";
    let snapshot = view(source, false);
    let at = source.find(", );").unwrap() + 2;
    let items = crate::completion(snapshot.analysis(), FileId(0), at, &|| false).unwrap();
    assert!(
        items
            .iter()
            .any(|i| i.insert_text == "source" && i.detail.contains("Button?"))
    );
    assert!(items.iter().any(|i| i.insert_text == "_"));
    assert!(!items.iter().any(|i| i.insert_text == "index"));
}

const API: &str = r#"
    module Signals { pub event Joined(who: Form?, threadId: Int) = "Team_Joined"; }
    script Form { native fn RegisterForModEvent(eventName: String, callback: String); }
"#;
const REGISTER: &str = "event OnInit() { RegisterForModEvent(callback = nameof(OnJoin), eventName = Signals.Joined); }";

#[test]
fn missing_callback_actions_create_the_exact_payload_outside_a_state_and_in_the_right_script() {
    for script in [
        format!("script Listener: Form {{ {REGISTER} }}"),
        format!("script Listener: Form {{ event OnInit(); state Busy {{ {REGISTER} }} }}"),
        format!("script Listener: Form {{}}\r\nimpl Listener {{\r\n    {REGISTER}\r\n}}"),
    ] {
        let mut source = format!("{API}{script}\nscript Last {{}}");
        let snapshot = view(&source, true);
        let at = source.find("OnJoin").unwrap();
        let actions = reed_callback_actions(&snapshot, FileId(0), TextRange { start: at, end: at });
        assert_eq!(
            actions.len(),
            1,
            "{source}: {:?}",
            snapshot.analysis().diagnostics(FileId(0))
        );
        let action = &actions[0];
        assert!(
            action
                .text
                .contains("export event OnJoin(who: Form?, threadId: Int);")
        );
        source.insert_str(action.offset, &action.text);
        let edited = view(&source, true);
        assert!(
            !edited.analysis().has_errors(),
            "{source}: {:?}",
            edited.analysis().diagnostics(FileId(0))
        );
        assert_eq!(
            reed_callback_actions(&edited, FileId(0), TextRange { start: at, end: at }),
            [] as [CallbackAction; 0]
        );
    }
}

#[test]
fn bare_strings_disabled_contracts_and_other_receivers_have_no_creation_action() {
    let source = format!("{API}script Listener: Form {{ {REGISTER} }}");
    for (source, skse) in [
        (source.clone(), false),
        (source.replace("Signals.Joined", "\"Team_Joined\""), true),
        (
            source.replace("nameof(OnJoin)", "nameof(Form.OnJoin)"),
            true,
        ),
        (
            source.replace(
                "RegisterForModEvent(callback",
                "Form.RegisterForModEvent(callback",
            ),
            true,
        ),
    ] {
        let snapshot = view(&source, skse);
        let at = source.rfind("OnJoin").unwrap();
        assert!(
            reed_callback_actions(&snapshot, FileId(0), TextRange { start: at, end: at })
                .is_empty(),
            "{source}"
        );
    }
}
