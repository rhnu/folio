use super::*;

#[test]
fn psc_extraction_uses_only_existing_members_and_can_recover_a_broken_disk_header() {
    let root = Path::new("api");
    let files = Inputs::Psc(
        SourceEncoding::Utf8,
        vec![
            ("Foo.psc".into(), Arc::from("ScriptName Wrong\n".as_bytes())),
            (
                "nested/Other.psc".into(),
                Arc::from("ScriptName Other\n".as_bytes()),
            ),
        ],
    );
    let options = GenerationOptions {
        source: "fixture",
        dialect: PapyrusDialect::Skyrim,
    };
    let live = BTreeMap::from([
        (
            root.join("Foo.psc"),
            Arc::from("ScriptName Foo\nInt Function Work() Native\n"),
        ),
        (
            root.join("nested/Other.psc"),
            Arc::from("ScriptName Other\n"),
        ),
        (root.join("New.psc"), Arc::from("ScriptName New\n")),
    ]);
    let mut buffers = PscBuffers::new(&live);
    let selected = buffers.select(root, &files);
    assert_eq!(buffers.applied.len(), 1);
    let projection = files.project(root, options, &selected).unwrap();
    assert_eq!(projection.bundle.origin.input_digest, None);
    assert_eq!(
        projection
            .bundle
            .scripts
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["Foo", "Other"]
    );
    assert_eq!(projection.bundle.scripts[0].members[0].name, "Work");
    assert!(matches!(
        files.project(root, options, &BTreeMap::new()),
        Err(LoadError::PscDeclarations { .. })
    ));
}

#[test]
fn a_buffer_can_replace_an_undecodable_dependency_without_changing_its_bytes() {
    let root = Path::new("api");
    let files = Inputs::Psc(
        SourceEncoding::Utf8,
        vec![("Foo.psc".into(), Arc::from([0xFF]))],
    );
    let live = BTreeMap::from([(root.join("Foo.psc"), Arc::from("ScriptName Foo\n"))]);
    let options = GenerationOptions {
        source: "fixture",
        dialect: PapyrusDialect::Skyrim,
    };
    let mut buffers = PscBuffers::new(&live);
    assert!(
        files
            .project(root, options, &buffers.select(root, &files))
            .is_ok()
    );
    assert!(matches!(
        files.project(root, options, &BTreeMap::new()),
        Err(LoadError::SourceDeclarations { .. })
    ));
}
