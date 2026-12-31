use super::*;

#[test]
fn declaration_names_distinguish_keyword_flag_and_type_positions() {
    let dialect = PapyrusDialect::Skyrim;
    for keyword in dialect.keywords() {
        assert!(
            !dialect.is_identifier(&keyword.to_ascii_uppercase()),
            "{keyword}"
        );
    }
    assert!(dialect.is_identifier("Hidden"));
    assert!(dialect.is_identifier("Conditional"));
    assert!(dialect.is_identifier("Guard"));
    assert!(dialect.is_identifier("_slot2"));
    for invalid in ["", "9slot", " name", "A:B", "Bool", "tRuE", "nONE", "Int[]"] {
        assert!(!dialect.is_identifier(invalid), "{invalid}");
    }
}

#[test]
fn declaration_types_keep_spelling_and_allow_only_one_dimension() {
    let dialect = PapyrusDialect::Skyrim;
    assert_eq!(dialect.type_shape("InT"), Some(("InT", false)));
    assert_eq!(dialect.type_shape("Actor[]"), Some(("Actor", true)));
    assert_eq!(dialect.type_shape("String[]"), Some(("String", true)));
    for invalid in ["[]", "None", "None[]", "Int[][]", "Actor[1]", "EndEvent[]"] {
        assert_eq!(dialect.type_shape(invalid), None, "{invalid}");
    }
}

#[test]
fn targets_and_declaration_profiles_select_the_same_dialect() {
    let target = crate::TargetProfile::from_name("Skyrim-SE").unwrap();
    let dialect = target.abi.papyrus_dialect();
    assert_eq!(
        PapyrusDialect::from_declaration_profile("papyrus-skyrim"),
        Some(dialect)
    );
    assert_eq!(PapyrusDialect::from_declaration_profile("skyrim"), None);
    assert!(target.accepts(dialect));
    assert_eq!(crate::TargetProfile::from_name("skyrim"), None);
}
