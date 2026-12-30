use super::{FileId, Type, codes, edit, host, valid};

#[test]
fn inference_follows_new_receivers_repeated_calls_and_grounded_recursion() {
    let source = "script Reader;
        fn Sum() => Owner().Read() + Read() + Read();
        fn Owner() => self;
        fn Read() => Last();
        fn Last() => 3;
        fn Ready() => Check();
        fn Check() => Ready() == true;";
    let view = host(&[source]).view();
    valid(&view);
    for (name, expected) in [
        ("Sum", Type::Int),
        ("Read", Type::Int),
        ("Owner", Type::Script("Reader".into())),
        ("Ready", Type::Bool),
    ] {
        let offset = source.find(&format!("{name}(")).unwrap();
        assert_eq!(view.type_at(FileId(0), offset), Some(expected));
    }
    let candidates = view
        .completion_candidates(
            FileId(0),
            source.find("Owner().").unwrap(),
            None,
            "Read",
            &|| false,
        )
        .unwrap();
    assert!(
        candidates
            .iter()
            .any(|item| item.spelling.as_deref() == Some("Read") && item.ty == Type::Int)
    );
}

#[test]
fn unresolved_receivers_can_reveal_another_pending_call() {
    let source = "script Reader; fn First() => Make().Read(); fn Make() => self;
        fn Read() => Number(); fn Number() => Later(); fn Later() => 1;";
    let view = host(&[source]).view();
    valid(&view);
    assert_eq!(
        view.type_at(FileId(0), source.find("First").unwrap()),
        Some(Type::Int)
    );
}

#[test]
fn casts_wait_for_nullable_results_in_both_declaration_orders() {
    for functions in [
        "fn Read() => Fetch() as A; fn Fetch() => Maybe;",
        "fn Fetch() => Maybe; fn Read() => Fetch() as A;",
        "fn Read() => Fetch() as A; fn Fetch() => Pick(false && Fetch() == none); fn Pick(ok: Bool): A? => Maybe;",
    ] {
        let source = format!("script A; property Maybe: A?; {functions}");
        let view = host(&[&source]).view();
        valid(&view);
        assert_eq!(
            view.type_at(FileId(0), source.find("Read").unwrap()),
            Some(Type::Nullable(Box::new(Type::Script("A".into()))))
        );
    }
}

#[test]
fn a_changed_implementation_cannot_seed_a_cycle_from_cached_types() {
    let primary = "script A; fn First() => Last();";
    let mut inputs = host(&[primary, "impl A; fn Last() => 1;", "script Other;"]);
    let first = inputs.view();
    valid(&first);
    let at = primary.find("First").unwrap();
    assert_eq!(first.type_at(FileId(0), at), Some(Type::Int));
    inputs
        .apply_batch([edit(2, 2, "script Other; fn Get() => 2;")])
        .unwrap();
    let second = inputs.view();
    valid(&second);
    assert!(std::sync::Arc::ptr_eq(
        &first.script("A").unwrap(),
        &second.script("A").unwrap()
    ));
    inputs
        .apply_batch([edit(1, 2, "impl A; fn Last() => First();")])
        .unwrap();
    let cycle = inputs.view();
    for file in [0, 1] {
        assert!(
            codes(&cycle, file)
                .iter()
                .any(|code| code == "folio.cannot-infer")
        );
    }
    inputs
        .apply_batch([edit(1, 3, "impl A; fn Last() => true;")])
        .unwrap();
    let resolved = inputs.view();
    valid(&resolved);
    assert_eq!(resolved.type_at(FileId(0), at), Some(Type::Bool));
    assert_eq!(
        resolved.type_at(FileId(0), primary.find("Last").unwrap()),
        Some(Type::Bool)
    );
    assert_eq!(first.type_at(FileId(0), at), Some(Type::Int));
}

#[test]
fn private_results_never_cross_owner_boundaries_in_either_file_order() {
    let caller = "script A; fn Read(b:B) => b.Secret();";
    let owner = "script B; fn Secret() => 1;";
    for (files, file) in [([caller, owner], 0), ([owner, caller], 1)] {
        let view = host(&files).view();
        assert!(
            codes(&view, file)
                .iter()
                .any(|code| code == "folio.inaccessible-member")
        );
        assert_eq!(
            view.type_at(FileId(file), caller.find("Read").unwrap()),
            Some(Type::Error)
        );
        let site = caller.find("Secret").unwrap();
        assert_eq!(
            view.definition(FileId(file), site).unwrap().file,
            FileId(1 - file)
        );
    }
}

#[test]
fn changes_to_imported_signatures_recompute_inferred_callers_and_their_users() {
    let caller = "script A; import M.Read; fn First() => Last(); fn Last() => Read();
        pub fn Use(): Int => First();";
    let mut inputs = host(&[caller, "module M; pub fn Read(): Int => 1;"]);
    let before = inputs.view();
    valid(&before);
    let replacement = "module M; pub fn Read(): String => \"x\";";
    inputs.apply_batch([edit(1, 2, replacement)]).unwrap();
    let updated = inputs.view();
    assert_eq!(
        updated.type_at(FileId(0), caller.find("First").unwrap()),
        Some(Type::String)
    );
    assert!(updated.has_errors());
    assert_eq!(
        codes(&updated, 0),
        codes(&host(&[caller, replacement]).view(), 0)
    );
}
