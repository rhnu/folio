use super::{FileId, codes, edit, host, valid};

#[test]
fn access_changes_are_observed_by_both_calling_languages() {
    let public = "script Api; export property Remaining: Int = 5;";
    let mut host = host(&[
        public,
        "script Shop; fn Spend(a:Api) { a.Remaining -= 1; }",
        "ScriptName Legacy\nFunction Go(Api a)\n a.Remaining = 1\nEndFunction\n",
    ]);
    valid(&host.view());
    host.apply_batch([edit(
        0,
        2,
        "script Api; export property Remaining: Int = 5 { pub set; }",
    )])
    .unwrap();
    let view = host.view();
    assert_eq!(codes(&view, 1), Vec::<String>::new());
    assert_eq!(codes(&view, 2), ["semantic.read-only-property"]);
    host.apply_batch([edit(
        0,
        3,
        "script Api; export property Remaining: Int = 5 { private set; }",
    )])
    .unwrap();
    let view = host.view();
    assert_eq!(codes(&view, 1), ["folio.inaccessible-member"]);
    assert_eq!(codes(&view, 2), ["semantic.read-only-property"]);
}

#[test]
fn editor_exposure_and_source_access_are_independent() {
    let api = "script Keeper; @editor property Owner: Keeper?; export property Quota:Int = 3 { private set; }";
    let view = host(&[api]).view();
    valid(&view);
    let hir = view.script("Keeper").unwrap();
    assert!(matches!(&hir.members[0].symbol,folio_hir::Symbol::Member {name,..} if name=="Owner"));
    assert!(!hir.members[0].flags.iter().any(|f| f == "Hidden"));
    assert!(hir.members[1].flags.iter().any(|f| f == "Hidden"));
    assert_eq!(view.folio_exports()[0].members[0].name, "Quota");
    let bad = host(&["script A; @editor property X: Int => 2;"]).view();
    assert_eq!(codes(&bad, 0), ["folio.editor-property"]);
}

#[test]
fn papyrus_inputs_require_nullable_references_at_the_declaration() {
    let legacy = "ScriptName Legacy\nInt Function Read()\n Return Api.Size(None)\nEndFunction\n";
    let wrong = "script Api; export global fn Size(xs:Int[]):Int => xs.Length;";
    let view = host(&[wrong, legacy]).view();
    assert_eq!(codes(&view, 0), ["folio.nullable-input"]);
    let at = view.diagnostics(FileId(0)).unwrap()[0]
        .primary
        .unwrap()
        .range;
    assert_eq!(&wrong[at.start..at.end], "Int[]");
    for decl in [
        "export event Receive(value:Api) {}",
        "export property Item:Api { get => self; set(next) {} }",
    ] {
        let view = host(&[&format!("script Api; {decl}")]).view();
        assert_eq!(codes(&view, 0), ["folio.nullable-input"], "{decl}");
    }
    let safe = "script Api;
        export global fn Size(xs:Int[]?):Int { let data = xs else { return 0; }; data.Length }
        export event Receive(value:Api?) {}
        export property Item:Api { get => self; private set(next) {} }
        pub fn Internal(xs:Int[]):Int => xs.Length;";
    valid(&host(&[safe, legacy]).view());
}

#[test]
fn virtual_exports_and_native_results_may_return_none() {
    let base = "script Base; export fn Values():Int[] => new Int[1];";
    let child =
        "ScriptName Child extends Base\nInt[] Function Values()\n Return None\nEndFunction\n";
    let invalid = "impl Base; pub fn Size():Int => Values().Length;";
    let view = host(&[base, child, invalid]).view();
    assert_eq!(codes(&view, 2), ["folio.nullable-receiver"]);
    let native =
        "script Api; export native global fn Values():Int[]; pub fn Read():Int => Values().Length;";
    let view = host(&[native]).view();
    assert_eq!(codes(&view, 0), ["folio.nullable-receiver"]);
    let safe = "impl Base;
        pub fn Size():Int => Values()?.Length ?? 0;
        export global fn Make():Int[] => new Int[1];
        pub fn Read():Int => Make().Length;";
    let direct = "script Local:Base; pub fn Count():Int => parent.Values().Length;";
    valid(&host(&[base, child, safe, direct]).view());
}

#[test]
fn editor_only_names_are_reserved_for_papyrus_descendants_without_being_exported() {
    let base = "script Base; property Slot:Int;";
    let middle = "ScriptName Middle extends Base\n";
    let child = "ScriptName Child extends Middle\nBool Property SLOT Auto\n";
    let mut project = host(&[base, middle, child]);
    valid(&project.view());
    project
        .apply_batch([edit(0, 2, "script Base; @editor property Slot:Int;")])
        .unwrap();
    let view = project.view();
    assert_eq!(codes(&view, 2), ["semantic.property-override"]);
    assert_eq!(view.folio_exports()[0].members, []);
    project.apply_batch([edit(0, 3, base)]).unwrap();
    valid(&project.view());
}

#[test]
fn intermediate_private_members_cannot_mask_an_ancestor_contract() {
    let property = "ScriptName Base\nInt Property Slot Auto\n";
    let function = "ScriptName Base\nFunction Slot()\nEndFunction\n";
    for (base, middle, child, expected) in [
        (
            property,
            "fn Slot() {}",
            "export property Slot:Bool;",
            "folio.property-override",
        ),
        (
            function,
            "property Slot:Int;",
            "export fn Slot() {}",
            "folio.override-required",
        ),
    ] {
        let middle = format!("script Middle:Base; {middle}");
        let child = format!("script Child:Middle; {child}");
        let view = host(&[base, &middle, &child]).view();
        assert!(
            codes(&view, 1).is_empty(),
            "{:?}",
            view.diagnostics(FileId(1))
        );
        assert_eq!(codes(&view, 2), [expected]);
    }
}

#[test]
fn export_collisions_include_parents_editor_names_and_parameter_labels() {
    for source in [
        "script B: A { export fn go(): Int => 2; } script A { export fn Go(): Int => 1; }",
        "script A; export fn Sum(x:Int, X:Int): Int => x + X;",
        "script A; export event oninit(x:Int) {}",
        "script A { @editor property Slot:Int; } script B:A { @editor property slot:Bool; }",
        "script A { @editor property Slot:Int; } script B:A { export property Slot:Bool; }",
    ] {
        let v = host(&[source]).view();
        assert!(
            codes(&v, 0).iter().any(|c| c == "folio.abi-collision"),
            "{source}: {:?}",
            v.diagnostics(FileId(0))
        );
    }
    valid(&host(&["script A; pub fn Sum(x:Int, X:Int): Int => x + X;"]).view());
}
