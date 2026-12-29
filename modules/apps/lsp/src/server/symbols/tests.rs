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
    let language = SourceLanguage::Folio;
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
fn cold_search_includes_unsaved_roots_without_treating_them_as_disk_inputs() {
    let root = RootSources {
        package_name: "sample".into(),
        dialect: PapyrusDialect::Skyrim,
        inputs: Vec::new(),
        with_bom: std::collections::BTreeSet::new(),
    };
    let mut project = ProjectSources {
        fallback: Some(Arc::new(Mutex::new(Some(Arc::new(root))))),
        buffers: BTreeMap::from([(PathBuf::from("src/New.psc"), Arc::from("ScriptName New\n"))]),
        ..Default::default()
    };
    let (name, sources) = project.sources().unwrap();
    assert_eq!(name, "sample");
    assert_eq!(sources.len(), 1);
    assert_eq!(&*sources[0].text, "ScriptName New\n");
    assert!(!sources[0].disk);
}
