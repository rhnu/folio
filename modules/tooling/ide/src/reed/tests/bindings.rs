use super::{FileId, completion, hover, semantic_tokens, sources};
use crate::SemanticTokenKind;

#[test]
fn checked_array_reads_and_conditional_loops_explain_their_bindings() {
    let source = "script S; fn Inspect(xs: S[]) {
        for let (i, actor) in xs { let item = xs?[i] ?? actor; }
    }";
    let view = sources(&[source]);
    let file = FileId(0);
    for token in ["?[", "] ??", "for", "let ("] {
        let help = hover(&view, file, source.find(token).unwrap()).unwrap();
        assert!(help.language.unwrap().example.is_some());
    }
    let actor = source.rfind("actor").unwrap();
    let def = super::definition(&view, file, actor).unwrap();
    assert_eq!(def.range.start, source.find("actor").unwrap());
    assert!(
        !hover(&view, file, actor)
            .unwrap()
            .declaration
            .contains("S?")
    );
}

#[test]
fn array_match_slots_navigate_as_constants_discards_and_arm_local_bindings() {
    let source = "script S;
        enum Action: Int { NoneSet = 0, Lethal = 1 }
        fn Clear();
        fn Read(xs: Int[]?, arg: Int): Int {
            const Code = 2;
            match xs {
                [Action.Lethal] => 1,
                [(Code)] => 2,
                [_, first, .., last] => first + last,
                _ => arg,
            }
        }";
    let file = FileId(0);
    let view = sources(&[source]);
    assert!(!view.analysis().has_errors());
    let options = |needle: &str| {
        completion(view.analysis(), file, source.find(needle).unwrap(), &|| {
            false
        })
        .unwrap()
    };
    let has = |needle: &str, name: &str| options(needle).iter().any(|item| item.label == name);
    assert!(has("Lethal]", "NoneSet"));
    assert!(has("_, first", "_") && !has("_, first", ".."));
    assert!(has("Action.Lethal", ".."));
    assert!(has("_, first", "arg") && !has("_, first", "Clear"));
    assert!(has("first +", "last") && !has("arg,", "last"));
    for (needle, insertion) in [("_, first", "(Code)"), ("Code)]", "Code")] {
        let items = options(needle);
        let constant = items.iter().find(|item| item.label == "Code").unwrap();
        assert_eq!(constant.insert_text, insertion);
        let parameter = items.iter().find(|item| item.label == "arg").unwrap();
        assert_eq!(parameter.insert_text, insertion.replace("Code", "arg"));
    }
    let read = source.find("first +").unwrap();
    let info = hover(&view, file, read).unwrap();
    assert_eq!(info.declaration, "[_, first, .., last]");
    assert_eq!(info.type_info.unwrap().value(), "Int");
    for name in ["Lethal", "Code", "first"] {
        let at = source.rfind(name).unwrap();
        assert_eq!(
            super::definition(&view, file, at).unwrap().range.start,
            source.find(name).unwrap()
        );
        assert_eq!(super::rename(&view, file, at, "Changed").unwrap().len(), 2);
    }
    let ignored = source.find("_, first").unwrap();
    assert!(
        semantic_tokens(&view, file).iter().any(|token| {
            token.range.start == ignored && token.kind == SemanticTokenKind::Keyword
        })
    );
    assert_ne!(
        hover(&view, file, ignored).unwrap().documentation,
        hover(&view, file, source.rfind('_').unwrap())
            .unwrap()
            .documentation
    );
    let empty = source.find("();").unwrap() + 2;
    assert!(
        hover(&view, file, empty)
            .unwrap()
            .documentation
            .unwrap()
            .contains("no result")
    );
}

#[test]
fn alternative_declarations_share_navigation_in_the_guard_and_body() {
    let source = "script S;
        fn Pick(items: S[], player: S): S? => match items {
            [(player), other] | [other, (player)] if other != none => other,
            _ => none,
        };";
    let view = sources(&[source]);
    assert!(!view.analysis().has_errors());
    let file = FileId(0);
    let guard = source.find("other !=").unwrap();
    let options = |byte| completion(view.analysis(), file, byte, &|| false).unwrap();
    assert!(options(guard).iter().any(|item| item.label == "other"));
    assert!(
        !options(source.rfind("none").unwrap())
            .iter()
            .any(|item| item.label == "other")
    );
    for (name, count) in [("other", 4), ("player", 3)] {
        let at = source.rfind(name).unwrap();
        assert_eq!(
            super::definition(&view, file, at).unwrap().range.start,
            source.find(name).unwrap()
        );
        assert_eq!(
            super::rename(&view, file, at, "Changed").unwrap().len(),
            count
        );
    }
    let info = hover(&view, file, source.find("if other").unwrap()).unwrap();
    assert!(info.documentation.unwrap().contains("guard"));
}

#[test]
fn guard_keywords_and_bindings_use_their_own_help_and_success_scopes() {
    let source = "script S; fn Use(input: S?) {
        guard let item = input, item != self else { return; }
        item;
    }";
    let view = sources(&[source]);
    let file = FileId(0);
    let at = |text: &str| source.find(text).unwrap();
    for text in ["guard", "let", "= input"] {
        assert_eq!(hover(&view, file, at(text)).unwrap().declaration, "guard");
    }
    let options = completion(view.analysis(), file, at("guard") + 3, &|| false).unwrap();
    assert!(
        options
            .iter()
            .any(|item| item.label == "guard" && item.documentation.is_some())
    );
    let visible = |text: &str| {
        completion(view.analysis(), file, at(text), &|| false)
            .unwrap()
            .iter()
            .any(|item| item.label == "item")
    };
    assert!(visible("item !="));
    assert!(!visible("return;"));
    assert!(visible("item;"));
    assert_eq!(
        hover(&view, file, at("item;")).unwrap().declaration,
        "let item"
    );
}
