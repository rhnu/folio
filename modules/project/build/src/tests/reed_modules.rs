use folio_project_model::{DependencyKind, LoadedDependency, SourceId};
use folio_project_resolve::io::{LoadError, LoadedSourceInput};

use super::{Arc, BTreeMap, Path, PathBuf, ProjectAnalysis, ResolvedProject, reed_inputs};
use crate::fingerprint::command_fingerprint;

const CLIENT: &str = "script Client; import Rules.Bonus; export global fn Cost(): Int => Bonus(2);";
const MODULE: &str = "module Rules; pub inline fn Bonus(amount: Int): Int => amount + 1;";
const PATH: &str = "C:/Shared/Rules.reed";

fn shared(text: &str) -> Result<ResolvedProject, LoadError> {
    let mut loaded = reed_inputs(&[("Client", CLIENT)]);
    let manifest = folio_project_resolve::manifest::parse(
        "folio.toml",
        r#"
        [package]
        name = "app"
        version = "1"
        [paths]
        source = "src"
        [experimental]
        reed = true
        [[dependencies]]
        name = "Shared"
        kind = "reed"
        path = "../Shared"
    "#,
    )
    .unwrap();
    let spec = &manifest.dependencies[0];
    loaded.dependencies.push(LoadedDependency {
        source_key: "shared".into(),
        source_id: SourceId::Dependency {
            index: 0,
            kind: DependencyKind::Reed,
            path: spec.path.value.clone(),
            digest: "disk".into(),
        },
        kind: DependencyKind::Reed,
        name: spec.name.value.clone(),
        declared_path: spec.path.value.clone(),
        canonical_path: PathBuf::from("C:/Shared"),
        declaration: spec.path.span.clone(),
        profile: manifest.compilation.dialect().declaration_profile().into(),
        scripts: Arc::from([]),
    });
    let source = LoadedSourceInput {
        package_key: "shared".into(),
        canonical_path: PathBuf::from(PATH),
        display_path: "../Shared/Rules.reed".into(),
        script_candidate: "Rules".into(),
        text: Arc::from(text),
    };
    loaded
        .root
        .source_files
        .push(source.source_file(manifest.compilation.dialect()));
    loaded.root.manifest = manifest;
    loaded.source_inputs.push(source);
    loaded.resolve()
}

#[test]
fn reed_library_dependency_edits_rebind_callers_and_restore_the_original_selection() {
    let project = shared(MODULE).unwrap();
    let metadata = project.metadata();
    assert_eq!(
        metadata.external_requirements,
        [] as [folio_project_model::ExternalRequirement; 0]
    );
    assert_eq!(project.root_scripts().count(), 2); // Client and the fixture's Legacy script
    let library = metadata
        .packages
        .iter()
        .find(|p| p.id.name == "Shared")
        .unwrap();
    assert_eq!(library.source_files, ["../Shared/Rules.reed"]);
    let mut host = ProjectAnalysis::new();
    let initial = host.sync_project(&project).unwrap();
    let view = initial.view();
    assert_eq!(view.diagnostics(), [] as [folio_diagnostics::Diagnostic; 0]);
    let client = view
        .file_for(
            &project.loaded().root_key,
            Path::new("C:/workspace/src/Client.reed"),
        )
        .unwrap();
    let helper = view.file_for("shared", Path::new(PATH)).unwrap();
    let at = CLIENT.rfind("Bonus").unwrap();
    assert_eq!(view.analysis.definition(client, at).unwrap().file, helper);
    assert!(view.analysis.script("Rules").is_none());

    let edit = |text: &str| {
        project
            .with_overlays(BTreeMap::from([(PATH.into(), Arc::from(text))]))
            .unwrap()
    };
    let changed = edit(&MODULE.replace("+ 1", "+ 3"));
    let key = |project| command_fingerprint(project, "compiler", &[]);
    assert_ne!(key(&project), key(&changed));
    assert_ne!(
        project.metadata().dependencies,
        changed.metadata().dependencies
    );
    let renamed = edit(&MODULE.replace("Bonus", "Price"));
    let broken = host.sync_project(&renamed).unwrap();
    assert!(
        broken
            .view()
            .diagnostics()
            .iter()
            .any(|issue| issue.code == "reed.unknown-import")
    );
    let restored = renamed.with_overlays(BTreeMap::new()).unwrap();
    assert_eq!(key(&project), key(&restored));
    assert_eq!(
        host.sync_project(&restored).unwrap().view().diagnostics(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn reed_library_new_buffers_stay_in_the_dependency_and_close_cleanly() {
    let project = shared(MODULE).unwrap();
    let path = PathBuf::from("C:/Shared/Nested/Rates.reed");
    let buffers = |text: &str| BTreeMap::from([(path.clone(), Arc::from(text))]);
    let extra = project
        .with_overlays(buffers("module Rates; pub const Base = 7;"))
        .unwrap();
    let mut host = ProjectAnalysis::new();
    let view = host.sync_project(&extra).unwrap();
    assert!(view.view().file_for("shared", &path).is_some());
    assert!(extra.with_overlays(buffers("script Unexpected;")).is_err());
    let closed = extra.with_overlays(BTreeMap::new()).unwrap();
    assert_eq!(closed.metadata(), project.metadata());
    assert!(closed.reed_source(&path).is_none());
}

#[test]
fn reed_library_dependency_rejects_primary_scripts_and_implementations_on_disk_and_in_buffers() {
    let project = shared(MODULE).unwrap();
    for source in [
        "script Intruder;",
        "impl Client { pub fn Changed(): Int => 5; }",
    ] {
        for result in [
            shared(source),
            project.with_overlays(BTreeMap::from([(PATH.into(), Arc::from(source))])),
        ] {
            let Err(LoadError::Resolve(error)) = result else {
                panic!("expected a module-only error")
            };
            assert!(matches!(
                error.kind,
                folio_project_resolve::graph::ResolveErrorKind::ModuleSourceRequired(_)
            ));
            assert_eq!(
                error.location.as_ref().unwrap().source,
                "../Shared/Rules.reed"
            );
        }
    }
}
