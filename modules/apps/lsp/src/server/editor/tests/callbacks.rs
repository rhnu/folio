use super::*;

#[test]
fn missing_event_quick_fix_returns_a_versioned_edit_in_client_coordinates() {
    let source = r#"module Events { pub event Signal(id: Int) = "Signal"; }
script Form { native fn RegisterForModEvent(name: String, callback: String); }
script Demo: Form {
    event OnInit() { /* 信号 */ RegisterForModEvent(Events.Signal, nameof(OnSignal)); }
}"#;
    let context = context_file_with_skse("Demo.reed", source, None, None, true);
    let uri = context.project.documents.uris.keys().next().unwrap();
    let offset = source.find("OnSignal").unwrap();
    let position = folio_ide::position(source, offset, context.encoding).unwrap();
    let p = json!({"line":position.line, "character":position.character});
    let mut params = json!({"textDocument":{"uri":uri},"range":{"start":p,"end":p},"context":{"only":["quickfix"]}});
    let answer = context.answer("textDocument/codeAction", &params).unwrap();
    let change = &answer[0]["edit"]["documentChanges"][0];
    assert_eq!(change["textDocument"], json!({"uri":uri,"version":7}));
    let edit = &change["edits"][0];
    assert_eq!(edit["range"]["start"], json!({"line":4,"character":0}));
    assert_eq!(
        edit["newText"].as_str().unwrap().trim(),
        "export event OnSignal(id: Int);"
    );
    params["context"]["only"] = json!(["refactor"]);
    assert_eq!(
        context.answer("textDocument/codeAction", &params).unwrap(),
        json!([])
    );
}
