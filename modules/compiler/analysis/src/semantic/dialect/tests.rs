//! Pure semantic examples. All files and declaration inputs live in memory.
use folio_hir::{MemberKind, SymbolKey, Type};
use folio_source::{FileId, Revision};

use crate::{AnalysisHost, AnalysisView, InputEdit, SourceLanguage};

fn edit(file: u32, revision: u64, text: &str) -> InputEdit {
    let language = if text.starts_with("ScriptName ") {
        SourceLanguage::default()
    } else {
        SourceLanguage::Folio
    };
    InputEdit::Upsert {
        file: FileId(file),
        revision: Revision(revision),
        language,
        text: text.into(),
    }
}

fn host(sources: &[&str]) -> AnalysisHost {
    let mut host = AnalysisHost::new();
    host.apply_batch(
        sources
            .iter()
            .enumerate()
            .map(|(i, text)| edit(u32::try_from(i).unwrap(), 1, text)),
    )
    .unwrap();
    host
}

fn codes(view: &AnalysisView, file: u32) -> Vec<String> {
    view.diagnostics(FileId(file))
        .unwrap()
        .into_iter()
        .map(|d| d.code)
        .collect()
}

fn valid(view: &AnalysisView) {
    let diagnostics = view
        .file_ids()
        .flat_map(|file| view.diagnostics(file).unwrap())
        .chain(view.project_diagnostics())
        .collect::<Vec<_>>();
    assert!(!view.has_errors(), "{diagnostics:#?}");
}

const CHARGES: &str = "script Charges {
    const MaxCharges = 3;
    export property Remaining: Int = MaxCharges { private set; }
}
script Shop {
    pub fn Buy(source: Charges): Bool => source.TrySpend(1);
}";

const IMPL: &str = "impl Charges {
    import Limits;
    pub property IsEmpty: Bool => Remaining == 0;
    pub fn TrySpend(amount: Int): Bool {
        if !Limits.CanSpend(amount, Remaining) { return false; }
        let next = Remaining - amount;
        Remaining = next;
        true
    }
}
module Limits { pub fn CanSpend(n: Int, left: Int): Bool => n > 0 && n <= left; }";

const LEGACY: &str = "ScriptName Legacy
Int Function Read(Charges source)
    Return source.Remaining
EndFunction
";

#[test]
fn ownership_permissions_and_navigation_follow_the_source_fragments() {
    let view = host(&[CHARGES, IMPL, LEGACY]).view();
    valid(&view);
    let charges = view.script("Charges").unwrap();
    assert_eq!(view.script_files("Charges"), [FileId(0), FileId(1)]);
    assert!(view.hir(FileId(0)).is_none());
    assert!(view.script("Limits").is_none());
    assert_eq!(view.owners_in_file(FileId(1)).len(), 2);
    let use_site = CHARGES.find("TrySpend").unwrap();
    let def = view.definition(FileId(0), use_site).unwrap();
    assert_eq!(def.file, FileId(1));
    assert_eq!(def.range.start, IMPL.find("TrySpend").unwrap());
    let callable = view.definition_id(def).unwrap();
    assert!(view.body(callable).is_some());
    assert_eq!(view.member(callable).unwrap().ty, Type::Bool);
    assert_eq!(charges.module_helpers.len(), 1);
    assert!(view.script("Shop").unwrap().module_helpers.is_empty());
    let property = charges
        .members
        .iter()
        .find(|f| f.span.range.start == CHARGES.find("Remaining").unwrap())
        .unwrap();
    assert!(matches!(
        property.kind,
        MemberKind::Property {
            auto: true,
            read_only: false
        }
    ));
    assert_eq!(property.initial_literal.as_ref().unwrap().spelling(), "3");
    let public = view.folio_exports();
    let exported = &public.iter().find(|s| s.name == "Charges").unwrap().members;
    assert_eq!(exported.len(), 1);
    assert_eq!(exported[0].name, "Remaining");
    assert!(exported[0].is_readable() && !exported[0].is_writable());
    let swapped = host(&[IMPL, CHARGES, LEGACY]).view();
    valid(&swapped);
    assert_eq!(swapped.folio_exports(), public);
}

#[test]
fn papyrus_diagnoses_non_exports_and_inaccessible_setters_with_related_declarations() {
    let text = "ScriptName Legacy\nFunction Write(Charges c)\n c.Remaining = 0\n c.TrySpend(1)\nEndFunction\n";
    let view = host(&[CHARGES, IMPL, text]).view();
    for (code, name, file) in [
        ("semantic.not-exported", "TrySpend", 1),
        ("semantic.read-only-property", "Remaining", 0),
    ] {
        let errors = view.diagnostics(FileId(2)).unwrap();
        let issue = errors
            .iter()
            .find(|e| e.code == code)
            .unwrap_or_else(|| panic!("{errors:#?}"));
        assert_eq!(issue.primary.unwrap().range.start, text.find(name).unwrap());
        assert_eq!(issue.related[0].span.file, FileId(file));
    }
}

#[test]
fn impl_never_extends_a_papyrus_script_and_does_not_add_storage() {
    let view = host(&[
        "ScriptName Old\n",
        "script Main;",
        "impl Old;",
        "impl main;",
        "impl Main; property New: Int; var resident: Bool;",
    ])
    .view();
    assert_eq!(codes(&view, 2), ["folio.orphan-impl"]);
    assert_eq!(codes(&view, 3), ["folio.orphan-impl"]);
    assert_eq!(
        codes(&view, 4),
        [
            "folio.storage-outside-script",
            "folio.storage-outside-script"
        ]
    );
}

#[test]
fn a_moved_member_rebinds_the_caller_and_a_removed_header_orphans_the_impl() {
    let part = "impl A; pub fn Read(): Int => 3;";
    let caller = "script B; fn Test(a:A) => a.Read();";
    let mut host = host(&["script A;", part, caller]);
    let old = host.view();
    valid(&old);
    let byte = caller.find("Read").unwrap();
    assert_eq!(old.definition(FileId(2), byte).unwrap().file, FileId(1));
    host.apply_batch([
        InputEdit::Remove {
            file: FileId(1),
            revision: Revision(2),
        },
        edit(3, 1, part),
    ])
    .unwrap();
    let new = host.view();
    valid(&new);
    assert_eq!(new.definition(FileId(2), byte).unwrap().file, FileId(3));
    assert_eq!(old.definition(FileId(2), byte).unwrap().file, FileId(1));
    host.remove(FileId(0), Revision(2)).unwrap();
    assert_eq!(codes(&host.view(), 3), ["folio.orphan-impl"]);
}

#[test]
fn exact_source_names_project_to_distinct_private_symbols_and_folded_exports() {
    let v = host(&["script Demo; fn Count() => 1; fn count() => 2; fn Read() => Count()+count();"])
        .view();
    valid(&v);
    let hir = v.script("Demo").unwrap();
    assert_ne!(
        SymbolKey::new(&hir.members[0].symbol),
        SymbolKey::new(&hir.members[1].symbol)
    );
    let v = host(&["script Demo; export fn Go() {} export fn go() {}"]).view();
    assert_eq!(codes(&v, 0), ["folio.abi-collision"]);
}

#[test]
fn expression_bodies_converge_but_recursive_inference_does_not_guess() {
    let v = host(&[
        "script A; fn First() => Second(); fn Second() => 12; pub fn Visible(): Int => First();",
    ])
    .view();
    valid(&v);
    assert!(
        v.script("A")
            .unwrap()
            .members
            .iter()
            .all(|m| m.ty == Type::Int)
    );
    for (source, code) in [
        (
            "script A; fn X() => Y(); fn Y() => X();",
            "folio.cannot-infer",
        ),
        ("script A; pub fn X() => 1;", "folio.return-type-required"),
        ("script A; fn X() { 1 }", "folio.return-type-required"),
        ("script A; fn X(): Int { 1; }", "folio.missing-return"),
        ("script A; pub const X = 3;", "folio.type-required"),
        (
            "script A; property X: Int { export set; }",
            "folio.accessor-access",
        ),
        (
            "script A; fn X() { let foo = none; }",
            "folio.type-required",
        ),
    ] {
        let v = host(&[source]).view();
        assert!(
            codes(&v, 0).iter().any(|c| c == code),
            "{source}: {:?}",
            v.diagnostics(FileId(0))
        );
    }
}

#[test]
fn declaration_local_aliases_resolve_to_distinct_papyrus_functions() {
    let log = "ScriptName Loggers\nFunction Trace(String text) Global Native\nFunction Console(String text) Global Native\n";
    let part1 = "impl A; import Loggers.Trace as Log; fn Init() { Log(\"ready\"); }";
    let part2 = "impl A; import Loggers.Console as Log; fn Run() { Log(\"ready\"); }";
    let view = host(&[log, "script A;", part1, part2]).view();
    valid(&view);
    for (file, part, name) in [(2, part1, "Trace"), (3, part2, "Console")] {
        assert_eq!(
            view.definition(FileId(file), part.rfind("Log").unwrap())
                .unwrap()
                .range
                .start,
            log.find(name).unwrap()
        );
    }
    let bad = host(&[log, "script A; fn Run() { Loggers.trace(\"fail\"); }"]).view();
    assert!(codes(&bad, 1).contains(&"folio.unknown-function".to_string()));
}

#[test]
fn module_bodies_invalidate_generated_callers_without_rebinding_independent_scripts() {
    let source = "module Delta; pub fn Cost(): Int => 1;";
    let callers = "script UseA { import Delta; pub fn Get(): Int => Delta.Cost(); }
        script UseB { import Delta.Cost; fn Get(): Int => Cost(); }
        script Unrelated { fn Get(): Int => 1; }";
    let mut host = host(&[source, callers]);
    let first = host.view();
    valid(&first);
    host.apply_batch([edit(0, 2, &source.replace("=> 1", "=> 2"))])
        .unwrap();
    let second = host.view();
    valid(&second);
    for name in ["UseA", "UseB"] {
        let script = second.script(name).unwrap();
        assert!(!std::sync::Arc::ptr_eq(
            &script,
            &first.script(name).unwrap()
        ));
        let mut values = script.expressions().filter_map(|(_, fact)| {
            if let folio_hir::ExpressionKind::Literal(value) = &fact.kind {
                Some(value.spelling())
            } else {
                None
            }
        });
        assert_eq!(values.next(), Some("2"));
    }
    assert!(std::sync::Arc::ptr_eq(
        &first.script("Unrelated").unwrap(),
        &second.script("Unrelated").unwrap()
    ));
}

#[test]
fn imports_constants_and_target_spelling_affect_retained_bodies() {
    let user = "script A; import Red.Level; pub fn Result(): Int => Level;";
    let mut host = host(&[
        "module Red { pub const Level: Int = 4; } module Ice { pub const Level: Int = 8; }",
        user,
    ]);
    let first = host.view();
    valid(&first);
    let byte = user.rfind("Level").unwrap();
    let old = first.definition(FileId(1), byte).unwrap();
    host.apply_batch([edit(1, 2, &user.replace("Red", "Ice"))])
        .unwrap();
    let second = host.view();
    valid(&second);
    assert_ne!(second.definition(FileId(1), byte), Some(old));
    host.apply_batch([edit(
        0,
        2,
        "module Red { pub const Level: Int = 4; } module Ice { pub const Level: Int = 9; }",
    )])
    .unwrap();
    let third = host.view();
    valid(&third);
    assert!(third.script("A").unwrap().expressions().any(|(_,expr)|matches!(&expr.kind,folio_hir::ExpressionKind::Literal(value) if value.spelling()=="9")));
}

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
fn flow_proofs_expire_after_assignments_and_never_apply_to_a_fresh_property_read() {
    let service = "script Service; pub fn Value(): Int => 2;";
    let client = "script Client;
        property Source: Service?;
        fn Read(s: Service?): Int {
            if s == none { return 0; }
            s.Value()
        }
        fn More(s: Service?): Bool => s != none && s.Value() > 0;
        fn Saved(): Int { let found = Source else { return 0; }; found.Value() }
        fn Guarded(): Int => Source?.Value() ?? 0;";
    valid(&host(&[service, client]).view());
    for body in [
        "if Source != none { Source.Value(); }",
        "var s = Source; if s != none { s = none; s.Value(); }",
        "if Source == none { return; } Source.Value();",
    ] {
        let invalid = format!("script Client; property Source: Service?; fn F() {{ {body} }}");
        let v = host(&[service, &invalid]).view();
        assert!(
            codes(&v, 1)
                .iter()
                .any(|code| code == "folio.nullable-receiver"),
            "{body}: {:?}",
            v.diagnostics(FileId(1))
        );
    }
}

#[test]
fn let_else_and_definite_assignment_consider_every_continuing_branch() {
    let examples = [
        (
            "let a = arg else { if ok { return; } };",
            "folio.let-else-exit",
        ),
        ("var i: Int; if ok { i = 2; } i + 1;", "folio.uninitialized"),
        ("let a = 0; a = 3;", "folio.immutable"),
        ("if 2 { return; }", "folio.type-mismatch"),
    ];
    for (body, code) in examples {
        let text = format!("script A; fn Go(arg:A?, ok:Bool) {{ {body} }}");
        assert!(
            codes(&host(&[&text]).view(), 0).iter().any(|c| c == code),
            "{body}"
        );
    }
    valid(
        &host(&[
            "script A; fn Pick(ok:Bool): Int { var i: Int; if ok { i = 1; } else { i = 2; } i }",
        ])
        .view(),
    );
}

#[test]
fn events_inheritance_and_state_replacements_use_the_declared_contract() {
    let base = "script Base; event OnInit() {} export event Loaded() {} pub fn Get(): Int => 1;";
    let child = "script Child: Base; override event Loaded() { parent.Loaded(); } override fn Get(): Int => parent.Get(); state Busy { event Loaded() {} }";
    let valid_view = host(&[child, base]).view();
    valid(&valid_view);
    let exports = valid_view.folio_exports();
    let chosen = exports.iter().find(|s| s.name == "Child").unwrap();
    assert_eq!(chosen.members.len(), 1);
    assert_eq!(chosen.members[0].name, "Loaded");
    for (code, member) in [
        ("folio.unknown-event", "event OnInti() {}"),
        ("folio.override-access", "export override event Loaded() {}"),
        ("folio.override-required", "fn Get(): Int => 2;"),
        ("folio.no-override", "override fn Missing() {}"),
        (
            "folio.signature-mismatch",
            "override fn Get(x:Int): Int => x;",
        ),
        (
            "folio.state-modifier",
            "state Busy { override event Loaded() {} }",
        ),
        ("folio.state-contract", "state Busy { event Bad() {} }"),
        (
            "folio.inline-dispatch",
            "inline fn Tick() {} state Busy { fn Tick() {} }",
        ),
    ] {
        let source = format!("script Child: Base; {member}");
        let v = host(&[&source, base]).view();
        assert!(
            codes(&v, 0).iter().any(|c| c == code),
            "{member}: {:?}",
            v.diagnostics(FileId(0))
        );
    }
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
