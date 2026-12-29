use super::*;

pub(crate) fn project(texts: &[(&str, &str)]) -> IdeSnapshot {
    let mut project = folio_build::ProjectAnalysis::new();
    let view = project
        .sync_sources(texts.iter().map(|(name, text)| folio_build::ProjectSource {
            package_key: "root".into(),
            canonical_path: PathBuf::from(format!("{name}.psc")),
            display_path: format!("{name}.psc"),
            script_candidate: (*name).into(),
            dialect: folio_papyrus::PapyrusDialect::Skyrim,
            text: Arc::from(*text),
        }))
        .unwrap();
    IdeSnapshot::new(view.analysis, !view.issues.is_empty())
}

pub(crate) fn with_declarations(
    text: &str,
    declarations: Vec<folio_format_declarations::DeclarationBundle>,
) -> (IdeSnapshot, FileId) {
    let mut host = folio_analysis::AnalysisHost::new();
    host.set_external_declarations(declarations);
    let file = FileId(0);
    host.upsert(
        file,
        folio_source::Revision(1),
        text.into(),
        folio_papyrus::PapyrusDialect::Skyrim,
    )
    .unwrap();
    let view = IdeSnapshot::new(host.view(), false);
    (view, file)
}

pub(crate) fn file(view: &IdeSnapshot, name: &str) -> FileId {
    view.analysis.file_ids().find(|&file| {
        view.analysis.located_declarations(file).is_some_and(|declarations| {
            declarations.iter().any(|item| matches!(&item.declaration,
                folio_papyrus::Declaration::Script { name: declared, .. } if declared.eq_ignore_ascii_case(name)))
        })
    }).expect("test source declares the requested script")
}

#[test]
fn indexed_and_direct_protocol_positions_use_the_same_physical_lines() {
    let text = "x\r🦊\r\n雪\n\r";
    let index = PositionIndex::new(text);
    for (byte, line, utf8, utf16) in [
        (1, 0, 1, 1),
        (2, 1, 0, 0),
        (6, 1, 4, 2),
        (7, 1, 5, 3),
        (8, 2, 0, 0),
        (11, 2, 3, 1),
        (12, 3, 0, 0),
        (13, 4, 0, 0),
    ] {
        for (encoding, character) in [
            (PositionEncoding::Utf8, utf8),
            (PositionEncoding::Utf16, utf16),
        ] {
            let expected = Position { line, character };
            assert_eq!(index.position(byte, encoding), Some(expected));
            assert_eq!(position(text, byte, encoding), Some(expected));
            assert_eq!(index.offset(expected, encoding), Some(byte));
            assert_eq!(offset(text, expected, encoding), Some(byte));
        }
    }
    for (line, character) in [(0, 2), (1, 1), (1, 4), (3, 1)] {
        let invalid = Position { line, character };
        assert_eq!(index.offset(invalid, PositionEncoding::Utf16), None);
        assert_eq!(offset(text, invalid, PositionEncoding::Utf16), None);
    }
}

#[test]
fn indexed_positions_preserve_unicode_crlf_eof_and_invalid_boundaries() {
    let text = "🦊雪\r\nA\n";
    let index = PositionIndex::new(text);
    for (line, character, expected) in [
        (0, 1, None),
        (0, 2, Some(4)),
        (0, 4, Some(8)),
        (1, 0, Some(9)),
        (2, 0, Some(11)),
        (3, 0, None),
    ] {
        assert_eq!(
            index.offset(Position { line, character }, PositionEncoding::Utf16),
            expected
        );
    }
    assert_eq!(
        index.offset(
            Position {
                line: 0,
                character: 9
            },
            PositionEncoding::Utf8
        ),
        None
    );
    assert_eq!(
        index.offset(
            Position {
                line: 1,
                character: 1
            },
            PositionEncoding::Utf8
        ),
        Some(10)
    );
    assert_eq!(
        index.position(4, PositionEncoding::Utf16),
        Some(Position {
            line: 0,
            character: 2
        })
    );
    assert_eq!(
        index.position(7, PositionEncoding::Utf16),
        Some(Position {
            line: 0,
            character: 3
        })
    );
    assert_eq!(
        index.position(7, PositionEncoding::Utf8),
        Some(Position {
            line: 0,
            character: 7
        })
    );
    assert_eq!(
        index.position(9, PositionEncoding::Utf16),
        Some(Position {
            line: 1,
            character: 0
        })
    );
    assert_eq!(
        index.position(11, PositionEncoding::Utf16),
        Some(Position {
            line: 2,
            character: 0
        })
    );
    for offset in [1, 2, 3, 5, 6, 12] {
        assert_eq!(index.position(offset, PositionEncoding::Utf16), None);
    }
    assert_eq!(
        index.range(TextRange { start: 7, end: 4 }, PositionEncoding::Utf16),
        None
    );
    assert_eq!(
        index.range(TextRange { start: 4, end: 7 }, PositionEncoding::Utf16),
        Some(Range {
            start: Position {
                line: 0,
                character: 2
            },
            end: Position {
                line: 0,
                character: 3
            }
        })
    );
}

#[test]
fn positions_handle_non_bmp_and_crlf() {
    let text = "A🦊\r\n雪";
    assert_eq!(
        offset(
            text,
            Position {
                line: 0,
                character: 3
            },
            PositionEncoding::Utf16
        ),
        Some(5)
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 0,
                character: 2
            },
            PositionEncoding::Utf16
        ),
        None
    );
    assert_eq!(
        position(text, 5, PositionEncoding::Utf16),
        Some(Position {
            line: 0,
            character: 3
        })
    );
    assert_eq!(
        offset(
            text,
            Position {
                line: 1,
                character: 0
            },
            PositionEncoding::Utf8
        ),
        Some(7)
    );
}

#[test]
fn overlay_survives_disk_update_and_close_reveals_disk() {
    let path = PathBuf::from("a.psc");
    let mut docs = Documents::default();
    docs.disk_update(path.clone(), Arc::from("disk"));
    docs.open(&path, 1, Arc::from("buffer")).unwrap();
    docs.disk_update(path.clone(), Arc::from("new disk"));
    assert_eq!(docs.text(&path), Some("buffer"));
    docs.close(&path).unwrap();
    assert_eq!(docs.text(&path), Some("new disk"));
}

#[test]
fn changes_are_atomic_and_versions_advance() {
    let path = PathBuf::from("a.psc");
    let mut docs = Documents::default();
    docs.disk_update(path.clone(), Arc::from("abc"));
    docs.open(&path, 2, Arc::from("abc")).unwrap();
    let changes = [(
        Some(Range {
            start: Position {
                line: 0,
                character: 1,
            },
            end: Position {
                line: 0,
                character: 2,
            },
        }),
        "X".to_owned(),
    )];
    docs.change(&path, 3, &changes, PositionEncoding::Utf16)
        .unwrap();
    assert_eq!(docs.text(&path), Some("aXc"));
    assert_eq!(
        docs.change(&path, 3, &changes, PositionEncoding::Utf16),
        Err(EditError::StaleVersion {
            current: 3,
            proposed: 3
        })
    );
    assert_eq!(docs.text(&path), Some("aXc"));
}

#[test]
fn new_unsaved_document_can_open_then_disappear_on_close() {
    let path = PathBuf::from("new.psc");
    let mut docs = Documents::default();
    docs.open(&path, 1, Arc::from("Scriptname New")).unwrap();
    assert_eq!(docs.text(&path), Some("Scriptname New"));
    docs.close(&path).unwrap();
    docs.retain_disk_paths(&BTreeSet::new());
    assert_eq!(docs.text(&path), None);
}

#[test]
fn invalid_later_change_keeps_prior_buffer_and_version() {
    let path = PathBuf::from("a.psc");
    let mut docs = Documents::default();
    docs.open(&path, 1, Arc::from("abc")).unwrap();
    let changes = [
        (None, "first".to_owned()),
        (
            Some(Range {
                start: Position {
                    line: 8,
                    character: 0,
                },
                end: Position {
                    line: 8,
                    character: 1,
                },
            }),
            "bad".to_owned(),
        ),
    ];
    assert_eq!(
        docs.change(&path, 2, &changes, PositionEncoding::Utf16),
        Err(EditError::InvalidRange)
    );
    assert_eq!(docs.text(&path), Some("abc"));
    assert_eq!(docs.version(&path), Some(1));
}
