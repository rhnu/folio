use folio_project_model::DependencyKind;

use super::*;

#[test]
fn a_consumer_can_navigate_to_a_shared_module_but_cannot_rename_its_members() {
    let client = "script Demo; fn Cost(): Int => Rules.Bonus(1);";
    let mut ctx = context_file("Demo.reed", client, None, None);
    let mut project = ctx.project.resolved.loaded().clone();
    project.root.manifest = folio_project_resolve::manifest::parse(
        "folio.toml",
        "[package]\nname='demo'\nversion='0.1.0'\n[experimental]\nreed=true\n\
         [[dependencies]]\nname='rules'\nkind='reed'\npath='../Rules.reed'",
    )
    .unwrap();
    let spec = &project.root.manifest.dependencies[0];
    let input = LoadedSourceInput {
        package_key: "rules".into(),
        canonical_path: "D:/synthetic/Rules.reed".into(),
        display_path: spec.path.value.clone(),
        script_candidate: "Rules".into(),
        text: "module Rules; pub fn Bonus(amount: Int): Int => amount + 1;".into(),
    };
    let uri = path_to_uri(&input.canonical_path);
    let dialect = project.root.manifest.compilation.dialect();
    project.dependencies.push(LoadedDependency {
        source_key: input.package_key.clone(),
        source_id: SourceId::Dependency {
            index: 0,
            kind: DependencyKind::Reed,
            path: spec.path.value.clone(),
            digest: "disk".into(),
        },
        kind: DependencyKind::Reed,
        name: spec.name.value.clone(),
        declared_path: spec.path.value.clone(),
        canonical_path: input.canonical_path.clone(),
        declaration: spec.path.span.clone(),
        profile: dialect.declaration_profile().into(),
        scripts: Arc::from([]),
    });
    project.root.source_files.push(input.source_file(dialect));
    project.source_inputs.push(input);
    let snapshot = ProjectAnalysis::new()
        .sync_project(&project.resolve().unwrap())
        .unwrap();
    ctx.project = EditorProject::new(&snapshot, None);
    let params = json!({
        "textDocument":{"uri":path_to_uri(&PathBuf::from("D:/synthetic/src/Demo.reed"))},
        "position":{"line":0,"character":client.find("Bonus").unwrap()},
        "newName":"Extra"
    });
    let target = ctx.answer("textDocument/definition", &params).unwrap();
    assert_eq!(target["uri"], uri);
    for method in ["textDocument/prepareRename", "textDocument/rename"] {
        let (_, reason) = ctx.answer(method, &params).unwrap_err();
        assert!(reason.contains("consumers"), "{reason}");
    }
}
