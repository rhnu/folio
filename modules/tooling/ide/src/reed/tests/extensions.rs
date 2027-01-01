use super::{FileId, SourceLanguage, completion, execution::details, hover, sources};

#[test]
fn extension_uses_keep_aliases_and_map_arguments_after_the_receiver() {
    let api =
        "module Tools; pub fn Read(who: Client, key: Int): Int => key; pub fn Zero(): Int => 0;";
    let source = "script Client; import extension Tools.{Read as Read};
        fn Get(c: Client): Int => c.Read(1) + Tools.Read(c, 2);";
    let file = FileId(1);
    let view = sources(&[api, source]);
    let at = source.find("Read(1)").unwrap();
    let options = completion(
        view.analysis(),
        file,
        source.find("Read as").unwrap(),
        &|| false,
    )
    .unwrap();
    assert_eq!(
        options.iter().map(|o| &o.label).collect::<Vec<_>>(),
        ["Read"]
    );
    let options = completion(view.analysis(), file, at + 2, &|| false).unwrap();
    let read = options.iter().find(|item| item.label == "Read").unwrap();
    assert!(read.detail.contains("Tools.Read"));
    let item = hover(&view, file, at).unwrap();
    assert_eq!(item.owner_script.as_deref(), Some("Tools"));
    assert!(
        item.details
            .iter()
            .any(|line| line.contains("module function Tools.Read"))
    );
    let direct = hover(&view, file, source.rfind("Read").unwrap()).unwrap();
    assert!(!direct.details.iter().any(|line| line.contains("Extension")));
    let help = super::signature_help(&view, file, source.find('1').unwrap()).unwrap();
    assert_eq!(help.parameters[help.active_parameter], "key: Int");
    let hints = crate::parameter_hints(
        view.analysis(),
        file,
        folio_source::TextRange {
            start: 0,
            end: source.len(),
        },
    );
    assert!(
        !hints
            .iter()
            .any(|h| h.byte == source.find("c.Read").unwrap())
    );
    assert!(hints.iter().any(|h| h.byte == source.find('1').unwrap()));
    let edits = super::rename(&view, file, source.find("Read as").unwrap(), "Lookup").unwrap();
    assert_eq!(edits.len(), 3);
    assert_eq!(edits[2].span.range.start, source.rfind("Read").unwrap());
}

#[test]
fn extension_completion_preserves_property_and_callable_namespaces() {
    let api = "module Tools; pub fn Read(who: Client): Int => 1;";
    let client = "script Client; pub property Score: Int; fn Private(): Int => 0;";
    let source = "script Panel; import extension Tools.{Read as Score, Read as Private};
        fn Use(c: Client): Int => c.Score() + c.Score;";
    let file = FileId(2);
    let view = sources(&[api, client, source]);
    assert!(
        !view.analysis.has_errors(),
        "{:?}",
        view.analysis.diagnostics(file)
    );
    let at = source.find("Score()").unwrap();
    let items = completion(view.analysis(), file, at, &|| false).unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.label == "Score" && item.detail.contains("Tools.Read"))
    );
    assert!(
        items
            .iter()
            .any(|item| item.label == "Score" && item.kind == 10)
    );
    assert!(!items.iter().any(|item| item.label == "Private"));
    assert_eq!(super::definition(&view, file, at).unwrap().file, FileId(0));
    let property = source.rfind("Score").unwrap();
    assert_eq!(
        super::definition(&view, file, property).unwrap().file,
        FileId(1)
    );
}

#[test]
fn extension_completion_recovers_a_parenthesized_nullable_receiver_while_typing() {
    let api = "module Tools; pub fn Read(who: Panel): Int => 1; pub fn Parse(n: Int): Int => n;";
    let source = "script Panel; import extension Tools.{Read as Probe, Parse};
        fn Use(target: Panel?) { ((target))?.P; }";
    let file = FileId(1);
    let view = sources(&[api, source]);
    let at = source.find("P;").unwrap() + 1;
    let items = completion(view.analysis(), file, at, &|| false).unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.label == "Probe" && item.detail.contains("Tools.Read"))
    );
    assert!(!items.iter().any(|item| item.label == "Parse"));
}

#[test]
fn extension_completion_keeps_an_array_property_but_prefers_a_builtin_method() {
    let api = "script Tools; pub global fn Read(items: Int[]): Int => items.Length;";
    let source = "script Panel; import extension Tools.{Read as Length, Read as Find};
        fn Use(items: Int[]): Int => items.Length() + items.Length + items.Find(1);";
    let file = FileId(1);
    let view = sources(&[api, source]);
    assert!(
        !view.analysis.has_errors(),
        "{:?}",
        view.analysis.diagnostics(file)
    );
    let at = source.find("Length()").unwrap();
    let items = completion(view.analysis(), file, at, &|| false).unwrap();
    let extensions: Vec<_> = items
        .iter()
        .filter(|item| item.detail.contains("Tools.Read"))
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(extensions, ["Length"]);
    let item = hover(&view, file, at).unwrap();
    assert!(
        item.details
            .iter()
            .any(|line| line.contains("script global Tools.Read"))
    );
}

#[test]
fn embedded_extension_signatures_follow_each_receiver_and_retain_one_source_definition() {
    let source = "script Panel;
        import extension Numbers.{Min as Lower, Max as Higher};
        import extension Arrays.{FirstOrNone as Head, IsEmpty as Empty};
        fn A(n: Int): Int => n.Lower(2);
        fn B(n: Float): Float => n.Higher(3.5);
        fn C(n: Float): Float => Numbers.Min(n, 4.5);
        fn D(items: Panel[]): Panel? => items.Head();
        fn E(other: Other[]): Other? => other.Head();
        fn F(values: Int[]): Bool => values.Empty();
        fn G(count: Int): Int => count.Higher(1);";
    let file = FileId(0);
    let view = sources(&[source, "script Other;"]);
    assert!(
        !view.analysis.has_errors(),
        "{:?}",
        view.analysis.diagnostics(file)
    );
    for (needle, expected, ty) in [
        ("n.Lower", "Min(value: Int, other: Int): Int", "Int"),
        (
            "n.Higher",
            "Max(value: Float, other: Float): Float",
            "Float",
        ),
        ("count.Higher", "Max(value: Int, other: Int): Int", "Int"),
        (
            "items.Head",
            "FirstOrNone(items: Panel[]?): Panel?",
            "Panel?",
        ),
        (
            "other.Head",
            "FirstOrNone(items: Other[]?): Other?",
            "Other?",
        ),
        ("values.Empty", "IsEmpty(items: Int[]?): Bool", "Bool"),
    ] {
        let (receiver, name) = needle.split_once('.').unwrap();
        let at = source.find(needle).unwrap() + receiver.len() + 1;
        let item = hover(&view, file, at).unwrap();
        assert!(item.declaration.contains(expected), "{item:?}");
        let items = completion(view.analysis(), file, at, &|| false).unwrap();
        let choice = items.iter().find(|item| item.label == name).unwrap();
        assert!(choice.detail.starts_with(ty), "{choice:?}");
        let preview = crate::completion_hover(&view, choice).unwrap();
        assert!(preview.declaration.contains(expected), "{preview:?}");
    }
    let at = source.find("Min(n").unwrap();
    let direct = hover(&view, file, at).unwrap();
    assert!(
        direct
            .declaration
            .contains("Min(value: Float, other: Float): Float"),
        "{direct:?}"
    );
    let declaration = super::definition(&view, file, at).unwrap();
    assert_eq!(
        declaration.file,
        view.analysis.reed_module_file("Numbers").unwrap()
    );
    assert_eq!(
        super::definition(&view, file, source.find("Lower(2)").unwrap()),
        Some(declaration)
    );
    let sig = super::signature_help(&view, file, source.find("3.5").unwrap()).unwrap();
    assert_eq!(sig.parameters[sig.active_parameter], "other: Float");
    assert!(sig.label.contains("Max(value: Float, other: Float): Float"));
}

#[test]
fn an_optional_extension_navigates_to_the_library_and_explains_the_conditional_call() {
    let client = "script Panel; import extension CK.{AsPlayer as Player};
        fn Read(target: Actor?): Actor? => (target)?.Player();";
    let api = "script ObjectReference {} script Actor : ObjectReference {}
        script Game { global native fn GetPlayer(): Actor?; }";
    let view = sources(&[client, api]);
    let note = details(&view, client, "Player()");
    for expected in ["CK.AsPlayer", "skips", "Expanded", "Game.GetPlayer × 1"] {
        assert!(note.contains(expected), "{note}");
    }
    let at = client.find("Player()").unwrap();
    let target = super::definition(&view, FileId(0), at).unwrap();
    assert_eq!(target.file, view.analysis.reed_module_file("CK").unwrap());
    let items = super::completion(view.analysis(), FileId(0), at + 2, &|| false).unwrap();
    let item = items.iter().find(|item| item.label == "Player").unwrap();
    assert!(item.detail.contains("CK.AsPlayer"));
    let preview = crate::completion_hover(&view, item).unwrap();
    assert_eq!(preview.span, Some(target));
    assert!(
        preview
            .details
            .iter()
            .any(|line| line.contains("CK.AsPlayer"))
    );
}

#[test]
fn papyrus_extension_navigation_and_suspension_follow_the_imported_global() {
    let client = "script Panel; import extension Utility.{Wait as Pause};
        fn Read(seconds: Float) { seconds.Pause(); }";
    let api = "ScriptName Utility\nFunction Wait(Float seconds) Global Native\n";
    let view = super::project([
        (client, SourceLanguage::Reed),
        (api, SourceLanguage::default()),
    ]);
    let call = details(&view, client, "Pause()");
    for expected in ["Papyrus global Utility.Wait", "suspend"] {
        assert!(call.contains(expected), "{call}");
    }
    let at = client.find("Pause()").unwrap();
    let target = super::definition(&view, FileId(0), at).unwrap();
    assert_eq!(target.file, FileId(1));
    assert_eq!(target.range.start, api.find("Wait").unwrap());
    let items = super::completion(view.analysis(), FileId(0), at, &|| false).unwrap();
    assert!(
        items
            .iter()
            .any(|item| item.label == "Pause" && item.detail.contains("Utility.Wait"))
    );
}

#[test]
fn a_shared_extension_counts_each_lookup_site_once_per_helper_body() {
    let client = format!(
        "script Panel; import extension Helpers.Has as Check; fn Run(x: Form) {{ {} }}",
        "x.Check();".repeat(15)
    );
    let library = r#"module Helpers;
        form Item: Form = "Example.esp" @ 1;
        pub fn Has(x: Form): Bool => Item == x || Item == x;"#;
    let api = "script Form {} script Game { global native fn GetFormFromFile(id: Int, file: String): Form?; }";
    let view = sources(&[&client, library, api]);
    let note = details(&view, &client, "Check()");
    for expected in [
        "Helpers.Has",
        "Shared helper",
        "Game.GetFormFromFile × 2",
        "control flow",
    ] {
        assert!(note.contains(expected), "{note}");
    }
}
