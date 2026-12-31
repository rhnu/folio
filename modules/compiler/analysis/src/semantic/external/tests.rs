use folio_papyrus::PapyrusDialect;
use folio_source::{FileId, Revision};

use super::*;
use crate::AnalysisHost;

fn with_external(scripts: &str) -> AnalysisHost {
    let json = format!(
        r#"{{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim",
        "origin":{{"source":"test"}},"scripts":[{scripts}]}}"#
    );
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![
        folio_format_declarations::decode(json.as_bytes()).unwrap(),
    ]);
    host
}

#[test]
fn a_source_can_hide_and_release_an_invalid_external_signature_across_views() {
    let mut host = with_external(r#"{"name":"Api","parent":"Absent"}"#);
    let initial = host.view();
    let file = FileId(0);
    host.upsert(
        file,
        Revision(1),
        "ScriptName API\n".into(),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let shadowed = host.view();
    let conflicts = shadowed.project_diagnostics();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].code, "semantic.duplicate-script");
    host.remove(file, Revision(2)).unwrap();
    let restored = host.view().project_diagnostics();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].code, "semantic.unknown-parent");
    assert_eq!(initial.project_diagnostics(), restored);
    assert_eq!(shadowed.project_diagnostics(), conflicts);
}

#[test]
fn unicode_case_mapping_does_not_turn_an_unrelated_api_into_an_ascii_type() {
    let mut host = with_external(r#"{"name":"\u212a"}"#);
    host.upsert(
        FileId(0),
        Revision(1),
        "ScriptName Example\nK Property P Auto\n".into(),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let issues = host.view().diagnostics(FileId(0)).unwrap();
    assert!(
        issues
            .iter()
            .any(|issue| issue.code == "semantic.unknown-type"),
        "{issues:?}"
    );
}

#[test]
fn selected_external_states_and_callbacks_must_accept_the_dispatched_arguments() {
    let host = with_external(
        r#"{"name":"Api","members":[
        {"name":"Read","kind":"function","return_type":"Int","parameters":[{"name":"n","ty":"Int"}]},
        {"name":"OnBeginState","kind":"event","parameters":[{"name":"previous","ty":"String"}]}
    ],"states":[{"name":"Busy","auto":true,"members":[
        {"name":"Read","kind":"function","return_type":"String","parameters":[{"name":"s","ty":"String"},{"name":"extra","ty":"Int"}]},
        {"name":"OnEndState","kind":"function"}
    ]}]}"#,
    );
    let issues = host.view().project_diagnostics();
    assert_eq!(issues.len(), 3, "{issues:?}");
    assert!(
        issues
            .iter()
            .all(|d| d.code == "semantic.state-contract" && d.primary.is_none())
    );
}

#[test]
fn cancelled_external_state_validation_retries_without_partial_diagnostics() {
    use std::cell::Cell;

    let methods = (0..256)
        .map(|i| format!(r#"{{"name":"Missing{i}","kind":"function"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let host = with_external(&format!(
        r#"{{"name":"Api","states":[{{"name":"Busy","members":[{methods}]}}]}}"#
    ));
    let view = host.view();
    let world = World::new(&view.external_declarations);
    // A single project entry must still yield during its state-member checks.
    let polls = Cell::new(0);
    let interrupted = world.validate_external(&|| {
        polls.set(polls.get() + 1);
        polls.get() >= 4
    });
    assert!(matches!(interrupted, Err(AnalysisCancelled)));

    let retried = world.validate_external(&|| false).unwrap();
    assert_eq!(retried.len(), 256);
    assert!(
        retried
            .iter()
            .all(|issue| issue.code == "semantic.state-contract")
    );
    let cached = world.validate_external(&|| false).unwrap();
    assert!(Arc::ptr_eq(&retried, &cached));
}

#[test]
fn unknown_pex_kinds_preserve_known_callable_and_lifecycle_signature_checks() {
    let host = with_external(
        r#"{"name":"Api","members":[
        {"name":"Read","kind":"unknown-callable","return_type":"Api"},
        {"name":"OnBeginState","kind":"unknown-callable"}
    ],"states":[{"name":"Busy","members":[
        {"name":"Read","kind":"unknown-callable","return_type":"API"},
        {"name":"OnEndState","kind":"unknown-callable"}
    ]}]}"#,
    );
    assert_eq!(host.view().project_diagnostics(), [] as [Diagnostic; 0]);
    let invalid = with_external(
        r#"{"name":"Api","members":[
        {"name":"Read","kind":"unknown-callable","return_type":"Int"}
    ],"states":[{"name":"Busy","members":[
        {"name":"Read","kind":"unknown-callable","return_type":"String"},
        {"name":"OnBeginState","kind":"unknown-callable","parameters":[{"name":"arg","ty":"Int"}]}
    ]}]}"#,
    );
    assert_eq!(invalid.view().project_diagnostics().len(), 2);
}

#[test]
fn external_dispatch_accepts_matching_void_functions_and_events_through_pex_parents() {
    let scripts = r#"{"name":"Base","members":[{"name":"Read","kind":"function"}]},
        {"name":"Mid","parent":"Base","members":[{"name":"Read","kind":"unknown-callable"}]},
        {"name":"Child","parent":"Mid","states":[{"name":"Busy","members":[
            {"name":"Read","kind":"event"}
        ]}]}"#;
    for compatible in ["event", "function", "unknown-callable"] {
        let valid = with_external(&scripts.replace("event", compatible));
        assert_eq!(valid.view().project_diagnostics(), [] as [Diagnostic; 0]);
    }
    let override_ = r#"{"name":"Base","members":[{"name":"OnUpdate","kind":"event"}]},
        {"name":"Child","parent":"Base","members":[{"name":"OnUpdate","kind":"function"}],
        "states":[{"name":"Running","members":[{"name":"OnUpdate","kind":"event"}]}]}"#;
    assert_eq!(
        with_external(override_).view().project_diagnostics(),
        [] as [Diagnostic; 0]
    );
    let mismatch = override_.replace(
        r#""kind":"function""#,
        r#""kind":"function","return_type":"Int""#,
    );
    let errors = with_external(&mismatch).view().project_diagnostics();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(
        errors
            .iter()
            .all(|error| error.code == "semantic.state-contract")
    );
}

#[test]
fn matching_local_states_cannot_hide_an_incompatible_inherited_signature() {
    let host = with_external(
        r#"{"name":"Base","members":[
            {"name":"Read","kind":"function","parameters":[{"name":"n","ty":"Int"}]}
        ]},{"name":"Child","parent":"Base","members":[
            {"name":"Read","kind":"function","parameters":[{"name":"s","ty":"String"}]}
        ],"states":[{"name":"Busy","members":[
            {"name":"Read","kind":"function","parameters":[{"name":"s","ty":"String"}]}
        ]}]}"#,
    );
    let issues = host.view().project_diagnostics();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].code, "semantic.state-contract");
}

#[test]
fn external_contracts_follow_changes_to_inherited_source_signatures() {
    let mut host = with_external(
        r#"{"name":"Mid","parent":"Base"},
        {"name":"Child","parent":"Mid","states":[{"name":"Busy","members":[
            {"name":"Work","kind":"function","parameters":[{"name":"other","ty":"Int"}]}
        ]}]}"#,
    );
    let mut update = |revision, ty| {
        host.upsert(
            FileId(0),
            Revision(revision),
            format!("ScriptName Base\nFunction Work({ty} amount) Native\n").into(),
            PapyrusDialect::Skyrim,
        )
        .unwrap();
        host.view()
    };
    let first = update(1, "Int");
    assert_eq!(first.project_diagnostics(), [] as [Diagnostic; 0]);
    let second = update(2, "Float");
    assert!(
        second
            .project_diagnostics()
            .iter()
            .any(|d| d.code == "semantic.state-contract")
    );
    assert_eq!(
        update(3, "Int").project_diagnostics(),
        [] as [Diagnostic; 0]
    );
    assert_eq!(first.project_diagnostics(), [] as [Diagnostic; 0]);
}

#[test]
fn body_and_member_changes_reuse_external_validation_but_source_headers_invalidate_it() {
    let mut host = AnalysisHost::new();
    let bundle = folio_format_declarations::decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"External","members":[{"name":"Use","kind":"function","parameters":[{"name":"value","ty":"Local"}]}]}]}"#).unwrap();
    host.set_external_declarations(vec![bundle]);
    let file = FileId(0);
    host.upsert(
        file,
        Revision(1),
        Arc::from("ScriptName Local\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let first = host.view();
    let initial = first.semantic().world.validate_external(&|| false).unwrap();
    assert!(initial.is_empty());
    host.upsert(
        file,
        Revision(2),
        Arc::from("ScriptName Local\nInt Function Work()\n Return 2\nEndFunction\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let second = host.view();
    let reused = second
        .semantic()
        .world
        .validate_external(&|| false)
        .unwrap();
    assert!(Arc::ptr_eq(&initial, &reused));
    host.upsert(
        file,
        Revision(3),
        Arc::from("ScriptName Renamed\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let third = host.view();
    let changed = third.semantic().world.validate_external(&|| false).unwrap();
    assert!(
        changed
            .iter()
            .any(|diagnostic| diagnostic.code == "semantic.unknown-type")
    );
    assert!(initial.is_empty());
}
