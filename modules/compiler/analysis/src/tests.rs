use super::*;

mod incremental;

#[test]
fn unchanged_external_inputs_preserve_generation_and_changes_invalidate_semantics() {
    let mut host = AnalysisHost::new();
    let file = FileId(0);
    host.upsert(
        file,
        Revision(1),
        Arc::from("ScriptName Child Extends Base\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let unresolved = host.view();
    assert_ne!(
        unresolved.diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    let bundle = folio_format_declarations::decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"Base","members":[]}]}"#).unwrap();
    host.set_external_declarations(vec![bundle.clone()]);
    let resolved = host.view();
    assert_eq!(
        resolved.diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    host.set_external_declarations(vec![bundle]);
    host.set_user_flags(vec![]);
    host.set_fill_missing_arguments(false);
    assert_eq!(host.view().generation(), resolved.generation());
    assert_eq!(
        host.view().diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    host.set_external_declarations(vec![]);
    assert!(host.view().generation() > resolved.generation());
    assert_ne!(
        host.view().diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    assert_eq!(
        resolved.diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    assert_ne!(
        unresolved.diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn flag_and_call_policy_changes_invalidate_warmed_views() {
    let mut host = AnalysisHost::new();
    let file = FileId(0);
    host.upsert(file, Revision(1), Arc::from("ScriptName Policy Custom\nFunction Required(Int value) Native\nFunction Run()\n Required()\nEndFunction\n"), PapyrusDialect::Skyrim).unwrap();
    let original = host.view();
    let errors = original.diagnostics(file).unwrap();
    assert!(
        errors
            .iter()
            .any(|diagnostic| diagnostic.severity == folio_diagnostics::Severity::Error)
    );
    host.set_user_flags(vec!["Custom".into()]);
    host.set_fill_missing_arguments(true);
    let allowed = host.view();
    assert!(
        allowed
            .diagnostics(file)
            .unwrap()
            .iter()
            .all(|diagnostic| diagnostic.severity != folio_diagnostics::Severity::Error)
    );
    host.set_user_flags(vec!["Custom".into()]);
    host.set_fill_missing_arguments(true);
    assert_eq!(host.view().generation(), allowed.generation());
    host.set_fill_missing_arguments(false);
    assert!(
        host.view()
            .diagnostics(file)
            .unwrap()
            .iter()
            .any(|diagnostic| diagnostic.severity == folio_diagnostics::Severity::Error)
    );
    assert_eq!(original.diagnostics(file).unwrap(), errors);
}

fn source(text: &str) -> Arc<str> { Arc::from(text) }

#[test]
fn repeated_hir_queries_share_the_completed_model_and_old_views_retain_it() {
    let mut host = AnalysisHost::new();
    let file = FileId(0);
    host.upsert(
        file,
        Revision(1),
        source("ScriptName Shared\nInt Function Value()\n Return 1\nEndFunction\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let old = host.view();
    let first = old.hir(file).unwrap();
    assert!(Arc::ptr_eq(&first, &old.hir(file).unwrap()));
    assert!(Arc::ptr_eq(&first, &host.view().hir(file).unwrap()));
    host.upsert(
        file,
        Revision(2),
        source("ScriptName Changed\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let changed = host.view().hir(file).unwrap();
    assert_eq!(changed.name.as_ref().unwrap().text, "Changed");
    assert_eq!(first.name.as_ref().unwrap().text, "Shared");
    assert!(Arc::ptr_eq(&first, &old.hir(file).unwrap()));
}

#[test]
fn indexed_external_selection_is_case_insensitive_and_retains_old_views() {
    let mut host = AnalysisHost::new();
    let first = folio_format_declarations::decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"Base","members":[]}]}"#).unwrap();
    let duplicate = folio_format_declarations::decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"BASE","parent":"Other","members":[]}]}"#).unwrap();
    host.set_external_declarations(vec![first, duplicate]);
    let old = host.view();
    assert_eq!(old.external_script("bAsE").unwrap().name, "Base");
    assert!(old.external_script("base").unwrap().parent.is_none());
    assert!(old.external_script("missing").is_none());
    host.set_external_declarations(vec![]);
    assert!(host.view().external_script("Base").is_none());
    assert!(old.external_script("Base").is_some());
}

#[test]
fn external_validation_tracks_source_type_visibility_and_inheritance() {
    let mut host = AnalysisHost::new();
    let bundle = folio_format_declarations::decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"External","parent":"Local","members":[]}]}"#).unwrap();
    host.set_external_declarations(vec![bundle]);
    let absent = host.view();
    assert!(
        absent
            .project_diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code == "semantic.unknown-parent")
    );
    let file = FileId(0);
    host.upsert(
        file,
        Revision(1),
        source("ScriptName Local\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let valid = host.view();
    assert_eq!(
        valid.project_diagnostics(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    host.upsert(
        file,
        Revision(2),
        source("ScriptName Local\nFunction Work() Native\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    assert_eq!(
        host.view().project_diagnostics(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    host.upsert(
        file,
        Revision(3),
        source("ScriptName Local Extends External\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    assert!(
        host.view()
            .project_diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code == "semantic.inheritance-cycle")
    );
    assert_eq!(
        valid.project_diagnostics(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    assert!(
        absent
            .project_diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.code == "semantic.unknown-parent")
    );
}

#[test]
fn parsed_source_edits_obey_atomic_revision_and_removal_rules() {
    let mut host = AnalysisHost::new();
    let file = FileId(2);
    let parsed = folio_dialect::ParsedSource::new(source("script Kept;"));
    let tree = Arc::downgrade(parsed.tree());
    let edit = InputEdit::Upsert {
        file,
        revision: Revision(1),
        source: SourceContent::ParsedFolio(parsed),
    };
    host.apply_batch([edit.clone()]).unwrap();
    let old = host.view();
    let keep = FileId(1);
    let add = InputEdit::Upsert {
        file: keep,
        revision: Revision(1),
        source: SourceContent::Text(source("ScriptName Other\n"), SourceLanguage::default()),
    };
    assert!(matches!(
        host.apply_batch([add.clone(), edit]),
        Err(InputError::StaleRevision { .. })
    ));
    assert_eq!(host.view().text(keep), None);
    host.apply_batch([
        add,
        InputEdit::Remove {
            file,
            revision: Revision(2),
        },
    ])
    .unwrap();
    assert_eq!(host.view().text(file), None);
    assert!(old.script("Kept").is_some());
    drop(old);
    assert!(tree.upgrade().is_none());
}

#[test]
fn removing_a_source_releases_text_and_cached_syntax_without_invalidating_views() {
    let mut host = AnalysisHost::new();
    let dialect = PapyrusDialect::Skyrim;
    host.upsert(FileId(0), Revision(1), source("ScriptName Keep\n"), dialect)
        .unwrap();
    let removed = FileId(1);
    let text = source("ScriptName Retired\nFunction First() Native\n");
    let weak_text = Arc::downgrade(&text);
    host.upsert(removed, Revision(1), text, dialect).unwrap();
    let old = host.view();
    let weak_parse = Arc::downgrade(&old.parse(removed).unwrap());
    let weak_declarations = Arc::downgrade(&old.located_declarations(removed).unwrap());
    host.remove(removed, Revision(2)).unwrap();
    assert!(old.text(removed).unwrap().contains("Retired"));
    drop(old);
    assert!(weak_text.upgrade().is_none());
    assert!(weak_parse.upgrade().is_none());
    assert!(weak_declarations.upgrade().is_none());
    host.upsert(
        FileId(2),
        Revision(1),
        source("ScriptName NewSource\n"),
        dialect,
    )
    .unwrap();
    let current = host.view();
    assert!(current.text(removed).is_none());
    assert_eq!(
        current.hir(FileId(2)).unwrap().name.as_ref().unwrap().text,
        "NewSource"
    );
    assert_eq!(current.declarations(FileId(2)).unwrap().len(), 1);
}

#[test]
fn repeated_remove_without_a_view_does_not_retain_any_source_text() {
    let mut host = AnalysisHost::new();
    let file = FileId(1);
    for revision in [1, 3, 5, 7] {
        let text: Arc<str> = format!("ScriptName Source{revision}\n").into();
        let weak = Arc::downgrade(&text);
        host.upsert(file, Revision(revision), text, PapyrusDialect::Skyrim)
            .unwrap();
        host.remove(file, Revision(revision + 1)).unwrap();
        assert!(weak.upgrade().is_none());
    }
}

#[test]
fn replacement_and_removal_leave_old_views_consistent() {
    let mut host = AnalysisHost::new();
    let file = FileId(7);
    host.upsert(
        file,
        Revision(1),
        source("Scriptname First\nFunction A() Native\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let old = host.view();
    host.upsert(
        file,
        Revision(2),
        source("Scriptname Second\nFunction B() Native\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let current = host.view();
    assert_eq!(
        old.text(file),
        Some("Scriptname First\nFunction A() Native\n")
    );
    assert_eq!(
        current.text(file),
        Some("Scriptname Second\nFunction B() Native\n")
    );
    assert_ne!(old.declarations(file), current.declarations(file));
    host.remove(file, Revision(3)).unwrap();
    assert!(host.view().parse(file).is_none());
    assert!(current.parse(file).is_some());
    assert_eq!(
        host.upsert(
            file,
            Revision(2),
            source("Scriptname Stale"),
            PapyrusDialect::Skyrim
        )
        .err(),
        Some(InputError::StaleRevision {
            file,
            current: Revision(3),
            proposed: Revision(2)
        })
    );
}

#[test]
fn invalid_batch_is_atomic_and_rejects_duplicate_ids() {
    let mut host = AnalysisHost::new();
    let a = FileId(1);
    let b = FileId(2);
    host.upsert(
        a,
        Revision(1),
        source("Scriptname A\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let before = host.view();
    let result = host.apply_batch([
        InputEdit::Upsert {
            file: a,
            revision: Revision(2),
            source: SourceContent::Text(
                source("Scriptname Changed\n"),
                SourceLanguage::Papyrus(PapyrusDialect::Skyrim),
            ),
        },
        InputEdit::Remove {
            file: b,
            revision: Revision(1),
        },
    ]);
    assert_eq!(result, Err(InputError::UnknownFile(b)));
    assert_eq!(host.view().generation(), before.generation());
    assert_eq!(host.view().text(a), before.text(a));
    assert_eq!(
        host.apply_batch([
            InputEdit::Upsert {
                file: a,
                revision: Revision(2),
                source: SourceContent::Text(
                    source("Scriptname X"),
                    SourceLanguage::Papyrus(PapyrusDialect::Skyrim)
                ),
            },
            InputEdit::Remove {
                file: a,
                revision: Revision(3)
            },
        ]),
        Err(InputError::DuplicateFile(a))
    );
}

#[test]
fn body_offset_change_preserves_semantic_summaries() {
    let mut host = AnalysisHost::new();
    let file = FileId(3);
    host.upsert(
        file,
        Revision(1),
        source("Scriptname S\nFunction A()\nReturn 1\nEndFunction\nFunction B() Native\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let old = host.view();
    host.upsert(
        file,
        Revision(2),
        source("Scriptname S\nFunction A()\nReturn 123456789\nEndFunction\nFunction B() Native\n"),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
    let new = host.view();
    assert_eq!(old.declarations(file), new.declarations(file));
    assert_ne!(
        old.located_declarations(file),
        new.located_declarations(file)
    );
}

#[test]
fn cancelled_semantic_warmup_does_not_publish_partial_facts() {
    use std::cell::Cell;

    let mut host = AnalysisHost::new();
    for id in 1..=3 {
        host.upsert(
            FileId(id),
            Revision(1),
            source(&format!(
                "Scriptname S{id}\nInt Function Value()\nReturn {id}\nEndFunction\n"
            )),
            PapyrusDialect::Skyrim,
        )
        .unwrap();
    }
    let view = host.view();
    let checks = Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() >= 4
    };
    assert_eq!(view.try_warm_semantics(cancelled), Err(AnalysisCancelled));
    assert!(view.semantic.get().is_none());
    assert_eq!(view.try_warm_semantics(|| false), Ok(()));
    assert!(view.semantic.get().is_some());
    for id in 1..=3 {
        assert_eq!(
            view.diagnostics(FileId(id)).unwrap(),
            [] as [folio_diagnostics::Diagnostic; 0]
        );
    }
}
