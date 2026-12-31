use super::*;
use crate::{AnalysisHost, InputEdit, SourceContent};

static BASE: ReedModule = ReedModule::new(
    "BaseTools",
    "reed:/BaseTools.reed",
    "module BaseTools;
        pub inline fn Always(): Int => 7;
        pub inline fn Read(): Int => Provider.Read();",
    false,
);
static OUTER: ReedModule = ReedModule::new(
    "Outer",
    "reed:/Outer.reed",
    "module Outer;
        import BaseTools.Read as Get;
        pub inline fn Middle(): Int => Get() + 1;
        pub inline fn Final(): Int => Middle() + 1;",
    false,
);

fn view(source: &str, api: &str) -> AnalysisView {
    let mut host = AnalysisHost::new();
    host.apply_batch([
        InputEdit::Upsert {
            file: FileId(0),
            revision: Revision(1),
            source: SourceContent::Text(
                format!("script Client; {source}").into(),
                SourceLanguage::Reed,
            ),
        },
        InputEdit::Upsert {
            file: FileId(1),
            revision: Revision(1),
            source: SourceContent::Text(
                format!("ScriptName Provider\n{api}\n").into(),
                SourceLanguage::default(),
            ),
        },
    ])
    .unwrap();
    let mut view = host.view();
    let files = Arc::make_mut(&mut view.files);
    files.insert(FileId(2), BASE.file());
    files.insert(FileId(3), OUTER.file());
    view
}

#[test]
fn reed_library_checks_transitive_calls_against_the_selected_sdk_per_member() {
    assert!(!view("fn Cost() => BaseTools.Always();", "").has_errors());
    for source in ["import Outer.Final;", "fn Price(): Int => Outer.Final();"] {
        let missing = view(source, "");
        let diagnostics = missing.diagnostics(FileId(0)).unwrap();
        let issue = diagnostics
            .iter()
            .find(|issue| issue.code == "reed.library-api")
            .unwrap();
        let at = issue.primary.unwrap();
        assert_eq!(
            &missing.text(at.file).unwrap()[at.range.start..at.range.end],
            "Final"
        );
        assert!(issue.message.contains("Provider.Read"), "{}", issue.message);
        for id in [2, 3] {
            assert_eq!(
                missing.diagnostics(FileId(id)).unwrap(),
                [] as [folio_diagnostics::Diagnostic; 0]
            );
        }
        let selected = view(source, "Int Function Read() Global Native");
        assert!(
            !selected.has_errors(),
            "{:?}",
            selected.diagnostics(FileId(0))
        );
    }
}
