use folio_papyrus::PapyrusDialect;

use super::*;

#[test]
fn cached_names_must_still_select_valid_text() {
    let text = "ScriptName Example\nFunction Run() Native\n";
    let items = folio_ide::syntax_outline(text, SourceLanguage::Papyrus(PapyrusDialect::Skyrim));
    assert_eq!(items[0].name, "Example");
    let bytes = serde_json::to_vec(&items).unwrap();
    assert_eq!(decode(&bytes, text), Some(items));
    assert!(decode(&bytes, "ScriptName Different").is_none());
    assert!(decode(&bytes[..bytes.len() / 2], text).is_none());
    assert_ne!(
        key(text, SourceLanguage::Papyrus(PapyrusDialect::Skyrim)),
        key(
            &text.replace("Run", "Write"),
            SourceLanguage::Papyrus(PapyrusDialect::Skyrim)
        )
    );
}

#[test]
fn same_source_text_in_other_languages_cannot_reuse_a_cached_outline() {
    let text = "script A {} impl A { fn f() {} } module Helpers {}";
    let language = SourceLanguage::Reed;
    let items = folio_ide::syntax_outline(text, language);
    assert_eq!(
        items.iter().map(|i| &*i.name).collect::<Vec<_>>(),
        ["A", "A", "Helpers"]
    );
    assert_ne!(
        key(text, language),
        key(text, SourceLanguage::Papyrus(PapyrusDialect::Skyrim))
    );
    assert_eq!(
        decode(&serde_json::to_vec(&items).unwrap(), text),
        Some(items)
    );
}

#[test]
fn retirement_releases_old_sources_but_keeps_the_discovered_project_searchable() {
    let mut index = Index::default();
    let one = PathBuf::from("One/folio.toml");
    let two = PathBuf::from("Two/folio.toml");
    index.discover([one.clone(), two.clone()].into_iter());
    let old = Arc::downgrade(&index.catalogs[&one]);
    let other = Arc::downgrade(&index.catalogs[&two]);
    let old_outline = {
        let mut cache = index.cache.0.lock().unwrap();
        Arc::downgrade(cache.entry("One/src/User.psc".into()).or_default())
    };
    index.release(&one);
    assert!(old.upgrade().is_none());
    assert!(old_outline.upgrade().is_none());
    assert!(other.upgrade().is_some());
    assert!(index.catalogs.contains_key(&one));
}

#[test]
fn editing_another_mod_keeps_document_queries_alive() {
    let index = Index::default();
    let track = |id: &str, path: Option<PathBuf>| {
        let flag = Arc::new(AtomicBool::new(false));
        index
            .pending
            .lock()
            .unwrap()
            .insert(id.to_owned(), (path, Arc::clone(&flag)));
        flag
    };
    let first = track("a", Some("one/X.psc".into()));
    let second = track("b", Some("two/X.psc".into()));
    let search = track("c", None);
    index.edit(Path::new("one/X.psc"));
    assert!(first.load(Ordering::Relaxed));
    assert!(!second.load(Ordering::Relaxed));
    assert!(search.load(Ordering::Relaxed));
}

#[test]
fn reed_library_creations_invalidate_cold_catalogs_outside_the_project() {
    let manifest = PathBuf::from("App/folio.toml");
    let mut index = Index::default();
    index.discover([manifest.clone()].into_iter());
    let root = RootSources {
        package_name: "sample".into(),
        dialect: PapyrusDialect::Skyrim,
        inputs: Vec::new(),
        with_bom: BTreeSet::new(),
        module_roots: vec!["Shared".into()],
    };
    *index.catalogs[&manifest].lock().unwrap() = Some(Arc::new(root));
    index.invalidate_catalogs(Path::new("Shared/Nested/New.reed"));
    assert!(index.catalogs[&manifest].lock().unwrap().is_none());
}

#[test]
fn cold_search_includes_unsaved_roots_without_treating_them_as_disk_inputs() {
    let root = RootSources {
        package_name: "sample".into(),
        dialect: PapyrusDialect::Skyrim,
        inputs: Vec::new(),
        with_bom: std::collections::BTreeSet::new(),
        module_roots: Vec::new(),
    };
    let mut project = ProjectSources {
        fallback: Some(Arc::new(Mutex::new(Some(Arc::new(root))))),
        open_roots: BTreeSet::from([PathBuf::from("src/New.psc")]),
        ..Default::default()
    };
    let buffers = BTreeMap::from([(PathBuf::from("src/New.psc"), Arc::from("ScriptName New\n"))]);
    let (name, sources) = project.sources(&buffers).unwrap();
    assert_eq!(name, "sample");
    assert_eq!(sources.len(), 1);
    assert_eq!(&*sources[0].text, "ScriptName New\n");
    assert!(!sources[0].disk);
}

#[test]
fn a_retired_outer_root_uses_shared_live_text_and_skips_unrelated_buffers() {
    let path = PathBuf::from("A/src/B/src/User.psc");
    let uri = "file:///link/User.psc";
    let mut live = SessionDocuments::default();
    live.open(
        uri,
        2,
        "ScriptName User\nFunction New() Native".into(),
        |_| Some(path.clone()),
    )
    .unwrap();
    live.open("file:///Other.psc", 1, "ScriptName Other".into(), |_| {
        Some("C/src/Other.psc".into())
    })
    .unwrap();
    let documents = SearchDocuments::capture(&live);
    let root = RootSources {
        package_name: "outer".into(),
        dialect: PapyrusDialect::Skyrim,
        inputs: vec![folio_project_resolve::io::LoadedSourceInput {
            package_key: "outer".into(),
            canonical_path: path,
            display_path: "src/B/src/User.psc".into(),
            script_candidate: "User".into(),
            text: "ScriptName User\nFunction Old() Native".into(),
        }],
        with_bom: BTreeSet::new(),
        module_roots: Vec::new(),
    };
    let mut project = ProjectSources {
        fallback: Some(Arc::new(Mutex::new(Some(Arc::new(root))))),
        ..Default::default()
    };
    let (_, sources) = project.sources(&documents.buffers).unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(&*sources[0].text, "ScriptName User\nFunction New() Native");
    assert_eq!(documents.opened.uri(&sources[0].path).as_deref(), Some(uri));
    assert!(!sources[0].disk);
}
