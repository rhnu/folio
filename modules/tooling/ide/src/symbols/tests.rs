use super::*;
use crate::tests::{file, project};

#[test]
fn papyrus_outline_keeps_inheritance_flags_and_accessor_bodies_separate() {
    let source = "ScriptName Demo Extends Base Hidden\nInt counter\nInt Property Value\n Int Function Get()\n Return 7\n EndFunction\nEndProperty\nAuto State Ready\nEndState\n";
    let language = folio_profiles::SourceLanguage::Papyrus(folio_papyrus::PapyrusDialect::Skyrim);
    let outline = syntax_outline(source, language);
    assert_eq!(outline[0].detail, "Extends Base Hidden");
    let members = &outline[0].children;
    assert_eq!(members[0].detail, "Int");
    assert_eq!(members[0].kind, 8);
    assert_eq!(members[1].detail, "Int");
    assert_eq!(members[1].children[0].name, "Get");
    assert_eq!(members[2].detail, "Auto State");
}

#[test]
fn papyrus_flag_names_keep_their_bound_kind_outside_metadata() {
    let source = "ScriptName Demo Hidden\nBool Property Hidden Auto\nBool Function Check()\n If Hidden\n Return True\n EndIf\n Return Hidden\nEndFunction\n";
    let view = project(&[("Demo", source)]);
    let tokens = semantic_tokens(&view, file(&view, "Demo"));
    let kind = |at| {
        tokens
            .iter()
            .find(|token| token.range.start == at)
            .unwrap()
            .kind
    };
    assert_eq!(
        kind(source.find("Hidden").unwrap()),
        SemanticTokenKind::Keyword
    );
    assert_eq!(kind(source.find("If").unwrap()), SemanticTokenKind::Keyword);
    assert_eq!(
        kind(source.rfind("Hidden").unwrap()),
        SemanticTokenKind::Property
    );
}
