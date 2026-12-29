use folio_format_declarations::MemberKind;
use folio_format_pex::{PexHeader, PexObject, PexParameter, PexProperty, PexValue, PexVariable};

use super::*;

#[test]
fn automatic_property_storage_uses_ascii_name_identity_across_string_ids() {
    let mut file = PexFile::default();
    let empty = file.intern("").unwrap();
    let int = file.intern("Int").unwrap();
    let object = PexObject {
        name: file.intern("Demo").unwrap(),
        parent_class_name: empty,
        documentation_string: empty,
        user_flags: 0,
        auto_state_name: empty,
        variables: ["Backing", "Bac\u{212a}ing"]
            .into_iter()
            .map(|name| PexVariable {
                name: file.intern(name).unwrap(),
                type_name: int,
                user_flags: 0,
                default_value: PexValue::None,
            })
            .collect(),
        properties: vec![PexProperty {
            name: file.intern("Value").unwrap(),
            type_name: int,
            documentation_string: empty,
            user_flags: 0,
            is_readable: true,
            is_writable: true,
            is_auto: true,
            auto_var: Some(file.intern("BACKING").unwrap()),
            read_function: None,
            write_function: None,
        }],
        states: vec![],
    };
    let script = project_pex_object(&file, &object).unwrap();
    assert_eq!(
        script
            .members
            .iter()
            .map(|m| (m.name.as_str(), m.kind()))
            .collect::<Vec<_>>(),
        [
            ("Bac\u{212a}ing", MemberKind::Variable),
            ("Value", MemberKind::Property)
        ]
    );
}

#[test]
fn parameter_names_are_restored_only_from_unambiguous_folio_slots() {
    let mut file = PexFile::new(PexHeader::skyrim(0, "Demo.psc", "", ""));
    let function = PexFunction {
        name: file.intern("Run").unwrap(),
        return_type_name: file.intern("NONE").unwrap(),
        documentation_string: file.intern("").unwrap(),
        user_flags: 0,
        is_global: false,
        is_native: false,
        parameters: [
            "::folio_arg0_amount_value",
            "::folio_arg1",
            "::folio_arg42_wrong",
            "::folio_arg3_If",
            "Plain",
        ]
        .into_iter()
        .map(|name| PexParameter {
            name: file.intern(name).unwrap(),
            type_name: file.intern("Int").unwrap(),
        })
        .collect(),
        locals: vec![],
        instructions: vec![],
    };
    let api = callable(&file, &function).unwrap();
    assert_eq!(
        api.parameters()
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        [
            "amount_value",
            "::folio_arg1",
            "::folio_arg42_wrong",
            "::folio_arg3_If",
            "Plain"
        ],
    );
}

#[test]
fn native_no_result_signatures_retain_only_the_facts_present_in_pex() {
    let mut file = PexFile::new(PexHeader::skyrim(0, "Demo.psc", "", ""));
    let function = PexFunction {
        name: file.intern("Run").unwrap(),
        return_type_name: file.intern("NONE").unwrap(),
        documentation_string: file.intern("").unwrap(),
        user_flags: 0,
        is_global: false,
        is_native: true,
        parameters: vec![PexParameter {
            name: file.intern("source").unwrap(),
            type_name: file.intern("Quest").unwrap(),
        }],
        locals: vec![],
        instructions: vec![],
    };
    let api = callable(&file, &function).unwrap();
    assert_eq!(api.kind(), MemberKind::UnknownCallable);
    assert!(api.is_native());
    assert_eq!(api.ty(), None);
    assert_eq!(api.parameters()[0].default, ParameterDefault::Unknown);
}
