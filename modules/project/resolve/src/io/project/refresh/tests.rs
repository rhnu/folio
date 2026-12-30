use folio_project_model::SourceFile;

use super::*;
use crate::io::project::{LoadedSourceInput, tests::project};

fn disk_source() -> (ResolvedProject, PathBuf) {
    let mut loaded = project();
    let source = "Source/Scripts/Main.psc";
    let path = PathBuf::from("D:/workspace").join(source);
    let text = "ScriptName Main\n";
    loaded
        .root
        .source_files
        .push(SourceFile::papyrus(source, "Main"));
    loaded.source_inputs.push(LoadedSourceInput {
        package_key: loaded.root_key.clone(),
        display_path: source.into(),
        canonical_path: path.clone(),
        text: Arc::from(text),
        script_candidate: "Main".into(),
    });
    loaded.input_snapshots.push(InputSnapshot::File {
        path: path.clone(),
        bytes: Arc::from(text.as_bytes()),
    });
    (loaded.resolve().unwrap(), path)
}

#[test]
fn primary_edits_reselect_dependencies_for_both_open_and_saved_folio_files() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    loaded.root.manifest.extensions.push("folio".into());
    let relative = "Source/Scripts/Bundle.folio";
    let path = PathBuf::from("D:/workspace").join(relative);
    let text = "script External {} script Main {}";
    let source = LoadedSourceInput {
        package_key: loaded.root_key.clone(),
        display_path: relative.into(),
        canonical_path: path.clone(),
        text: Arc::from(text),
        script_candidate: "Bundle".into(),
    };
    loaded
        .root
        .source_files
        .push(source.source_file(loaded.root.manifest.compilation.dialect));
    loaded.source_inputs.push(source);
    loaded.input_snapshots.push(InputSnapshot::File {
        path: path.clone(),
        bytes: Arc::from(text.as_bytes()),
    });
    let disk = loaded.resolve().unwrap();
    let edited = "module External {} impl Main {} script Renamed {}";
    let live = disk
        .with_overlays(BTreeMap::from([(path.clone(), Arc::from(edited))]))
        .unwrap();
    assert_eq!(live.metadata().scripts.len(), 2);
    assert_eq!(live.metadata().scripts[0].selected.package.name, "api");
    assert_eq!(live.metadata().scripts[1].script, "renamed");
    let closed = live.with_overlays(BTreeMap::new()).unwrap();
    assert_eq!(closed.metadata(), disk.metadata());
    assert_eq!(disk.metadata().scripts[0].selected.package.name, "demo");
    // A full editor reload needs both the current overlay and the text behind it.
    let mut syntax = super::super::ParsedRoots::default().edit(Some(&live));
    let mut inputs = disk.loaded().clone();
    inputs.root.source_files[0] =
        syntax.disk_file(&inputs.source_inputs[0], disk.context().dialect);
    let reloaded = inputs
        .resolve_editor(BTreeMap::from([(path.clone(), Arc::from(edited))]), syntax)
        .unwrap();
    assert!(Arc::ptr_eq(
        reloaded.folio_source(&path).unwrap().tree(),
        live.folio_source(&path).unwrap().tree()
    ));
    let restored = reloaded.with_overlays(BTreeMap::new()).unwrap();
    assert!(Arc::ptr_eq(
        restored.folio_source(&path).unwrap().tree(),
        disk.folio_source(&path).unwrap().tree()
    ));
    let saved = disk
        .with_source_bytes(
            BTreeMap::from([(path.clone(), Arc::from(edited.as_bytes()))]),
            Some(&live),
        )
        .unwrap()
        .unwrap();
    assert_eq!(saved.metadata(), live.metadata());
    assert!(Arc::ptr_eq(
        saved.folio_source(&path).unwrap().tree(),
        live.folio_source(&path).unwrap().tree()
    ));
    assert_eq!(saved.folio_source(&path).unwrap().text().as_ref(), edited);
    assert_eq!(closed.folio_source(&path).unwrap().text().as_ref(), text);
    assert!(Arc::ptr_eq(
        disk.folio_source(&path).unwrap().tree(),
        closed.folio_source(&path).unwrap().tree()
    ));
    assert_eq!(saved.loaded().source_inputs[0].text.as_ref(), edited);
}

#[test]
fn identical_sources_reuse_the_revision_and_changes_update_text_and_physical_bytes_together() {
    let (disk, path) = disk_source();
    let unchanged = disk
        .with_source_bytes(
            BTreeMap::from([(path.clone(), Arc::from("ScriptName Main\n".as_bytes()))]),
            None,
        )
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&unchanged.disk, &disk.disk));
    let bytes: Arc<[u8]> = Arc::from("\u{feff}ScriptName Main Hidden\n".as_bytes());
    let edited = disk
        .with_source_bytes(BTreeMap::from([(path.clone(), Arc::clone(&bytes))]), None)
        .unwrap()
        .unwrap();
    assert!(std::ptr::eq(disk.metadata(), edited.metadata()));
    assert_eq!(&*disk.loaded().source_inputs[0].text, "ScriptName Main\n");
    assert_eq!(
        &*edited.loaded().source_inputs[0].text,
        "ScriptName Main Hidden\n"
    );
    assert!(
        edited
            .loaded()
            .input_snapshots
            .contains(&InputSnapshot::File { path, bytes })
    );
}

#[test]
fn new_sources_and_dependency_overlaps_require_full_selection() {
    let (disk, path) = disk_source();
    assert!(disk.ordinary_root(&path));
    assert!(!disk.ordinary_root(&path.with_file_name("Extra.psc")));
    let mut overlap = disk.loaded().clone();
    overlap.dependencies[0].canonical_path = path.parent().unwrap().into();
    let overlap = overlap.resolve().unwrap();
    assert!(!overlap.ordinary_root(&path));
}

#[test]
fn invalid_source_update_never_replaces_the_disk_text() {
    let (disk, path) = disk_source();
    assert!(matches!(
        disk.with_source_bytes(BTreeMap::from([(path, Arc::from([0xFF]))]), None),
        Err(LoadError::SourceDeclarations { .. })
    ));
    assert_eq!(&*disk.loaded().source_inputs[0].text, "ScriptName Main\n");
}

#[test]
fn root_text_edits_reuse_the_live_dependency_selection_until_the_dependency_closes() {
    let (disk, root) = disk_source();
    let api = disk.declaration_source("External").unwrap().unwrap().0;
    let mut buffers = BTreeMap::from([(
        api.clone(),
        Arc::from("ScriptName External\nInt Function Run() Native\n"),
    )]);
    let live = disk.with_overlays(buffers.clone()).unwrap();
    assert_ne!(
        live.loaded().dependencies[0].source_id,
        disk.loaded().dependencies[0].source_id
    );
    buffers.insert(root.clone(), Arc::from("ScriptName Main Hidden\n"));
    let edited = live.with_overlays(buffers.clone()).unwrap();
    assert!(std::ptr::eq(live.metadata(), edited.metadata()));
    assert_eq!(
        &**edited.source_text(edited.disk_source(&root).unwrap()),
        "ScriptName Main Hidden\n"
    );
    buffers.remove(&api);
    let closed = edited.with_overlays(buffers).unwrap();
    assert_eq!(
        closed.loaded().dependencies[0].source_id,
        disk.loaded().dependencies[0].source_id
    );
}
