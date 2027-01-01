use super::{FileId, completion, definition, hover, references, rename, signature_help, sources};

#[test]
fn shorthand_navigates_the_label_and_the_value_separately() {
    let source = "script S; fn Read(base: Int = 1, count: Int = 2): Int => base + count;
        fn Use(count: Int): Int => Read(.count);";
    let view = sources(&[source]);
    let file = FileId(0);
    let dot = source.find(".count").unwrap();
    let parameter = source.find("count:").unwrap();
    let value = source.rfind("count:").unwrap();
    for (site, target) in [(dot, parameter), (dot + 1, value)] {
        assert_eq!(definition(&view, file, site).unwrap().range.start, target);
        assert!(hover(&view, file, site).is_some());
        assert!(
            references(&view, file, target, false)
                .iter()
                .any(|at| at.range.start == site)
        );
        assert_eq!(
            signature_help(&view, file, site).unwrap().active_parameter,
            1
        );
    }
    assert_eq!(
        crate::parameter_hints(
            view.analysis(),
            file,
            folio_source::TextRange {
                start: 0,
                end: source.len()
            }
        ),
        [] as [crate::InlayHint; 0]
    );
}

#[test]
fn shorthand_extension_labels_jump_to_the_embedded_parameters() {
    let source = "script S; import extension Numbers.Clamp;
        fn Use(value: Int, minimum: Int, maximum: Int): Int => value.Clamp(.minimum, .maximum);";
    let view = sources(&[source]);
    let file = FileId(0);
    let module = view.analysis().reed_module_file("Numbers").unwrap();
    let library = view.analysis().text(module).unwrap();
    for name in ["minimum", "maximum"] {
        let at = source.rfind(name).unwrap();
        let target = definition(&view, file, at - 1).unwrap();
        assert_eq!(target.file, module);
        assert_eq!(&library[target.range.start..target.range.end], name);
        assert_eq!(definition(&view, file, at).unwrap().file, file);
        let items = completion(view.analysis(), file, at, &|| false).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.label.as_str())
                .collect::<Vec<_>>(),
            [name]
        );
    }
}

#[test]
fn shorthand_completion_intersects_available_parameters_with_visible_values() {
    for (arguments, expected) in [
        (".", vec!["count", "extra"]),
        (".co", vec!["count"]),
        ("1, .", vec!["extra"]),
        ("extra = 1, .", vec!["count"]),
        (".count, .", vec!["extra"]),
    ] {
        let source = format!(
            "script S; fn Read(count: Int, extra: Int, missing: Int = 1);
            fn Use(count: Int, extra: Int, other: Int) {{ Read({arguments}); }}"
        );
        let view = sources(&[&source]);
        let at = source.rfind(')').unwrap();
        let items = completion(view.analysis(), FileId(0), at, &|| false).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.insert_text.as_str())
                .collect::<Vec<_>>(),
            expected,
            "{arguments}"
        );
    }
}

fn renamed(source: &str, at: usize) -> String {
    let edits = rename(&sources(&[source]), FileId(0), at, "amount").unwrap();
    let mut output = source.to_owned();
    for edit in edits.iter().rev() {
        output.replace_range(
            edit.span.range.start..edit.span.range.end,
            &edit.replacement,
        );
    }
    output
}

#[test]
fn shorthand_rename_expands_only_when_the_two_roles_diverge() {
    let source = "script S; fn Read(count: Int): Int => count;
        fn Use(input: Int): Int { let count = input; Read(.count) + Read(. /* kept */ count) }";
    let dot = source.find(".count").unwrap();
    let label = renamed(source, dot);
    assert!(label.contains("Read(amount: Int): Int => amount;"));
    assert!(label.contains("Read(amount = count) + Read(amount = /* kept */ count)"));
    let value = renamed(source, dot + 1);
    assert!(
        value
            .contains("let amount = input; Read(count = amount) + Read(count = /* kept */ amount)")
    );

    let recursive = "script S; fn F(count: Int) { F(.count); }";
    assert_eq!(
        renamed(recursive, recursive.find("count").unwrap()),
        "script S; fn F(amount: Int) { F(.amount); }"
    );
}

#[test]
fn shorthand_rename_across_files_keeps_the_callers_parameter_spelling() {
    let api = "ScriptName Api\nInt Function Echo(Int value) Global\n Return value\nEndFunction\n";
    let source = "script User; fn Use(value: Int): Int => Api.Echo(.value);";
    let view = super::project([
        (api, super::SourceLanguage::default()),
        (source, super::SourceLanguage::Reed),
    ]);
    let edits = rename(&view, FileId(0), api.find("value").unwrap(), "amount").unwrap();
    let client: Vec<_> = edits
        .iter()
        .filter(|edit| edit.span.file == FileId(1))
        .collect();
    assert_eq!(client.len(), 1);
    assert_eq!(client[0].replacement, "amount = value");
}
