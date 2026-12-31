use super::{
    AnalysisHost, BTreeMap, FileId, IdeSnapshot, InputEdit, Revision, SourceContent,
    SourceLanguage, definition, references, sources,
};

fn reed_edit(file: u32, revision: u64, text: &str) -> InputEdit {
    InputEdit::Upsert {
        file: FileId(file),
        revision: Revision(revision),
        source: SourceContent::Text(text.into(), SourceLanguage::Reed),
    }
}

#[test]
fn changing_a_parent_redirects_implementation_navigation_in_an_unchanged_file() {
    let mut host = AnalysisHost::new();
    let bases = "script Red { pub fn Read(): Int => 1; } script Ice { pub fn Read(): Int => 2; }";
    let implementation = "impl Child; override fn Read(): Int => 3;";
    host.apply_batch([
        reed_edit(0, 1, bases),
        reed_edit(1, 1, "script Child: Red;"),
        reed_edit(2, 1, implementation),
    ])
    .unwrap();
    let first = IdeSnapshot::new(host.view(), false);
    let targets = |view: &IdeSnapshot, offset| crate::implementations(view, FileId(0), offset);
    let red = bases.find("Read").unwrap();
    let ice = bases.rfind("Read").unwrap();
    let initial = targets(&first, red);
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].file, FileId(2));
    assert_eq!(initial[0].range.start, implementation.find("Read").unwrap());
    host.apply_batch([reed_edit(1, 2, "script Child: Ice;")])
        .unwrap();
    let revised = host.view();
    revised.try_warm_semantics(|| false).unwrap();
    let second = IdeSnapshot::with_previous(revised, false, Some(&first));
    assert_eq!(targets(&second, red), [] as [folio_source::SourceSpan; 0]);
    assert_eq!(targets(&second, ice), initial);
    assert_eq!(targets(&first, red), initial);
}

#[test]
fn references_follow_rebound_imports_across_multi_owner_edits() {
    let mut host = AnalysisHost::new();
    let apis = "module Red { pub const K: Int = 1; } module Ice { pub const K: Int = 2; }";
    let client = "script A { import Red.K; fn Read(): Int => K; } script B { import Red.K; fn Read(): Int => K; }";
    host.apply_batch([reed_edit(0, 1, apis), reed_edit(1, 1, client)])
        .unwrap();
    let first = IdeSnapshot::new(host.view(), false);
    let red = apis.find("K:").unwrap();
    let ice = apis.rfind("K:").unwrap();
    let uses = |view: &IdeSnapshot, at| references(view, FileId(0), at, false);
    assert_eq!(uses(&first, red).len(), 4);
    let change = client.replacen("Red", "Ice", 1);
    host.apply_batch([reed_edit(1, 2, &change)]).unwrap();
    let revised = host.view();
    revised.try_warm_semantics(|| false).unwrap();
    let second = IdeSnapshot::with_previous(revised, false, Some(&first));
    assert_eq!(uses(&second, red).len(), 2);
    assert_eq!(uses(&second, ice).len(), 2);
    assert_eq!(
        definition(&second, FileId(1), change.find("K; }").unwrap())
            .unwrap()
            .range
            .start,
        ice
    );
    assert_eq!(uses(&first, red).len(), 4);
}

#[test]
fn a_changed_definition_location_invalidates_uses_in_other_parts() {
    let primary = "script Counter { property Value: Int = 0; }";
    let part = "impl Counter; fn Read(): Int => Value;";
    let view = sources(&[primary, part]);
    let at = part.find("Value").unwrap();
    let before = crate::source_declaration(&view, FileId(1), at).unwrap();
    let replacement = format!("// moved\n{primary}");
    let next = view
        .preview(BTreeMap::from([(FileId(0), replacement.clone().into())]))
        .unwrap();
    let after = crate::source_declaration(&next, FileId(1), at).unwrap();
    assert_eq!(before.range.start, primary.find("Value").unwrap());
    assert_eq!(after.range.start, replacement.find("Value").unwrap());
}

#[test]
fn replacing_a_module_by_a_script_reindexes_the_same_name_and_range() {
    let mut host = AnalysisHost::new();
    let file = FileId(0);
    host.apply_batch([reed_edit(0, 1, "module     A;")])
        .unwrap();
    let old = IdeSnapshot::new(host.view(), false);
    let script = folio_hir::Symbol::Script("A".into());
    assert!(crate::definition_of(&old, &script).is_none());
    host.upsert(
        file,
        Revision(2),
        "ScriptName A\n".into(),
        folio_papyrus::PapyrusDialect::Skyrim,
    )
    .unwrap();
    let current = host.view();
    current.hir(file).unwrap();
    let next = IdeSnapshot::with_previous(current, false, Some(&old));
    assert_eq!(crate::definition_of(&next, &script).unwrap().file, file);
}
