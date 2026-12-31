use folio_declaration_tools::{GenerationOptions, SourceInput, generate};

use super::*;

fn params(context: &QueryContext, uri: &str, text: &str, needle: &str) -> Value {
    let byte = text
        .to_ascii_lowercase()
        .find(&needle.to_ascii_lowercase())
        .unwrap_or_else(|| panic!("missing {needle} in {text}"));
    let position = folio_ide::position(text, byte, context.encoding).unwrap();
    json!({"textDocument":{"uri":uri}, "position":{"line":position.line,"character":position.character}})
}

fn value(context: &QueryContext, uri: &str, text: &str, needle: &str) -> Value {
    context
        .answer("textDocument/hover", &params(context, uri, text, needle))
        .unwrap()
}

pub(super) fn dependency(source: &str) -> QueryContext {
    let bundle = generate(
        GenerationOptions {
            source: "synthetic API",
            dialect: PapyrusDialect::Skyrim,
        },
        &[SourceInput {
            path: "External.psc",
            text: source,
        }],
    )
    .unwrap();
    context_project(SOURCE, Some(bundle), Some(source))
}

#[test]
fn language_help_renders_examples_references_and_exact_encoded_ranges() {
    let source = "ScriptName Demo\r\nFunction Run()\r\n String label = \"雪🦊\"\r\n If True\r\n EndIf\r\nEndFunction\r\n";
    let mut context = context_source(source);
    let uri = context
        .project
        .documents
        .uris
        .keys()
        .next()
        .unwrap()
        .clone();
    let result = value(&context, &uri, source, "If True");
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.starts_with("Skyrim Papyrus\n\n~~~papyrus\nIf\n~~~"));
    assert!(hover.contains("~~~papyrus\nIf count > 0"));
    assert!(hover.contains(
        "[Creation Kit reference (Skyrim)](https://ck.uesp.net/wiki/Statement_Reference)"
    ));
    assert_eq!(
        result["range"],
        json!({"start":{"line":3,"character":1},"end":{"line":3,"character":3}})
    );
    for (encoding, end) in [(PositionEncoding::Utf16, 21), (PositionEncoding::Utf8, 25)] {
        context.encoding = encoding;
        let result = value(&context, &uri, source, "\"雪");
        assert_eq!(result["range"]["start"]["character"], 16);
        assert_eq!(result["range"]["end"]["character"], end);
    }
}

#[test]
fn documentation_and_details_settings_apply_independently_and_plaintext_has_urls() {
    let source = "ScriptName Demo\nInt Property Count = 42 Auto\n";
    let mut context = context_source(source);
    let uri = context
        .project
        .documents
        .uris
        .keys()
        .next()
        .unwrap()
        .clone();
    context.settings.hover.details = false;
    let result = value(&context, &uri, source, "Int");
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.contains("32-bit"));
    assert!(hover.contains("Creation Kit reference"));
    assert!(!hover.contains("Skyrim Papyrus"));
    context.settings.hover.details = true;
    context.settings.hover.documentation = false;
    let result = value(&context, &uri, source, "42");
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.contains("Value of literal: 42"));
    assert!(!hover.contains("32-bit"));
    assert!(!hover.contains("Creation Kit reference"));
    context.settings.hover.documentation = true;
    context.markdown = false;
    let result = value(&context, &uri, source, "Auto");
    assert_eq!(result["contents"]["kind"], "plaintext");
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.contains("Int Property Count = 0 Auto"));
    assert!(
        hover.contains(
            "Creation Kit reference (Skyrim): https://ck.uesp.net/wiki/Property_Reference"
        )
    );
    assert!(!hover.contains("~~~"));
}

#[test]
fn string_values_cannot_inject_trusted_markdown_actions() {
    let source = "ScriptName Demo\nString Property Text = \"[run](command:evil) <img>\" Auto\n";
    let context = context_source(source);
    let uri = context.project.documents.uris.keys().next().unwrap();
    let result = value(&context, uri, source, "\"[run]");
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.contains(r"\[run\]\(command:evil\)"));
    assert!(hover.contains("&lt;img&gt;"));
    assert!(!hover.contains("[run](command:evil)"));
    assert!(hover.contains("[Creation Kit reference (Skyrim)]("));
}

#[test]
fn selected_psc_and_virtual_declarations_share_language_help_and_preserve_member_docs() {
    let source = "ScriptName External\nInt Property Count = 42 Auto\n{Counter documentation.}\nString Function Run(String label = \"hello\") Native\n";
    let mut context = dependency(source);
    let psc_uri = path_to_uri(&PathBuf::from("D:/synthetic/api/External.psc"));
    let virtual_uri = presentation::virtual_uri(&context.project_id, "External");
    let generated = context.generated_source("External").unwrap().into_text();
    for (uri, text) in [(&psc_uri, source), (&virtual_uri, generated.as_str())] {
        for needle in ["ScriptName", "Int", "42", "Auto", "Native"] {
            let result = value(&context, uri, text, needle);
            assert_ne!(result, Value::Null, "{uri}: {needle}");
            let hover = result["contents"]["value"].as_str().unwrap();
            assert!(
                hover.contains("Creation Kit reference (Skyrim)"),
                "{needle}: {hover}"
            );
            assert!(!hover.contains("command:"));
        }
        let result = value(&context, uri, text, "Count");
        let hover = result["contents"]["value"].as_str().unwrap();
        assert!(hover.contains("Counter documentation."));
        assert!(!hover.contains("Creation Kit reference"));
    }
    let changed = source.replace("42", "7");
    let revision = context
        .project
        .resolved
        .with_overlays(BTreeMap::from([(
            PathBuf::from("D:/synthetic/api/External.psc"),
            Arc::from(changed.as_str()),
        )]))
        .unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&revision).unwrap();
    context.project = EditorProject::new(&snapshot, Some(&context.project));
    let result = value(&context, &psc_uri, &changed, "7");
    assert!(
        result["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("Value of literal: 7")
    );
}

#[test]
fn dependency_hover_preserves_encoded_literal_ranges_and_prefixed_declarations() {
    let source = "ScriptName External\r\nString Property Text = \"雪🦊\" Auto\r\nInt Property Count = -42 Auto\r\n";
    let mut context = dependency(source);
    let psc_uri = path_to_uri(&PathBuf::from("D:/synthetic/api/External.psc"));
    let virtual_uri = presentation::virtual_uri(&context.project_id, "External");
    let generated = context.generated_source("External").unwrap().into_text();
    for (uri, text) in [(&psc_uri, source), (&virtual_uri, generated.as_str())] {
        let line = text.lines().position(|line| line.contains("雪🦊")).unwrap();
        for (encoding, width) in [(PositionEncoding::Utf16, 5), (PositionEncoding::Utf8, 9)] {
            context.encoding = encoding;
            let hover = value(&context, uri, text, "雪");
            assert_eq!(
                hover["range"],
                json!({
                    "start":{"line":line,"character":23},
                    "end":{"line":line,"character":23 + width},
                })
            );
        }
        let member = value(&context, uri, text, "Count");
        let declaration_line = text
            .lines()
            .position(|line| line.contains("Count"))
            .unwrap();
        assert_eq!(
            member["range"],
            json!({
                "start":{"line":declaration_line,"character":13},
                "end":{"line":declaration_line,"character":18},
            })
        );
        let literal = value(&context, uri, text, "42");
        assert_eq!(
            literal["range"],
            json!({
                "start":{"line":declaration_line,"character":21},
                "end":{"line":declaration_line,"character":24},
            })
        );
    }
}

#[test]
fn virtual_header_does_not_shift_columns_or_resolve_into_the_body() {
    let context = dependency("ScriptName External\nInt Property Count Auto\n");
    let mut source = context.generated_source("External").unwrap();
    source.header = "; 来源 🦊\r\n\r\n".into();
    let symbol = Symbol::Script("External".into());
    for encoding in [PositionEncoding::Utf16, PositionEncoding::Utf8] {
        let range = source.declaration_range(&symbol, encoding).unwrap();
        assert_eq!(
            range.start,
            folio_ide::Position {
                line: 2,
                character: 11
            }
        );
        let byte = source.offset(range.start, encoding).unwrap();
        assert_eq!(source.body.symbol_at(byte).as_ref(), Some(&symbol));
        assert_eq!(
            source.offset(
                folio_ide::Position {
                    line: 0,
                    character: 2
                },
                encoding
            ),
            None
        );
    }
}

#[test]
fn unsupported_document_and_comment_locations_have_no_hover() {
    let context = context();
    let result = context.answer("textDocument/hover", &json!({"textDocument":{"uri":"folio-declaration:/demo/Missing.psc"},"position":{"line":0,"character":0}})).unwrap();
    assert_eq!(result, Value::Null);
    let source = "ScriptName Demo\nFunction Run()\n ; If Int\n Int value = 2 + 3\nEndFunction\n";
    let context = context_source(source);
    let uri = context.project.documents.uris.keys().next().unwrap();
    assert_eq!(value(&context, uri, source, "If Int"), Value::Null);
    assert_eq!(value(&context, uri, source, " +"), Value::Null);
}
