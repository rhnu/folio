use super::{FileId, Type, codes, host, valid};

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
