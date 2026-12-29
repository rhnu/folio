use folio_profiles::SourceLanguage;

use super::{
    Arc, EditorQuery, PapyrusDialect, PathBuf, PositionEncoding, SessionDocuments, Value,
    context_source, json, path_to_uri, requests::Formatting,
};

const URI: &str = "file:///link/Demo.psc";
const SOURCE: &str = "ScriptName Demo\nString tag=\"雪🦊\"";

fn live_source(text: &str) -> (SessionDocuments, PathBuf) {
    let mut live = SessionDocuments::default();
    let path = live
        .open(URI, 7, Arc::from(text), |_| Some("src/Demo.PSC".into()))
        .unwrap();
    (live, path)
}

fn capture(live: &SessionDocuments, path: PathBuf, encoding: PositionEncoding) -> Formatting {
    Formatting::capture(
        live,
        URI,
        path,
        Some(SourceLanguage::Papyrus(PapyrusDialect::Skyrim)),
        encoding,
        None,
    )
    .unwrap()
}

#[test]
fn folio_formatting_uses_the_selected_language_and_current_buffer() {
    let uri = "file:///src/Example.folio";
    let mut live = SessionDocuments::default();
    let path = live
        .open(
            uri,
            1,
            Arc::from("script Example;fn Read():Int=>1+2;"),
            |_| Some("src/Example.folio".into()),
        )
        .unwrap();
    let capture = |language| {
        Formatting::capture(
            &live,
            uri,
            path.clone(),
            language,
            PositionEncoding::Utf16,
            None,
        )
    };
    assert!(capture(None).is_none());
    let edits = capture(Some(SourceLanguage::Folio))
        .unwrap()
        .answer()
        .unwrap();
    assert_eq!(
        edits[0]["newText"],
        "script Example;\n\nfn Read(): Int => 1 + 2;\n"
    );
}

#[test]
fn live_formatting_uses_the_negotiated_range_even_before_project_readiness() {
    let (live, path) = live_source(SOURCE);
    assert!(
        Formatting::capture(
            &live,
            URI,
            path.clone(),
            None,
            PositionEncoding::Utf16,
            None
        )
        .is_none()
    );
    for (encoding, end) in [(PositionEncoding::Utf8, 20), (PositionEncoding::Utf16, 16)] {
        let edits = capture(&live, path.clone(), encoding).answer().unwrap();
        assert_eq!(
            edits,
            json!([{
                "range":{"start":{"line":0,"character":0},"end":{"line":1,"character":end}},
                "newText":"ScriptName Demo\nString tag = \"雪🦊\"\n"
            }])
        );
    }
    let (live, path) = live_source("ScriptName Demo\n");
    assert_eq!(
        capture(&live, path, PositionEncoding::Utf16).answer(),
        Ok(json!([]))
    );
}

#[test]
fn cancellation_takes_precedence_over_unsafe_formatting() {
    let (live, path) = live_source("ScriptName Demo\nFunction Broken(\n");
    let mut query = EditorQuery::Formatting(capture(&live, path, PositionEncoding::Utf16));
    for (cancel, code) in [(true, -32800), (false, -32001)] {
        let obsolete: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || cancel);
        let result = query.answer_cancellable("textDocument/formatting", &Value::Null, &obsolete);
        assert_eq!(result.unwrap_err().0, code);
    }
}

#[test]
fn a_formatting_edit_expires_on_version_advance_close_and_same_version_reopen() {
    let (mut live, path) = live_source(SOURCE);
    let input = capture(&live, path.clone(), PositionEncoding::Utf16);
    let original = Arc::clone(&input.document.text);
    let edits = input.answer().unwrap();
    let query = EditorQuery::Formatting(input);
    let publish = |live: &SessionDocuments| query.check_edits(live, Ok(edits.clone()));
    live.open("file:///Other.psc", 1, Arc::from("other"), |_| {
        Some("Other.psc".into())
    })
    .unwrap();
    assert_eq!(publish(&live).unwrap(), edits);
    live.change(URI, 8, &[(None, SOURCE.into())], PositionEncoding::Utf16)
        .unwrap();
    assert_eq!(publish(&live).unwrap_err().0, -32801);
    live.close(URI).unwrap();
    assert_eq!(publish(&live).unwrap_err().0, -32801);
    live.open(URI, 7, original, |_| Some(path)).unwrap();
    assert_eq!(publish(&live).unwrap_err().0, -32801);
}

#[test]
fn a_closed_formatting_target_cannot_be_claimed_by_an_open_alias() {
    let project = context_source(SOURCE).project;
    let path = project.documents.paths.keys().next().unwrap().clone();
    let uri = path_to_uri(&path);
    let mut live = SessionDocuments::default();
    let capture = |live: &SessionDocuments| {
        Formatting::capture(
            live,
            &uri,
            path.clone(),
            Some(SourceLanguage::Papyrus(PapyrusDialect::Skyrim)),
            PositionEncoding::Utf16,
            Some(&project),
        )
    };
    let input = capture(&live).unwrap();
    let edits = input.answer().unwrap();
    let query = EditorQuery::Formatting(input);
    assert!(query.check_edits(&live, Ok(edits.clone())).is_ok());
    live.open(URI, 1, Arc::from(SOURCE), |_| Some(path.clone()))
        .unwrap();
    assert!(capture(&live).is_none());
    assert_eq!(
        query.check_edits(&live, Ok(edits.clone())).unwrap_err().0,
        -32801
    );
    live.close(URI).unwrap();
    live.open(&uri, 1, Arc::from(SOURCE), |_| {
        Some("redirect/Demo.psc".into())
    })
    .unwrap();
    assert_eq!(query.check_edits(&live, Ok(edits)).unwrap_err().0, -32801);
}
