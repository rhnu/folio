use super::{FileId, Type, codes, edit, host, valid};

#[test]
fn local_constant_qualifiers_respect_parameter_shadowing() {
    let api = "module Api; pub const N: Int = 7; pub enum Kind: Int { First = 0 }";
    for expression in ["Api.N", "Api.Kind.First"] {
        let source = format!(
            "script Client; pub property N: Int = 3;
             fn Read(Api: Client): Int {{ const K: Int = {expression}; Api.N }}"
        );
        let view = host(&[&source, api]).view();
        assert_eq!(codes(&view, 0), ["reed.constant-required"]);
        let definition = view
            .definition(FileId(0), source.find("Api.").unwrap())
            .unwrap();
        assert_eq!(definition.file, FileId(0));
        assert_eq!(definition.range.start, source.find("Api:").unwrap());
    }
}

#[test]
fn visible_values_hide_owner_aliases_before_and_after_signature_collection() {
    let api = "module Library; pub const N: Int = 7; pub enum Kind: Int { First = 1 }";
    let client = "script Client: Base; import Library as Api;
        const Top: Int = Api.N;
        fn Read(): Int { const K: Int = Api.Kind.First; 0 }";
    let property = "pub property Api: Int = 3;";
    let own = format!("{client} {property}");
    let inherited = format!("script Base; {property}");
    for sources in [
        [own.as_str(), "script Base;", api],
        [client, inherited.as_str(), api],
    ] {
        assert_eq!(
            codes(&host(&sources).view(), 0),
            ["reed.constant-required", "reed.constant-required"]
        );
    }
    let read = "script Client: Base; import Library as Api; fn Read(): Int => Api.Kind.First;";
    assert_eq!(
        codes(&host(&[read, &inherited, api]).view(), 0),
        ["reed.unknown-member"]
    );

    // A private ancestor property and a callable do not provide a value receiver.
    valid(&host(&[client, "script Base; property Api: Int = 3;", api]).view());
    let callable = format!("{client} fn Api(): Int => 0;");
    valid(&host(&[&callable, "script Base;", api]).view());
}

#[test]
fn a_new_parent_can_shadow_a_previously_resolved_import() {
    let source = "script Child: Base; import Extras.Value; fn Read(): Int => Value;";
    let mut analysis = host(&[source, "module Extras; pub const Value: Int = 1;"]);
    let at = source.rfind("Value").unwrap();
    let first = analysis.view();
    assert_eq!(codes(&first, 0), ["semantic.unknown-parent"]);
    assert_eq!(first.definition(FileId(0), at).unwrap().file, FileId(1));

    analysis
        .apply_batch([edit(2, 1, "script Base; pub const Value: Int = 2;")])
        .unwrap();
    let repaired = analysis.view();
    valid(&repaired);
    assert_eq!(repaired.definition(FileId(0), at).unwrap().file, FileId(2));
}

#[test]
fn forward_constants_follow_inherited_aliases_and_multiple_dependencies() {
    let consumer = "script Alpha; import Child.Seed as Amount;
        const Total = Amount + Amount + Extras.Bonus;
        var stored: Int = Total;";
    let root = "script Root; pub const Seed: Int = Base; const Base = 3;";
    let extra = "module Extras; pub const Bonus: Int = Extra; const Extra = 5;";
    let view = host(&[consumer, "script Child: Root;", extra, root]).view();
    valid(&view);
    let script = view.script("Alpha").unwrap();
    let initial = script.members[0].initial_literal.as_ref().unwrap();
    assert_eq!(initial.value(), Some(&folio_hir::ConstantValue::Int(11)));
    let definition = view
        .definition(FileId(0), consumer.rfind("Amount").unwrap())
        .unwrap();
    assert_eq!(definition.file, FileId(3));
    assert_eq!(definition.range.start, root.find("Seed").unwrap());
}

#[test]
fn a_cycle_shadows_imports_without_blocking_independent_constants() {
    let source = "script Alpha; import Extras.Seed;
        const First = Seed; const Seed = First;
        const Valid = Later; const Later = 9;
        var stored: Int = Valid;";
    let view = host(&[source, "module Extras; pub const Seed: Int = 1;"]).view();
    assert_eq!(
        codes(&view, 0),
        ["reed.constant-required", "reed.constant-required"]
    );
    let script = view.script("Alpha").unwrap();
    let initial = script.members[0].initial_literal.as_ref().unwrap();
    assert_eq!(initial.value(), Some(&folio_hir::ConstantValue::Int(9)));
}

#[test]
fn array_literals_infer_a_common_element_and_nullable_object_slots() {
    let source = "script Actor;
        fn Pair() => [none, GetActor(), self];
        fn GetActor() => self;
        fn First() => Pair()[0];
        fn Amounts() => [1, 2.5];
        fn Names() => [\"one\", \"two\"];
        fn Flags() => [true];";
    let view = host(&[source]).view();
    valid(&view);
    let actor = Type::Script("Actor".into());
    for (name, element) in [
        ("Pair", actor.clone()),
        ("[none", actor.clone()),
        ("Amounts", Type::Float),
        ("Names", Type::String),
        ("Flags", Type::Bool),
    ] {
        assert_eq!(
            view.type_at(FileId(0), source.find(name).unwrap()),
            Some(Type::Array(Box::new(element)))
        );
    }
    assert_eq!(
        view.type_at(FileId(0), source.find("First").unwrap()),
        Some(Type::Nullable(Box::new(actor)))
    );
}

#[test]
fn array_literals_can_use_the_type_of_their_destination() {
    let source = "script Actor;
        fn Accept(actors: Actor[]?) {}
        fn Pair(): Actor[] => [none, none];
        fn Choose(ok: Bool): Actor[] {
            var slots: Actor[] = [none];
            slots = [none, none];
            Accept(actors = [none]);
            if ok { return [none]; }
            if !ok { [none] } else { [self] }
        }
        fn Default(items: Actor[]?): Actor[] => items ?? [none];
        fn Amounts(): Float[] => [1, 2];";
    valid(&host(&[source]).view());
}

#[test]
fn invalid_literals_reject_unrepresentable_values() {
    for (statement, diagnostic) in [
        ("let a: Int[] = [];", "reed.empty-array"),
        ("let a = [none, none];", "reed.type-required"),
        ("let a = [1, true];", "reed.array-element"),
        ("let a = [[1]];", "reed.array-element"),
        ("let a = [Run()];", "reed.array-element"),
        ("let a: Int[] = [none];", "reed.type-mismatch"),
        ("let a: Actor[] = [1];", "reed.type-mismatch"),
        ("let a = $\"{Run()}\";", "reed.interpolation-type"),
        ("let a = $\"{none}\";", "reed.interpolation-type"),
        ("let a = \"count=\" + 1;", "reed.invalid-binary"),
    ] {
        let source = format!("script Actor; fn Run() {{ {statement} }}");
        let view = host(&[&source]).view();
        let errors = codes(&view, 0);
        assert!(
            errors.iter().any(|code| code == diagnostic),
            "{source}: {errors:?}"
        );
    }
}

#[test]
fn interpolation_is_a_string_and_binds_holes_in_their_lexical_scope() {
    let source = r#"script Actor;
        fn Empty() => $"";
        fn One(value: Int) => $"{value}";
        fn Describe(owner: Actor?, items: Actor[]) =>
            $"{{owner}} {owner} {items} {items.Length} {owner != none} {if true { "ok" } else { "no" }}";"#;
    let view = host(&[source]).view();
    valid(&view);
    for name in ["Empty", "One", "Describe"] {
        assert_eq!(
            view.type_at(FileId(0), source.find(name).unwrap()),
            Some(Type::String)
        );
    }
    let hole = source.find("{owner} {items}").unwrap() + 1;
    assert_eq!(
        view.definition(FileId(0), hole).unwrap().range.start,
        source.find("owner:").unwrap()
    );
}
