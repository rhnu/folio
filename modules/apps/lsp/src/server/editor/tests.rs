use std::path::PathBuf;

use folio_build::ProjectAnalysis;
use folio_format_declarations::DeclarationBundle;
use folio_papyrus::PapyrusDialect;
use folio_project_model::{
    DeclarationLocation, DeclaredScript, LoadedDependency, LoadedRoot, SourceId,
};
use folio_project_resolve::{
    LoadedProject,
    io::{FolioHome, InputSnapshot, LoadedSourceInput, WatchPlan},
};

use super::*;
use crate::{protocol::path_to_uri, server::documents::SessionDocuments};

mod callbacks;
mod formatting;
mod language_hover;
mod lenses;
mod shared;

#[test]
fn reed_library_declarations_use_read_only_reed_documents() {
    let source = "script ObjectReference {}
        script Actor : ObjectReference {}
        script Game { global native fn GetPlayer(): Actor?; }
        script Demo { fn MatchPlayer() => CK.AsPlayer(none); }";
    let context = context_file("Demo.reed", source, None, None);
    let uri = context.project.documents.uris.keys().next().unwrap();
    let at =
        folio_ide::position(source, source.find("AsPlayer").unwrap(), context.encoding).unwrap();
    let request =
        json!({"textDocument":{"uri":uri},"position":{"line":at.line,"character":at.character}});
    let declaration = context.answer("textDocument/definition", &request).unwrap();
    assert_eq!(declaration["uri"], "folio-declaration:/demo/CK.reed");
    let document = context
        .answer(
            "folio/declarationContent",
            &json!({"uri":declaration["uri"]}),
        )
        .unwrap();
    assert_eq!(document["languageId"], "reed");
    let text = document["text"].as_str().unwrap();
    let range = crate::protocol::parse_range(&declaration["range"]).unwrap();
    let start = folio_ide::offset(text, range.start, context.encoding).unwrap();
    let end = folio_ide::offset(text, range.end, context.encoding).unwrap();
    assert_eq!(&text[start..end], "AsPlayer");
    assert!(
        context
            .answer("textDocument/prepareRename", &request)
            .is_err()
    );
    let other = context
        .answer(
            "folio/declarationContent",
            &json!({"uri":"folio-declaration:/other/CK.reed"}),
        )
        .unwrap();
    assert!(other.is_null());
}

#[test]
fn response_publication_may_reuse_the_completed_request_identity() {
    let mut items = PendingQueries::default();
    items.register("1".into(), Some("first.psc".into()));
    items.register("other".into(), None);
    assert!(items.cancel("1"));
    let pending = Mutex::new(items);
    finish_request(&pending, "1", || {
        let mut items = pending.lock().unwrap();
        assert!(!items.is_cancelled("1"));
        assert!(!items.cancel("1"));
        // A response consumer may immediately register and cancel a new request with this id.
        items.register("1".into(), Some("next.psc".into()));
        assert!(items.cancel("1"));
        Ok(())
    })
    .unwrap();
    let mut items = pending.lock().unwrap();
    assert!(items.cancel("other"));
    assert!(items.is_cancelled("1"));
    assert_eq!(items.finish("1"), Some("next.psc".into()));
}

#[test]
fn only_identical_automatic_requests_are_coalesced() {
    let first = json!({"textDocument":{"uri":"file:///Demo.psc"},
        "range":{"start":{"line":0,"character":0},"end":{"line":4,"character":0}}});
    let mut other = first.clone();
    other["range"]["end"]["line"] = json!(8);
    let hints = query_meta("demo", "1", 2, "textDocument/inlayHint", &first);
    assert!(!hints.interactive);
    assert!(hints.coalesce_key.is_some());
    assert_eq!(
        hints.coalesce_key,
        query_meta("demo", "2", 2, "textDocument/inlayHint", &first).coalesce_key
    );
    assert_ne!(
        hints.coalesce_key,
        query_meta("demo", "3", 2, "textDocument/inlayHint", &other).coalesce_key
    );
    for method in [
        "textDocument/hover",
        "textDocument/completion",
        "textDocument/signatureHelp",
    ] {
        let meta = query_meta("demo", "4", 2, method, &first);
        assert!(meta.interactive);
        assert!(meta.coalesce_key.is_none());
    }
    assert!(
        query_meta("demo", "5", 2, "codeLens/resolve", &first)
            .coalesce_key
            .is_none()
    );
    let format = query_meta("demo", "6", 2, "textDocument/formatting", &first);
    assert!(!format.interactive);
    assert!(format.coalesce_key.is_none());
}

const SOURCE: &str = "ScriptName Demo\n{Demo documentation.}\nInt Function Add(Int left, Int right = 2)\n{Adds values.}\n Return left + right\nEndFunction\nInt Function Use()\n Return Add(1)\nEndFunction\n";

fn context() -> QueryContext { context_source(SOURCE) }

fn context_source(source: &str) -> QueryContext { context_project(source, None, None) }

fn context_project(
    source: &str,
    api: Option<DeclarationBundle>,
    psc: Option<&str>,
) -> QueryContext {
    context_file("Demo.psc", source, api, psc)
}

fn context_file(
    filename: &str,
    source: &str,
    api: Option<DeclarationBundle>,
    psc: Option<&str>,
) -> QueryContext {
    context_file_with_skse(filename, source, api, psc, false)
}

fn context_file_with_skse(
    filename: &str,
    source: &str,
    api: Option<DeclarationBundle>,
    psc: Option<&str>,
    skse: bool,
) -> QueryContext {
    let mut manifest = String::from("[package]\nname='demo'\nversion='0.1.0'\n");
    if api.is_some() {
        manifest.push_str("\n[[dependencies]]\nname='api'\n");
        manifest.push_str(if psc.is_some() {
            "kind='psc'\npath='../api'\n"
        } else {
            "kind='decl'\npath='../api.json'\n"
        });
    }
    if std::path::Path::new(filename)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("reed"))
    {
        manifest.push_str("\n[experimental]\nreed=true\n");
        if skse {
            manifest.push_str("\n[languages.reed]\nskse=true\n");
        }
    }
    let manifest = folio_project_resolve::manifest::parse("folio.toml", &manifest).unwrap();
    let input = LoadedSourceInput {
        package_key: "D:/synthetic/src/folio.toml".into(),
        canonical_path: PathBuf::from("D:/synthetic/src").join(filename),
        display_path: filename.into(),
        script_candidate: "Demo".into(),
        text: Arc::from(source),
    };
    let mut loaded = LoadedProject {
        root_key: "D:/synthetic/src/folio.toml".into(),
        root: LoadedRoot {
            source_key: "D:/synthetic/src/folio.toml".into(),
            source_id: SourceId::Project,
            source_files: vec![input.source_file(manifest.compilation.dialect())],
            manifest,
        },
        source_inputs: vec![input],
        dependencies: Vec::new(),
        declaration_bundles: BTreeMap::new(),
        input_snapshots: Vec::new(),
        watch_plan: WatchPlan::default(),
        folio_home: FolioHome {
            path: PathBuf::from("D:/synthetic/home"),
        },
    };
    if let Some(bundle) = api {
        let spec = &loaded.root.manifest.dependencies[0];
        let script = &bundle.scripts[0];
        loaded.dependencies.push(LoadedDependency {
            source_key: "dependency:0".into(),
            source_id: SourceId::Dependency {
                index: 0,
                kind: spec.kind,
                path: spec.path.value.clone(),
                digest: folio_format_declarations::semantic_digest(&bundle),
            },
            kind: spec.kind,
            name: "api".into(),
            declared_path: spec.path.value.clone(),
            canonical_path: PathBuf::from("D:/synthetic/api"),
            declaration: spec.path.span.clone(),
            profile: bundle.profile.clone(),
            scripts: [DeclaredScript {
                name: script.name.clone(),
                location: DeclarationLocation {
                    carrier_path: spec.path.value.clone(),
                    script_name: script.name.clone(),
                    source_path: script.source.as_ref().map(|source| source.path.clone()),
                    line: script.source.as_ref().map(|source| source.line),
                    column: script.source.as_ref().map(|source| source.column),
                },
            }]
            .into(),
        });
        loaded
            .declaration_bundles
            .insert("dependency:0".into(), Arc::new(bundle));
    }
    if let Some(psc) = psc {
        loaded.input_snapshots.push(InputSnapshot::File {
            path: PathBuf::from("D:/synthetic/api/External.psc"),
            bytes: Arc::from(psc.as_bytes()),
        });
    }
    let snapshot = ProjectAnalysis::new()
        .sync_project(&loaded.resolve().unwrap())
        .unwrap();
    let project = EditorProject::new(&snapshot, None);
    let path = project.documents.paths.keys().next().unwrap().clone();
    QueryContext {
        project_id: "demo".into(),
        project,
        opened: OpenUris::default(),
        versions: BTreeMap::from([(path, 7)]),
        encoding: PositionEncoding::Utf16,
        generation: 4,
        settings: settings::EditorSettings::default(),
        markdown: true,
        commands: true,
        virtual_documents: true,
        completions: CompletionCache::default(),
    }
}

fn query(context: &QueryContext, byte: usize) -> Value {
    let position = folio_ide::position(SOURCE, byte, context.encoding).unwrap();
    json!({"textDocument":{"uri":context.project.documents.uris.keys().next().unwrap()},
        "position":{"line":position.line,"character":position.character}})
}

#[test]
fn opened_alias_owns_navigation_and_versioned_workspace_edits() {
    let mut context = context();
    let path = context
        .project
        .documents
        .paths
        .keys()
        .next()
        .unwrap()
        .clone();
    let uri = "file:///D:/link/My%20Demo.psc";
    let mut documents = SessionDocuments::default();
    documents
        .open(uri, 7, Arc::from(SOURCE), |_| Some(path))
        .unwrap();
    context.opened = documents.opened;
    let mut params = query(&context, SOURCE.rfind("left +").unwrap());
    params["textDocument"]["uri"] = json!(uri);
    let location = context.answer("textDocument/definition", &params).unwrap();
    assert_eq!(location["uri"], uri);
    params["newName"] = json!("first");
    let result = context.answer("textDocument/rename", &params).unwrap();
    assert_eq!(
        result["documentChanges"][0]["textDocument"],
        json!({"uri":uri,"version":7})
    );
}

#[test]
fn reopened_disk_path_does_not_capture_an_existing_dependency_buffer() {
    let source = "ScriptName External\nFunction Run() Native\n";
    let mut context = language_hover::dependency(source);
    let uri = context
        .project
        .documents
        .uris
        .keys()
        .next()
        .unwrap()
        .clone();
    let path = context
        .project
        .documents
        .external_paths
        .keys()
        .next()
        .unwrap()
        .clone();
    let mut documents = SessionDocuments::default();
    documents
        .open(&uri, 7, Arc::from(source), |_| Some(path))
        .unwrap();
    context.opened = documents.opened;
    assert_eq!(context.file(&uri), None);
    assert_eq!(context.document_source(&uri).unwrap().body.text(), source);
    let view = &context.project.view;
    let file = view.analysis().file_ids().next().unwrap();
    let outline = view.outline(file).unwrap();
    let symbols = outline.search("demo").collect::<Vec<_>>();
    assert_eq!(symbols.len(), 1);
    assert!(
        context
            .source_location(SourceSpan {
                file,
                range: symbols[0].range
            })
            .is_none()
    );
}

#[test]
fn unsupported_documents_return_protocol_appropriate_empty_results() {
    assert_eq!(
        empty_answer("textDocument/semanticTokens/full"),
        json!({"data":[]})
    );
    assert_eq!(empty_answer("textDocument/codeLens"), json!([]));
    assert_eq!(empty_answer("textDocument/signatureHelp"), Value::Null);
}

#[test]
fn completion_resolution_preserves_the_candidate_and_adds_selected_documentation() {
    let context = context();
    let result = context
        .answer(
            "textDocument/completion",
            &query(&context, SOURCE.rfind("Add(1)").unwrap()),
        )
        .unwrap();
    let item = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["label"] == "Add")
        .unwrap();
    assert!(item.get("documentation").is_none());
    assert_eq!(item["data"]["project"], context.project_id);
    let mut other = item.clone();
    other["data"]["project"] = json!("other");
    assert_eq!(
        context
            .answer("completionItem/resolve", &other)
            .unwrap_err()
            .0,
        -32801
    );
    let resolved = context.answer("completionItem/resolve", item).unwrap();
    assert_eq!(resolved["textEdit"], item["textEdit"]);
    assert!(
        resolved["detail"]
            .as_str()
            .unwrap()
            .contains("Int Function Add")
    );
    assert!(
        resolved["documentation"]["value"]
            .as_str()
            .unwrap()
            .contains("Adds values.")
    );
    assert!(
        !resolved["documentation"]["value"]
            .as_str()
            .unwrap()
            .contains("Int Function Add")
    );
    context.completions.clear();
    assert_eq!(
        context
            .answer("completionItem/resolve", item)
            .unwrap_err()
            .0,
        -32801
    );
}

#[test]
fn hover_has_owner_complete_declaration_documentation_and_navigation() {
    let context = context();
    let result = context
        .answer(
            "textDocument/hover",
            &query(&context, SOURCE.rfind("Add(1)").unwrap()),
        )
        .unwrap();
    let text = result["contents"]["value"].as_str().unwrap();
    let link = text.split_once("command:folio.showReferences?").unwrap().1;
    let encoded = link.split_once(')').unwrap().0;
    let args: Value =
        serde_json::from_str(&crate::protocol::percent_decode(encoded).unwrap()).unwrap();
    let anchor = query(&context, SOURCE.rfind("Add(1)").unwrap());
    assert_eq!(
        args,
        json!([
            anchor["textDocument"]["uri"],
            anchor["position"],
            context.project_id,
            context.generation
        ])
    );
    let mut sections = text.split("\n\n---\n\n");
    let header = sections.next().unwrap();
    assert!(header.starts_with("Demo\n"));
    assert!(text.contains("demo 0.1.0"));
    assert!(text.contains("Demo.psc"));
    assert!(header.contains("Int Function Add(Int left, Int right = 2)"));
    assert!(sections.next().unwrap().contains("Adds values."));
    assert!(
        sections
            .next()
            .unwrap()
            .contains("command:folio.openLocation?")
    );
    let mut context = context;
    context.settings.hover.documentation = false;
    let result = context
        .answer(
            "textDocument/hover",
            &query(&context, SOURCE.rfind("Add(1)").unwrap()),
        )
        .unwrap();
    assert!(
        !result["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("Adds values.")
    );
    context.settings.hover.details = false;
    let result = context
        .answer(
            "textDocument/hover",
            &query(&context, SOURCE.rfind("Add(1)").unwrap()),
        )
        .unwrap();
    assert!(
        !result["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("command:")
    );
}

#[test]
fn virtual_unknown_callable_navigation_uses_exact_generated_member_position() {
    let bundle=serde_json::from_value(json!({
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},
        "scripts":[{"name":"External","documentation":"External API.","members":[{
            "name":"Run","documentation":"Runs a value.","kind":"unknown-callable","return_type":"Int",
            "parameters":[{"name":"value","ty":"Int","default":{"kind":"unknown"}}]
        }]}]
    })).unwrap();
    let context = context_project(SOURCE, Some(bundle), None);
    let other = Symbol::Member {
        namespace: folio_hir::MemberNamespace::Property,
        script: "External".into(),
        name: "Run".into(),
    };
    assert!(context.declaration_location(&other).is_none());
    let symbol = Symbol::Member {
        namespace: folio_hir::MemberNamespace::Callable,
        script: "External".into(),
        name: "Run".into(),
    };
    let location = context.declaration_location(&symbol).unwrap();
    assert_eq!(location["uri"], "folio-declaration:/demo/External.psc");
    let params =
        json!({"textDocument":{"uri":location["uri"]},"position":location["range"]["start"]});
    let document = context
        .answer("folio/declarationContent", &json!({"uri":location["uri"]}))
        .unwrap();
    let text = document["text"].as_str().unwrap();
    let range = crate::protocol::parse_range(&location["range"]).unwrap();
    let start = folio_ide::offset(text, range.start, context.encoding).unwrap();
    let end = folio_ide::offset(text, range.end, context.encoding).unwrap();
    assert_eq!(&text[start..end], "Run");
    let result = context.answer("textDocument/hover", &params).unwrap();
    let hover = result["contents"]["value"].as_str().unwrap();
    assert!(hover.contains("Callable Run(Int value = ?)"));
    assert!(hover.contains("Runs a value."));
    assert!(hover.contains("Defaults not recoverable from PEX"));
    assert!(!hover.contains("Function Run"));
}

#[test]
fn reference_lens_resolves_to_the_real_call() {
    let context = context();
    let uri = context.project.documents.uris.keys().next().unwrap();
    let lenses = context
        .answer(
            "textDocument/codeLens",
            &json!({"textDocument":{"uri":uri}}),
        )
        .unwrap();
    let target = lenses
        .as_array()
        .unwrap()
        .iter()
        .find(|lens| lens["data"]["kind"] == "references" && lens["range"]["start"]["line"] == 2)
        .unwrap();
    let result = context.answer("codeLens/resolve", target).unwrap();
    assert_eq!(result["command"]["title"], "1 project reference");
    let args = &result["command"]["arguments"];
    assert_eq!(
        *args,
        json!([
            uri,
            target["range"]["start"],
            context.project_id,
            context.generation
        ])
    );
    let references = context.answer("textDocument/references", &json!({
        "textDocument":{"uri":args[0]},"position":args[1],"context":{"includeDeclaration":false},
        "folioProject":args[2],"folioGeneration":args[3]
    })).unwrap();
    let locations = references.as_array().unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(
        locations[0]["range"]["start"],
        json!({"line":7,"character":8})
    );
    let mut stale = target.clone();
    stale["data"]["project"] = json!("other");
    assert_eq!(
        context.answer("codeLens/resolve", &stale).unwrap_err().0,
        -32801
    );
    stale["data"]["project"] = json!(context.project_id);
    stale["data"]["generation"] = json!(3);
    assert_eq!(
        context.answer("codeLens/resolve", &stale).unwrap_err().0,
        -32801
    );
}

#[test]
fn implementation_lenses_apply_to_scripts_and_instance_callables() {
    let source = "script Demo {
        property Amount: Int;
        global fn Utility();
        fn Test() { Utility(); Amount = 1; }
        pub fn Run();
    }
    script Child: Demo { override fn Run(); }";
    let context = context_file("Demo.reed", source, None, None);
    let uri = context.project.documents.uris.keys().next().unwrap();
    let lenses = context
        .answer(
            "textDocument/codeLens",
            &json!({"textDocument":{"uri":uri}}),
        )
        .unwrap();
    let hierarchy_lines = lenses
        .as_array()
        .unwrap()
        .iter()
        .filter(|lens| lens["data"]["kind"] == "implementations")
        .map(|lens| lens["range"]["start"]["line"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(hierarchy_lines, vec![0, 4]);
    for line in [1, 2] {
        assert!(lenses.as_array().unwrap().iter().any(|lens| {
            lens["data"]["kind"] == "references" && lens["range"]["start"]["line"] == line
        }));
    }
}

#[test]
fn rename_returns_versioned_edits_for_declaration_and_use() {
    let context = context();
    let mut params = query(&context, SOURCE.find("left,").unwrap());
    params["newName"] = json!("first");
    let result = context.answer("textDocument/rename", &params).unwrap();
    let documents = result["documentChanges"].as_array().unwrap();
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["textDocument"]["version"], 7);
    let edits = documents[0]["edits"].as_array().unwrap();
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|edit| edit["newText"] == "first"));
    assert!(
        edits
            .iter()
            .any(|edit| edit["range"]["start"] == json!({"line":2,"character":21}))
    );
    assert!(
        edits
            .iter()
            .any(|edit| edit["range"]["start"] == json!({"line":4,"character":8}))
    );
}

#[test]
fn inferred_and_parameter_hints_switch_independently() {
    let source =
        "script Demo; fn Next(value: Int) => value + 1; fn Run() { let result = Next(2); }";
    let mut context = context_file("Demo.reed", source, None, None);
    let uri = context
        .project
        .documents
        .uris
        .keys()
        .next()
        .unwrap()
        .clone();
    let params = json!({"textDocument":{"uri":uri},"range":{"start":{"line":0,"character":0},"end":{"line":0,"character":source.len()}}});
    for (types, names, expected) in [
        (true, true, vec![1, 1, 2]),
        (false, true, vec![2]),
        (true, false, vec![1, 1]),
        (false, false, vec![]),
    ] {
        context.settings.inferred_types = types;
        context.settings.parameter_names = names;
        let result = context.answer("textDocument/inlayHint", &params).unwrap();
        let kinds = result
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["kind"].as_u64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(kinds, expected);
    }
}
