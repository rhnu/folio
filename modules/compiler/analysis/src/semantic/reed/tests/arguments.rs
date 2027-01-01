use folio_hir::ExpressionKind;

use super::{FileId, codes, host, valid};

#[test]
fn shorthand_keeps_source_order_and_resolves_named_slots_after_an_extension_receiver() {
    let api = "ScriptName Api\nInt Function Read(Int seed, Int count, Int extra = 2, Int step = 1) Global Native\n";
    let source = "script S; import extension Api.Read;
        fn Use(seed: Int, step: Int, value: Int): Int => seed.Read(.step, count = value);";
    let view = host(&[source, api]).view();
    valid(&view);
    let script = view.script("S").unwrap();
    let (arguments, defaults) = script
        .expressions()
        .find_map(|(_, expr)| {
            let ExpressionKind::Call {
                arguments,
                parameter_defaults,
                ..
            } = &expr.kind
            else {
                return None;
            };
            Some((arguments, parameter_defaults))
        })
        .unwrap();
    assert_eq!(
        arguments
            .iter()
            .filter_map(|arg| arg.parameter)
            .collect::<Vec<_>>(),
        [0, 3, 1]
    );
    assert!(defaults[2].is_some());
    let dot = source.find(".step").unwrap();
    assert_eq!(view.definition(FileId(0), dot).unwrap().file, FileId(1));
    assert_eq!(
        view.definition(FileId(0), dot + 1).unwrap().range.start,
        source.find("step:").unwrap()
    );
}

#[test]
fn shorthand_checks_the_argument_label_and_value_independently() {
    for (args, expected) in [
        (".count, 2", "reed.argument-order"),
        ("count = 2, .count", "reed.duplicate-argument"),
        (".other", "reed.unknown-argument"),
        (".absent", "reed.unknown-name"),
        (".bad", "reed.type-mismatch"),
    ] {
        let source = format!(
            "script S; fn Send(count: Int = 0, bad: Int = 0, absent: Int = 0);
            fn Use(count: Int, other: Int, bad: String) {{ Send({args}); }}"
        );
        let issues = codes(&host(&[&source]).view(), 0);
        assert_eq!(issues, [expected], "{args}");
    }
    let view = host(&["script S; fn F() { nameof(.F); }"]).view();
    assert_eq!(codes(&view, 0), ["reed.name-argument"]);
}
