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
fn diagnostics_point_at_operators_outside_comments() {
    for (op, body) in [
        ("+", "true /* + */ + false;"),
        ("+=", "var x = false; x /* += */ += false;"),
    ] {
        let source = format!("script A; fn F() {{ {body} }}");
        let v = host(&[&source]).view();
        let issue = v
            .diagnostics(FileId(0))
            .unwrap()
            .into_iter()
            .find(|d| d.code.starts_with("folio.invalid-"))
            .unwrap();
        let range = issue.primary.unwrap().range;
        assert_eq!(range.start, source.rfind(op).unwrap());
        assert_eq!(&source[range.start..range.end], op);
    }
}

#[test]
fn mandatory_inline_cannot_fall_back_to_a_dynamic_call() {
    let source = "script A; inline fn Read(): Int => 1; fn Call(other:A): Int => self.Read();";
    let mut h = host(&[source]);
    valid(&h.view());
    let dynamic = source.replace("self.Read()", "other.Read()");
    h.apply_batch([edit(0, 2, &dynamic)]).unwrap();
    assert!(
        codes(&h.view(), 0)
            .iter()
            .any(|c| c == "folio.inline-dispatch")
    );
    let ordinary = dynamic.replace("inline fn", "fn");
    h.apply_batch([edit(0, 3, &ordinary)]).unwrap();
    valid(&h.view());
}

#[test]
fn a_type_alias_named_self_cannot_dispatch_on_the_current_instance() {
    let source = "script B { export fn Ping(): Int => 1; export global fn Count():Int => 3; }
        script A { import B as Self; export fn Ping(): Int => 2;
            fn Test(): Int => Self.Count() + self.Ping(); }";
    valid(&host(&[source]).view());
    let invalid = source.replace("Self.Count()", "Self.Ping()");
    assert!(
        codes(&host(&[&invalid]).view(), 0)
            .iter()
            .any(|c| c == "folio.instance-required")
    );
}

#[test]
fn folded_aliases_keep_nullable_types_and_numeric_widening() {
    let aliases = "script A; const Empty:A?=none; const Alias=Empty;
        fn Get():A? { const first=Alias; const second=first; second }
        const Sum=1+0.25; fn Amount():Float => Sum;";
    valid(&host(&[aliases]).view());
    let bad = "script A { pub const Empty:A?=none; } script B { const Invalid:B?=A.Empty; }";
    assert!(
        codes(&host(&[bad]).view(), 0)
            .iter()
            .any(|c| c == "folio.constant-type")
    );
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
fn imported_constants_follow_changed_ancestry_and_intermediate_shadowing() {
    let int = "script A; pub const K: Int = 1;";
    let boolean = "script B; pub const K: Bool = true;";
    let child = "script Child: Middle;";
    let caller = "script D; import Child.K as Value; pub fn Read(): Int => Value;";
    let usage = caller.rfind("Value").unwrap();
    let mut project = host(&[int, boolean, "script Middle: A;", child, caller]);
    let before = project.view();
    valid(&before);
    assert_eq!(before.definition(FileId(4), usage).unwrap().file, FileId(0));

    let shadow = "script Middle: A; pub const K: Int = 2;";
    project.apply_batch([edit(2, 2, shadow)]).unwrap();
    let second = project.view();
    valid(&second);
    assert_eq!(second.definition(FileId(4), usage).unwrap().file, FileId(2));
    assert!(second.script("D").unwrap().expressions().any(|(_, expr)| {
        matches!(&expr.kind, folio_hir::ExpressionKind::Literal(value) if value.spelling() == "2")
    }));

    let redirected = "script Child: B;";
    project.apply_batch([edit(3, 2, redirected)]).unwrap();
    let incremental = project.view();
    let fresh = host(&[int, boolean, shadow, redirected, caller]).view();
    assert_eq!(codes(&incremental, 4), ["folio.type-mismatch"]);
    assert_eq!(
        incremental.diagnostics(FileId(4)),
        fresh.diagnostics(FileId(4))
    );
    assert_eq!(
        incremental.definition(FileId(4), usage).unwrap().file,
        FileId(1)
    );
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
fn a_right_operand_can_invalidate_the_left_guard() {
    for body in [
        "if x != none && { x = none; true } { x } else { self }",
        "if x == none || { x = none; false } { self } else { x }",
        "while x != none && { x = none; true } { return x; } self",
    ] {
        let text = format!("script A; fn F(a: A?): A {{ var x = a; {body} }}");
        let v = host(&[&text]).view();
        assert!(
            codes(&v, 0).iter().any(|c| c == "folio.type-mismatch"),
            "{body}: {:?}",
            v.diagnostics(FileId(0))
        );
    }
    valid(
        &host(&["script A; fn F(a:A?): A { if !(a == none) && true { a } else { self } }"]).view(),
    );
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

#[test]
fn constants_and_expressions_resolve_the_same_forward_and_inherited_names() {
    let module = "module M; pub const N:Int = 1;";
    let source = "script A; import M.N; const Before = N; pub const N:Int = 2; fn Read():Int {const local = N; local-N}";
    let child = "script B:A; import M.N; const Before = N; fn Read():Int => N;";
    let v = host(&[module, source, child]).view();
    valid(&v);
    let declaration = source.find("N:Int").unwrap();
    for (file, text) in [(1, source), (2, child)] {
        for (pos, _) in text.match_indices('N').skip(1) {
            if file == 1 && pos == declaration {
                continue;
            }
            let found = v.definition(FileId(file), pos).unwrap();
            assert_eq!((found.file, found.range.start), (FileId(1), declaration));
        }
    }
}

#[test]
fn required_operands_that_return_end_the_enclosing_expression() {
    for body in [
        "var x:Int; x = {return 7;};",
        "Use({return 7;});",
        "let x = Use({return 7;});",
        "while {return 7;} {}",
        "if {return 7;} {}",
        "1 + {return 7;};",
        "let x = new Int[{return 7;}];",
        "let a = new Int[2]; a[{return 7;}] = 1;",
        "let a = new A[2]; a[0] = none; return 7;",
    ] {
        let source = format!("script A; fn Use(i:Int):Int => i; fn Go():Int {{ {body} }}");
        valid(&host(&[&source]).view());
    }
    for body in [
        "ok && {return 7;};",
        "while ok {return 7;}",
        "if ok {return 7;}",
        "a?.Use({return 7;});",
    ] {
        let source =
            format!("script A; fn Use(i:Int):Int => i; fn Go(a:A?,ok:Bool):Int {{ {body} }}");
        let v = host(&[&source]).view();
        assert!(
            codes(&v, 0).iter().any(|c| c == "folio.missing-return"),
            "{body}: {:?}",
            v.diagnostics(FileId(0))
        );
    }
}
