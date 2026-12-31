use super::*;

fn replace_source(host: &mut AnalysisHost, file: u32, revision: u64, text: &str) {
    host.upsert(
        FileId(file),
        Revision(revision),
        Arc::from(text),
        PapyrusDialect::Skyrim,
    )
    .unwrap();
}

#[test]
fn edit_previews_keep_line_indices_and_syntax_bound_to_their_source_revision() {
    let mut host = AnalysisHost::new();
    let edited = FileId(1);
    let stable = FileId(2);
    let old = "ScriptName Demo\r\nInt value\n";
    let new = "ScriptName Demo\r; 🦊\rInt amount\n";
    replace_source(&mut host, 1, 1, old);
    replace_source(&mut host, 2, 1, "ScriptName Other\n");
    let view = host.view();
    let other_lines = view.line_index(stable).unwrap();
    let lines = view.line_index(edited).unwrap();
    let replacements = BTreeMap::from([(edited, Arc::<str>::from(new))]);
    assert!(view.preview(replacements.clone(), || true).is_none());
    let preview = view.preview(replacements, || false).unwrap();
    assert_eq!(
        preview
            .line_index(edited)
            .unwrap()
            .line_col(new.find("amount").unwrap()),
        Some((2, 4))
    );
    assert_eq!(lines.line_col(old.find("value").unwrap()), Some((1, 4)));
    assert_eq!(view.text(edited), Some(old));
    assert_eq!(preview.text(edited), Some(new));
    assert!(Arc::ptr_eq(
        &lines,
        &host.view().line_index(edited).unwrap()
    ));
    assert!(Arc::ptr_eq(
        &other_lines,
        &preview.line_index(stable).unwrap()
    ));
    assert!(Arc::ptr_eq(
        &view.parse(stable).unwrap(),
        &preview.parse(stable).unwrap()
    ));
    assert!(!preview.has_errors());
}

#[test]
fn declaration_docs_follow_the_owning_revision_and_survive_rebinding() {
    let text = "ScriptName Child Extends Base
{ Child docs }
Int Property Count = 1 AutoReadOnly
{ Count docs }
Function Read() Native
{ Native docs }
Event OnInit()
{ Event docs }
EndEvent
State Active
 Function Read()
 { State docs }
 EndFunction
EndState
Int Property Amount
{ Amount docs }
 Int Function Get()
 { Getter docs }
 Return Count
 EndFunction
EndProperty
";
    let file = FileId(1);
    let mut host = AnalysisHost::new();
    replace_source(&mut host, 0, 1, "ScriptName Base\n");
    replace_source(&mut host, 1, 1, text);
    let initial = host.view();
    let check = |view: &AnalysisView, script_doc: &str, event_doc: &str| {
        assert_eq!(view.diagnostics(file).unwrap(), []);
        let script = view.hir(file).unwrap();
        assert_eq!(script.documentation.as_deref(), Some(script_doc));
        for (member, expected) in script.members.iter().zip([
            "Count docs",
            "Native docs",
            event_doc,
            "State docs",
            "Amount docs",
            "Getter docs",
        ]) {
            assert_eq!(
                script.member_documentation[&(member.span, member.kind.namespace())],
                expected
            );
        }
        assert_eq!(script.member_documentation.len(), 6);
    };
    check(&initial, "Child docs", "Event docs");

    // Neither edit moves the declarations or changes the semantic signatures.
    let edited = text
        .replace("Child docs", "Other docs")
        .replace("Event docs", "Fresh docs");
    replace_source(&mut host, 1, 2, &edited);
    let updated = host.view();
    check(&updated, "Other docs", "Fresh docs");
    check(&initial, "Child docs", "Event docs");

    replace_source(&mut host, 0, 2, "ScriptName Base\nInt value\n");
    let rebound = host.view();
    check(&rebound, "Other docs", "Fresh docs");
    assert!(!Arc::ptr_eq(
        &updated.hir(file).unwrap(),
        &rebound.hir(file).unwrap()
    ));
}

#[test]
fn changed_callers_read_shared_ancestors_and_unchanged_source_signatures() {
    let mut host = AnalysisHost::new();
    let parent = "ScriptName Base\nInt Property Count Auto\n";
    let provider = "ScriptName Library\nInt Function Read() Global Native\n";
    let child = "ScriptName Child Extends Base\nInt Function Use()\n Return Count\nEndFunction\n";
    replace_source(&mut host, 0, 1, parent);
    replace_source(&mut host, 1, 1, provider);
    replace_source(&mut host, 2, 1, child);
    replace_source(&mut host, 3, 1, "ScriptName Sibling Extends Base\n");
    let first = host.view();
    let base = first.hir(FileId(0)).unwrap();
    let sibling = first.hir(FileId(3)).unwrap();
    assert!(Arc::ptr_eq(&sibling.ancestor_members[0], &base.members));
    let changed = child.replace("Return Count", "Return Count + Library.Read()");
    replace_source(&mut host, 2, 2, &changed);
    let updated = host.view();
    let file = FileId(2);
    assert_eq!(updated.diagnostics(file).unwrap(), []);
    let script = updated.hir(file).unwrap();
    assert!(Arc::ptr_eq(&script.ancestor_members[0], &base.members));
    assert!(Arc::ptr_eq(&sibling, &updated.hir(FileId(3)).unwrap()));
    assert_eq!(script.referenced_members.len(), 1);
    assert_eq!(script.referenced_members[0].span.file, FileId(1));
    assert_eq!(
        updated
            .definition(file, changed.find("Count").unwrap())
            .unwrap()
            .range
            .start,
        parent.find("Count").unwrap()
    );
    assert_eq!(
        updated
            .definition(file, changed.find("Read").unwrap())
            .unwrap()
            .range
            .start,
        provider.find("Read").unwrap()
    );

    replace_source(&mut host, 0, 2, "ScriptName Base\n");
    let missing = host.view();
    assert!(
        missing
            .hir(file)
            .unwrap()
            .inherited_members()
            .next()
            .is_none()
    );
    assert_ne!(
        missing.diagnostics(file).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn a_new_earlier_duplicate_cannot_reuse_the_displaced_script() {
    let mut host = AnalysisHost::new();
    let file = FileId(1);
    replace_source(&mut host, 1, 1, "ScriptName Original\nInt amount\n");
    let before = host.view();
    assert_eq!(before.diagnostics(file).unwrap(), []);
    replace_source(&mut host, 0, 1, "ScriptName ORIGINAL\n");
    let after = host.view();
    let issues = after.diagnostics(file).unwrap();
    let duplicate = issues
        .iter()
        .find(|d| d.code == "semantic.duplicate-script")
        .unwrap();
    assert_eq!(duplicate.related[0].span.file, FileId(0));
    assert_eq!(after.diagnostics(FileId(0)).unwrap(), []);
}

#[test]
fn a_body_edit_preserves_callers_but_a_changed_contract_rebinds_them() {
    let mut host = AnalysisHost::new();
    replace_source(
        &mut host,
        0,
        1,
        "ScriptName Library\nInt Function Read() Global\nReturn 1\nEndFunction\n",
    );
    replace_source(
        &mut host,
        1,
        1,
        "ScriptName Consumer\nInt Function Use()\nReturn Library.Read()\nEndFunction\n",
    );
    replace_source(&mut host, 2, 1, "ScriptName Other\nInt count\n");
    let first = host.view();
    let caller = first.hir(FileId(1)).unwrap();
    let other = first.hir(FileId(2)).unwrap();
    assert_eq!(
        first.diagnostics(FileId(1)).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
    replace_source(
        &mut host,
        0,
        2,
        "ScriptName Library\nInt Function Read() Global\nReturn 200\nEndFunction\n",
    );
    let second = host.view();
    assert!(Arc::ptr_eq(&caller, &second.hir(FileId(1)).unwrap()));
    assert!(!Arc::ptr_eq(
        &first.hir(FileId(0)).unwrap(),
        &second.hir(FileId(0)).unwrap()
    ));
    replace_source(
        &mut host,
        0,
        3,
        "ScriptName Library\nString Function Read() Global\nReturn \"test\"\nEndFunction\n",
    );
    let third = host.view();
    assert!(
        third
            .diagnostics(FileId(1))
            .unwrap()
            .iter()
            .any(|issue| issue.code == "semantic.return-type")
    );
    assert!(Arc::ptr_eq(&other, &third.hir(FileId(2)).unwrap()));
    assert_eq!(
        second.diagnostics(FileId(1)).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn imports_and_definition_moves_invalidate_successful_bindings() {
    let mut host = AnalysisHost::new();
    let provider = "ScriptName Remote\nFunction Ping() Global Native\n";
    let consumer =
        "ScriptName Caller\nImport Remote\nImport Extra\nFunction Run()\n Ping()\nEndFunction\n";
    replace_source(&mut host, 0, 1, provider);
    replace_source(&mut host, 1, 1, consumer);
    replace_source(&mut host, 2, 1, "ScriptName Extra\n");
    replace_source(&mut host, 3, 1, "ScriptName Other\n");
    let at = consumer.find("Ping").unwrap();
    let first = host.view();
    assert_eq!(
        first.definition(FileId(1), at).unwrap().range.start,
        provider.find("Ping").unwrap()
    );
    // Unrelated API changes exercise both discovery and reuse of the caller's dependencies.
    for revision in 2..=3 {
        let unrelated = format!("ScriptName Other\nInt Property N{revision} Auto\n");
        replace_source(&mut host, 3, revision, &unrelated);
        assert_eq!(
            host.view().definition(FileId(1), at),
            first.definition(FileId(1), at)
        );
    }
    let moved = provider.replace("Function", "; comment\nFunction");
    replace_source(&mut host, 0, 2, &moved);
    let second = host.view();
    assert_eq!(
        second.definition(FileId(1), at).unwrap().range.start,
        moved.find("Ping").unwrap()
    );
    replace_source(
        &mut host,
        2,
        2,
        "ScriptName Extra\nFunction Ping() Global Native\n",
    );
    assert!(
        host.view()
            .diagnostics(FileId(1))
            .unwrap()
            .iter()
            .any(|issue| issue.code == "semantic.ambiguous-import")
    );
    replace_source(&mut host, 2, 3, "ScriptName Extra\n");
    assert_eq!(
        host.view().diagnostics(FileId(1)).unwrap(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn malformed_named_calls_keep_argument_identity_and_conversion_on_the_same_node() {
    let mut host = AnalysisHost::new();
    let script = "ScriptName Demo\nFunction Target(Float amount, Int count) Native\nFunction Test()\nTarget(bad=2,count=3,amount=4)\nEndFunction\n";
    replace_source(&mut host, 0, 1, script);
    let view = host.view();
    assert!(
        view.diagnostics(FileId(0))
            .unwrap()
            .iter()
            .any(|issue| issue.code == "semantic.unknown-argument")
    );
    let hir = view.hir(FileId(0)).unwrap();
    let (body, args) = hir
        .expressions()
        .find_map(|(body, expr)| match &expr.kind {
            folio_hir::ExpressionKind::Call { arguments, .. } => Some((body, arguments)),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        args.iter().map(|arg| arg.parameter).collect::<Vec<_>>(),
        [None, Some(1), Some(0)]
    );
    let original = &body[args[2].value];
    let (_, at_use) = hir
        .expression_at(FileId(0), script.find("4)").unwrap())
        .unwrap();
    assert!(std::ptr::eq(original, at_use));
    assert_eq!(at_use.ty, Type::Int);
    assert_eq!(at_use.conversion, Some(Type::Float));
}
