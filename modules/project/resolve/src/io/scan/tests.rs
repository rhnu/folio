use super::*;

#[test]
fn encoding_is_explicit_and_utf8_bom_is_removed() {
    assert_eq!(
        decode_source(&[0xEF, 0xBB, 0xBF, b'A'], SourceEncoding::Utf8).unwrap(),
        "A"
    );
    assert_eq!(
        decode_source(&[0x80], SourceEncoding::Windows1252).unwrap(),
        "€"
    );
    assert!(decode_source(&[0x80], SourceEncoding::Utf8).is_err());
}

#[test]
fn aliases_reuse_physical_bytes_but_keep_each_logical_occurrence_and_encoding() {
    let path = Path::new("physical/Foo.psc");
    let mut capture = Snapshots::default();
    capture.resolution("first/Foo.psc".into(), path);
    let first = capture.file(path, |_| Ok(vec![0xC3, 0xA9])).unwrap();
    capture.resolution("second/Foo.psc".into(), path);
    let second = capture
        .file(path, |_| panic!("duplicate file read"))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(decode_source(&first, SourceEncoding::Utf8).unwrap(), "é");
    assert_eq!(
        decode_source(&second, SourceEncoding::Windows1252).unwrap(),
        "\u{c3}\u{a9}"
    );
    let records = capture.into_records();
    assert_eq!(
        records.iter().map(InputSnapshot::path).collect::<Vec<_>>(),
        [
            Path::new("first/Foo.psc"),
            path,
            Path::new("second/Foo.psc"),
            path,
        ]
    );
    let mut next = Snapshots::default();
    assert_eq!(&*next.file(path, |_| Ok(vec![1])).unwrap(), &[1]);
}

#[test]
fn disabled_reed_cannot_turn_a_reed_only_project_into_an_empty_build() {
    let root = Path::new("src");
    let mut manifest =
        crate::manifest::parse("folio.toml", "[package]\nname='demo'\nversion='1'\n").unwrap();
    let scan = |filter: FileFilter<'_>, names: &[&str]| {
        walk_files(root, filter, |_| {
            Ok(names
                .iter()
                .map(|name| SnapshotEntry {
                    name: (*name).into(),
                    kind: SnapshotEntryKind::File,
                })
                .collect())
        })
    };
    let sources = ["Notes.txt", "First.REED", "Second.Psc"];
    assert!(matches!(
        scan(FileFilter::Project(&manifest), &sources[..2]),
        Err(LoadError::ReedDisabled(path)) if path == root
    ));
    assert_eq!(
        scan(FileFilter::Project(&manifest), &sources[..1]).unwrap(),
        [] as [(String, PathBuf); 0]
    );
    assert_eq!(
        scan(FileFilter::Project(&manifest), &sources).unwrap(),
        [("Second.Psc".into(), root.join("Second.Psc"))]
    );
    manifest.experimental.reed = true;
    assert_eq!(
        scan(FileFilter::Project(&manifest), &sources).unwrap(),
        [
            ("First.REED".into(), root.join("First.REED")),
            ("Second.Psc".into(), root.join("Second.Psc")),
        ]
    );
    assert_eq!(
        scan(FileFilter::Extensions(&["psc"]), &sources[..2]).unwrap(),
        [] as [(String, PathBuf); 0]
    );
}

#[test]
fn overlapping_roots_reuse_directory_membership_and_apply_their_own_filter() {
    let mut capture = Snapshots::default();
    let root = Path::new("sdk");
    let nested = root.join("sub");
    let entries = |name: &str, kind| SnapshotEntry {
        name: name.into(),
        kind,
    };
    let psc = walk_files(root, FileFilter::Extensions(&["psc"]), |path| {
        capture.directory(path, |path| {
            if path == root {
                Ok(vec![entries("sub", SnapshotEntryKind::Directory)])
            } else {
                assert_eq!(path, nested);
                Ok(vec![
                    entries("Api.pex", SnapshotEntryKind::File),
                    entries("Api.psc", SnapshotEntryKind::File),
                ])
            }
        })
    })
    .unwrap();
    let pex = walk_files(&nested, FileFilter::Extensions(&["pex"]), |path| {
        capture.directory(path, |_| panic!("duplicate directory read"))
    })
    .unwrap();
    assert_eq!(psc, [("sub/Api.psc".into(), nested.join("Api.psc"))]);
    assert_eq!(pex, [("Api.pex".into(), nested.join("Api.pex"))]);
    let records = capture.into_records();
    assert_eq!(records.len(), 3);
    let mut checked = Vec::new();
    verify_distinct(&records, |record| {
        checked.push(record.path().to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(checked, [root.to_owned(), nested]);
}

#[test]
fn probes_resolutions_and_files_at_the_same_path_each_require_one_check() {
    let path = Path::new("repo/api.json");
    let mut capture = Snapshots::default();
    for _ in 0..2 {
        capture.probe(path, true);
        capture.resolution(path.into(), path);
        capture.file(path, |_| Ok(vec![1])).unwrap();
        capture.probe(Path::new("repo/api.fdecl"), false);
    }
    let records = capture.into_records();
    assert_eq!(records.len(), 8);
    let mut verified = Vec::new();
    verify_distinct(&records, |record| {
        verified.push(record.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(verified, records[..4]);
}

#[test]
fn conflicting_observations_are_rejected_before_verification() {
    let path = PathBuf::from("conflict");
    let file = |byte| InputSnapshot::File {
        path: path.clone(),
        bytes: Arc::from([byte]),
    };
    let directory = |kind| InputSnapshot::Directory {
        path: path.clone(),
        entries: Arc::from([SnapshotEntry {
            name: "item".into(),
            kind,
        }]),
    };
    let probe = |exists| InputSnapshot::Probe {
        path: path.clone(),
        exists,
    };
    let resolved = |target: &str| InputSnapshot::Resolution {
        path: path.clone(),
        canonical_path: target.into(),
    };
    for conflict in [
        [file(1), file(2)],
        [
            directory(SnapshotEntryKind::File),
            directory(SnapshotEntryKind::Directory),
        ],
        [probe(true), probe(false)],
        [resolved("before"), resolved("after")],
    ] {
        let result = verify_distinct(&conflict, |_| panic!("conflict must precede I/O"));
        assert!(matches!(result, Err(LoadError::InputChanged(changed)) if changed == path));
    }
}
