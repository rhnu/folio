use folio_hir::ExpressionKind;

use super::{FileId, Type, codes, edit, host, valid};

#[test]
fn runtime_names_preserve_dispatch_spelling_and_reference_the_declaration() {
    let parent = "script Base; export fn Refresh() {}";
    let child = "script Listener : Base;
        fn Describe() => nameof(Refresh) + nameof(OnSignal) + stateof(Ready);";
    let part = "impl Listener; export event OnSignal(tag: String) {} state Ready {}";
    let view = host(&[parent, child, part]).view();
    valid(&view);
    assert_eq!(
        view.type_at(FileId(1), child.find("Describe").unwrap()),
        Some(Type::String)
    );
    let script = view.script("Listener").unwrap();
    for (operator, name, file, source) in [
        ("nameof", "Refresh", 0, parent),
        ("nameof", "OnSignal", 2, part),
        ("stateof", "Ready", 2, part),
    ] {
        let name_at = child.find(name).unwrap();
        let declaration = view.definition(FileId(1), name_at).unwrap();
        assert_eq!(declaration.file, FileId(file));
        assert_eq!(declaration.range.start, source.find(name).unwrap());
        let at = name_at - operator.len() - 1;
        let (_, fact) = script.expression_at(FileId(1), at).unwrap();
        let ExpressionKind::Literal(value) = &fact.kind else {
            panic!("expected a literal name");
        };
        assert_eq!(value.spelling(), format!("\"{name}\""));
    }
}

#[test]
fn runtime_names_reject_wrong_namespaces_and_computed_arguments() {
    for (expression, code) in [
        ("nameof(PrivateCallback)", "reed.callback-required"),
        ("nameof(Helper)", "reed.callback-required"),
        ("nameof(StaticCallback)", "reed.callback-required"),
        ("nameof(Count)", "reed.callback-required"),
        ("nameof(onSignal)", "reed.unknown-function"),
        ("stateof(ready)", "reed.unknown-state"),
        ("stateof(Unknown.Ready)", "reed.state-owner"),
        ("stateof(self.Ready)", "reed.state-owner"),
        ("stateof(Listener?.Ready)", "reed.name-argument"),
        ("nameof(Listener.OnSignal)", "reed.name-argument"),
        ("stateof(OnSignal)", "reed.unknown-state"),
        ("nameof(OnSignal())", "reed.name-argument"),
        ("nameof(label = OnSignal)", "reed.name-argument"),
        ("stateof(\"Ready\")", "reed.name-argument"),
        ("stateof(Ready, Ready)", "reed.name-argument"),
        ("nameof()", "reed.name-argument"),
    ] {
        let source = format!(
            "script Listener;
            fn PrivateCallback() {{}}
            pub fn Helper() {{}}
            export global fn StaticCallback() {{}}
            export property Count: Int;
            export event OnSignal() {{}}
            state Ready {{}}
            fn Run() {{ let bad = {expression}; }}"
        );
        let diagnostics = codes(&host(&[&source]).view(), 0);
        assert!(
            diagnostics.iter().any(|id| id == code),
            "{expression}: {diagnostics:?}"
        );
    }
}

#[test]
fn changing_an_empty_state_invalidates_unchanged_references_in_another_script() {
    let mut project = host(&[
        "script Listener; state Ready {} fn Target(): String => stateof(Other.Ready);",
        "script Other; state Ready {}",
    ]);
    valid(&project.view());
    project
        .apply_batch([edit(1, 2, "script Other; state Later {}")])
        .unwrap();
    assert!(
        codes(&project.view(), 0)
            .iter()
            .any(|id| id == "reed.unknown-state")
    );
}
