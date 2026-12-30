use super::*;

fn lenses(context: &QueryContext) -> Vec<Value> {
    let uri = context.project.documents.uris.keys().next().unwrap();
    let result = context
        .answer(
            "textDocument/codeLens",
            &json!({"textDocument":{"uri":uri}}),
        )
        .unwrap();
    result
        .as_array()
        .unwrap()
        .iter()
        .map(|lens| context.answer("codeLens/resolve", lens).unwrap())
        .collect()
}

fn hover(context: &QueryContext, text: &str, needle: &str) -> String {
    let uri = context.project.documents.uris.keys().next().unwrap();
    let at = folio_ide::position(text, text.find(needle).unwrap() + 1, context.encoding).unwrap();
    let params =
        json!({"textDocument":{"uri":uri},"position":{"line":at.line,"character":at.character}});
    context.answer("textDocument/hover", &params).unwrap()["contents"]["value"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn papyrus_hides_empty_counts_and_links_only_instance_methods_to_implementations() {
    let source =
        "ScriptName Demo\nFunction Utility() Global\nEndFunction\nFunction Run()\nEndFunction\n";
    let context = context_source(source);
    let items = lenses(&context);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["data"]["kind"], "source");
    assert_eq!(items[0]["command"]["command"], "");
    let utility = hover(&context, source, "Utility");
    assert!(!utility.contains("Go to declaration"));
    assert!(!utility.contains("folio.showImplementations"));
    assert!(utility.contains("Owning script"));
    assert!(hover(&context, source, "Run").contains("folio.showImplementations"));
}

#[test]
fn reed_lenses_include_compile_time_declarations_and_link_impl_to_its_script() {
    let source = r#"script Form {}
        script Game { export global native fn GetFormFromFile(id: Int, plugin: String): Form?; }
        script Demo {
            enum Mode: Int { Idle = 0, Run = 1 }
            flags Tags: Int { Read = 1, Write = 2 }
            form Shield: Form = "Test.esp" @ 0x801;
        }
        impl Demo {
            global fn Read(): Form? {
                let mode = Mode.Idle;
                let tag = Tags.Read;
                Shield
            }
        }"#;
    let context = context_file("Demo.reed", source, None, None);
    let items = lenses(&context);
    let references = items
        .iter()
        .filter(|item| item["data"]["kind"] == "references")
        .map(|item| {
            let range = crate::protocol::parse_range(&item["range"]).unwrap();
            let start = folio_ide::offset(source, range.start, context.encoding).unwrap();
            let end = folio_ide::offset(source, range.end, context.encoding).unwrap();
            &source[start..end]
        })
        .collect::<Vec<_>>();
    for name in ["Mode", "Idle", "Tags", "Read", "Shield"] {
        assert!(references.contains(&name), "{references:?}");
    }
    assert!(!references.contains(&"Write"));
    let header = items
        .iter()
        .find(|item| item["range"]["start"]["line"] == 7)
        .unwrap();
    assert_eq!(header["command"]["command"], "folio.openLocation");
    assert_eq!(header["command"]["arguments"][1]["start"]["line"], 2);
    assert!(hover(&context, source, "Idle =").contains("Owning script"));
    assert!(!hover(&context, source, "Read()").contains("folio.showImplementations"));
}
