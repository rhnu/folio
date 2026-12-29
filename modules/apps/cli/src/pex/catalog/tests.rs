use std::sync::Arc;

use folio_project_model::{LoadedRoot, SourceId};
use folio_project_resolve::{
    LoadedProject,
    io::{FolioHome, WatchPlan},
    manifest,
};

use super::*;

fn project(implementation: &str) -> ResolvedProject {
    let manifest = manifest::parse(
        "folio.toml",
        r#"
        [package]
        name = "example"
        version = "1"
        [languages.papyrus]
        dialect = "skyrim"
        extensions = ["psc"]
        [build]
        target = "skyrim-se"
        profile = "dev"
        emit = ["pex"]
        [experimental]
        folio = true
    "#,
    )
    .unwrap();
    let key = "D:/example/folio.toml".to_owned();
    let project = LoadedProject {
        root_key: key.clone(),
        root: LoadedRoot {
            source_key: key,
            source_id: SourceId::Project,
            manifest,
            source_files: Vec::new(),
        },
        dependencies: Vec::new(),
        source_inputs: Vec::new(),
        declaration_bundles: BTreeMap::new(),
        input_snapshots: Vec::new(),
        watch_plan: WatchPlan::default(),
        folio_home: FolioHome {
            path: "D:/home".into(),
        },
    }
    .resolve()
    .unwrap();
    let root = Path::new("D:/example/Source/Scripts");
    project
        .with_overlays(BTreeMap::from([
            (root.join("Quest.psc"), Arc::from("ScriptName Quest\n")),
            (
                root.join("Bundle.folio"),
                Arc::from("script Menu : Quest {} script Listener {}"),
            ),
            (root.join("Code.folio"), Arc::from(implementation)),
        ]))
        .unwrap()
}

#[test]
fn project_context_includes_only_the_papyrus_view_of_each_folio_script() {
    let project = project("impl Menu; export fn Open() {} pub fn Toggle() {} fn Close() {}");
    let mut catalog = Catalog::default();
    catalog.project_inputs(&project).unwrap();
    assert_eq!(catalog.scripts.len(), 3);
    let (origin, menu) = catalog
        .scripts
        .iter()
        .find(|(_, script)| script.name == "Menu")
        .unwrap();
    assert_eq!(origin, "Source/Scripts/Bundle.folio");
    assert_eq!(menu.parent.as_deref(), Some("Quest"));
    assert_eq!(menu.members.len(), 1);
    assert_eq!(menu.members[0].name, "Open");
    assert!(
        catalog
            .scripts
            .iter()
            .any(|(_, script)| script.name == "Quest")
    );
    assert!(
        catalog
            .scripts
            .iter()
            .any(|(_, script)| script.name == "Listener")
    );
}

#[test]
fn invalid_folio_declarations_cannot_supply_a_partial_catalog() {
    let mut catalog = Catalog::default();
    let invalid = project("impl Missing; export fn Open() {}");
    assert!(catalog.project_inputs(&invalid).is_err());
}
