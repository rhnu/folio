use folio_hir::{MemberNamespace, Symbol, Type};
use folio_source::{FileId, Revision};

use crate::{AnalysisHost, AnalysisView, InputEdit, SourceContent, SourceLanguage};

fn view(sources: &[&str]) -> AnalysisView {
    let mut host = AnalysisHost::new();
    host.apply_batch(
        sources
            .iter()
            .enumerate()
            .map(|(i, text)| InputEdit::Upsert {
                file: FileId(u32::try_from(i).unwrap()),
                revision: Revision(1),
                source: SourceContent::Text((*text).into(), SourceLanguage::Reed),
            }),
    )
    .unwrap();
    host.view()
}

fn names(view: &AnalysisView, file: FileId, byte: usize, prefix: &str) -> Vec<String> {
    view.completion_candidates(file, byte, None, prefix, &|| false)
        .unwrap()
        .into_iter()
        .map(|item| item.spelling.unwrap())
        .collect()
}

#[test]
fn conditional_names_complete_only_after_their_test_and_outside_shared_failure() {
    let source = "script S; fn Read(arg: S?) {
        let top = arg, tail = arg else { return; };
        if let hit = arg, leaf = arg { hit; } else { top; }
        tail;
    }";
    let facts = view(&[source]);
    let at =
        |needle: &str, prefix: &str| names(&facts, FileId(0), source.find(needle).unwrap(), prefix);
    assert_eq!(at("arg else", "t"), ["top"]);
    assert_eq!(at("return;", "t"), Vec::<String>::new());
    assert_eq!(at("arg { hit", "h"), ["hit"]);
    assert_eq!(at("hit;", "l"), ["leaf"]);
    assert_eq!(at("top;", "h"), Vec::<String>::new());
    assert_eq!(at("tail;", "t"), ["tail", "top"]);
}

#[test]
fn owner_and_member_aliases_stay_in_the_importing_fragment() {
    let module = "module Tools; pub fn Add(x: Int): Int => x + 1; fn Hidden(): Int => 0;";
    let parts = "script S { import Tools as T; import Tools.Add as Increment; fn A() { T.Add(1); Increment(1); } } impl S { fn B() { Increment(2); } }";
    let view = view(&[module, parts]);
    let file = FileId(1);
    let first = parts.find("Increment(1)").unwrap();
    let second = parts.find("Increment(2)").unwrap();
    assert_eq!(names(&view, file, first, "Inc"), ["Increment"]);
    assert_eq!(names(&view, file, first, "inc"), Vec::<String>::new());
    assert_eq!(names(&view, file, second, "Inc"), Vec::<String>::new());
    assert_eq!(
        names(&view, file, parts.find("T.Add").unwrap() + 2, ""),
        ["Add"]
    );
}

#[test]
fn incomplete_nullable_receiver_uses_local_binding_and_arrays_keep_exact_case() {
    let script = "script Meter { pub fn Show(): Int => 1; fn Secret(): Int => 0; }";
    let user = "script Client; fn F(data: Int[], item: Meter?) { data.Find(0); item?.";
    let view = view(&[script, user]);
    let file = FileId(1);
    let at = user.find("Find").unwrap();
    assert_eq!(names(&view, file, at, "F"), ["Find"]);
    assert_eq!(names(&view, file, at, "f"), Vec::<String>::new());
    assert_eq!(names(&view, file, user.len(), "S"), ["Show"]);
}

#[test]
fn accessors_are_checked_for_reads_writes_and_updates() {
    let script = "script Meter { pub property Visible: Int { private set; } pub property Value: Int; pub property Valve: Int { private get; } }";
    let user = "script Client; fn F(target: Meter) { let n = target.Value; target.Value /* a */ = 1; target.Value // b\n += 1; }";
    let view = view(&[script, user]);
    let file = FileId(1);
    let at = |s: &str| user.find(s).unwrap();
    assert_eq!(names(&view, file, at("Value;"), "V"), ["Value", "Visible"]);
    assert_eq!(names(&view, file, at("Value /*"), "V"), ["Value", "Valve"]);
    assert_eq!(names(&view, file, at("Value //"), "V"), ["Value"]);
}

#[test]
fn assignments_keep_only_mutable_bindings_after_shadowing() {
    let source = "script A; var Count: Int = 0; fn F(Cap: Int) { let Count = 1; var Current = 0; Current += Cap + Count; }";
    let view = view(&[source]);
    assert_eq!(
        names(&view, FileId(0), source.find("Current +=").unwrap(), "C"),
        ["Current"]
    );
}

#[test]
fn globals_hide_instance_members_and_include_accessible_constants() {
    let source = "script A; const Fixed = 1; property Field: Int; global fn Fetch(): Int => Fixed; fn Foo(): Int => Field;";
    let view = view(&[source]);
    let file = FileId(0);
    assert_eq!(
        names(&view, file, source.rfind("Fixed").unwrap(), "F"),
        ["Fetch", "Fixed"]
    );
    assert_eq!(
        names(&view, file, source.rfind("Field").unwrap(), "F"),
        ["Fetch", "Field", "Fixed", "Foo"]
    );
}

#[test]
fn papyrus_callables_coexist_with_properties_and_locals_shadow_both() {
    let source = "script User: Api; fn Use(target: Api) {
        target.Ready(1); target.Ready = true;
        let Ready = 3; let value = Ready;
    }";
    let bundle = folio_format_declarations::decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
        "scripts":[{"name":"Api","members":[
            {"name":"Ready","kind":"property","ty":"Bool","access":{"kind":"auto"}},
            {"name":"Ready","kind":"function","return_type":"Int","parameters":[{"name":"count","ty":"Int"}]}
        ]}]
    }"#).unwrap();
    let mut host = AnalysisHost::new();
    host.set_external_declarations(vec![bundle]);
    let file = FileId(0);
    host.apply_batch([InputEdit::Upsert {
        file,
        revision: Revision(1),
        source: SourceContent::Text(source.into(), SourceLanguage::Reed),
    }])
    .unwrap();
    let view = host.view();
    let options = |at| {
        view.completion_candidates(file, at, None, "Re", &|| false)
            .unwrap()
    };
    let reads = options(source.find("Ready(").unwrap() + 2);
    assert_eq!(reads.len(), 2);
    for namespace in [MemberNamespace::Callable, MemberNamespace::Property] {
        assert!(
            reads
                .iter()
                .any(|c| matches!(c.symbol, Symbol::Member { namespace: n, .. } if n == namespace))
        );
    }
    let writes = options(source.find("Ready = true").unwrap() + 2);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].ty, Type::Bool);
    let local = options(source.rfind("Ready;").unwrap() + 2);
    assert_eq!(local.len(), 1);
    assert!(matches!(local[0].symbol, Symbol::Local { .. }));
}

#[test]
fn called_result_accounts_for_native_virtual_and_direct_parent_dispatch() {
    let api = "script Base; export fn Values(): Int[] => new Int[1];
        global native fn Vendor(): Int[];
        export global fn Visible(): Int[] => new Int[1];";
    let source = "script Child: Base; fn Use() {
        Values(); parent.Values(); Base.Vendor(); Base.Visible();
    }";
    let view = view(&[api, source]);
    let expect = |location: &str, name: &str, nullable: bool| {
        let options = view
            .completion_candidates(
                FileId(1),
                source.find(location).unwrap() + location.len(),
                None,
                "V",
                &|| false,
            )
            .unwrap();
        let item = options
            .iter()
            .find(|c| c.spelling.as_deref() == Some(name))
            .unwrap();
        assert_eq!(matches!(item.ty, Type::Nullable(_)), nullable);
    };
    expect("V", "Values", true);
    expect("parent.V", "Values", false);
    expect("Base.V", "Vendor", true);
    expect("Base.V", "Visible", false);
}

#[test]
fn enum_completion_respects_qualifiers_and_distinguishes_values_from_types() {
    let api = "module Kinds; pub enum Tone: Int { Soft = 1, Loud = 2 }";
    let code = "script Panel; import Kinds.Tone as Volume;
        fn Show() { let level = Volume.Soft; let other = Kinds.Tone.Loud; level.";
    let facts = view(&[api, code]);
    let file = FileId(1);
    assert_eq!(
        names(&facts, file, code.find("Soft").unwrap(), ""),
        ["Loud", "Soft"]
    );
    assert_eq!(
        names(&facts, file, code.find("Loud").unwrap() + 1, "L"),
        ["Loud"]
    );
    assert_eq!(names(&facts, file, code.len(), ""), [] as [String; 0]);

    let incomplete = "script Panel; import Kinds.Tone as Volume; fn Show() { let level = Volume.";
    let facts = view(&[api, incomplete]);
    assert_eq!(names(&facts, file, incomplete.len(), ""), ["Loud", "Soft"]);
}
