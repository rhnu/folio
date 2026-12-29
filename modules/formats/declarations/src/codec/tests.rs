use super::*;
use crate::codec;
#[path = "../../tests/common/support.rs"]
mod common;
use common::sample;

#[test]
fn validated_snapshots_preserve_carrier_and_cache_bytes_across_detached_edits() {
    let mut original = sample();
    original.origin.input_digest = Some("ab".repeat(32));
    let checked = ValidatedBundle::try_from(original.clone()).unwrap();
    let mut editable = checked.shared();
    std::sync::Arc::make_mut(&mut editable).scripts[0]
        .name
        .clear();
    for format in [DeclarationFormat::Json, DeclarationFormat::Binary] {
        assert!(encode(&editable, format).is_err());
        let bytes = checked.encode(format).unwrap();
        assert_eq!(bytes, encode(&original, format).unwrap());
        assert_eq!(ValidatedBundle::decode(&bytes).unwrap(), checked);
    }
    assert!(crate::encode_cache_payload(&editable).is_err());
    let bytes = checked.encode_cache_payload().unwrap();
    assert_eq!(bytes, crate::encode_cache_payload(&original).unwrap());
    assert_eq!(
        ValidatedBundle::decode_cache_payload(&bytes).unwrap(),
        checked
    );

    original.origin.input_digest = None;
    let mixed = checked.clone().without_input_digest();
    assert!(checked.origin.input_digest.is_some());
    assert_eq!(mixed.into_inner(), original);
}

#[test]
fn duplicate_members_identify_source_script_state_and_spelling() {
    let mut bundle = sample();
    let script = &mut bundle.scripts[0];
    script.source.as_mut().unwrap().path = "nested/Model.psc".into();
    let mut duplicate = script.members[0].clone();
    duplicate.name = "rEad".into();
    script.states.push(crate::State {
        name: "Busy".into(),
        documentation: None,
        auto: false,
        members: vec![script.members[0].clone(), duplicate],
    });
    let Err(DecodeError::Invalid { field, reason }) = ValidatedBundle::try_from(bundle) else {
        panic!("expected a duplicate callable");
    };
    assert_eq!(reason, "duplicate member in the same namespace");
    assert!(field.starts_with("scripts[0].states[0].members[1]"));
    assert!(field.contains("nested/Model.psc"));
    assert!(field.contains("Base"));
    assert!(field.contains("Busy"));
    assert!(field.contains("rEad"));
}

#[test]
fn nontrailing_defaults_round_trip_without_changing_the_signature() {
    let bundle = decode(br#"{"format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"fixture"},"scripts":[{"name":"Api","members":[{"name":"Travel","kind":"function","parameters":[{"name":"destination","ty":"Int","default":{"kind":"literal","value":"-1"}},{"name":"driver","ty":"Api"}]}]}]}"#).unwrap();
    for format in [DeclarationFormat::Json, DeclarationFormat::Binary] {
        let decoded = decode(&encode(&bundle, format).unwrap()).unwrap();
        let parameters = decoded.scripts[0].members[0].parameters();
        assert_eq!(parameters.len(), 2);
        assert_eq!(parameters[0].name, "destination");
        assert_eq!(parameters[0].ty, "Int");
        assert_eq!(
            parameters[0].default,
            crate::ParameterDefault::Literal("-1".into())
        );
        assert_eq!(parameters[1].name, "driver");
        assert_eq!(parameters[1].ty, "Api");
        assert_eq!(parameters[1].default, crate::ParameterDefault::Required);
    }
}

#[test]
fn binary_checks_header_hash_truncation_and_trailing_data() {
    let good = encode(&sample(), DeclarationFormat::Binary).unwrap();
    for cutoff in [0, 5, 59, good.len() - 1] {
        assert!(decode(&good[..cutoff]).is_err());
    }
    let mut bad = good.clone();
    bad[28] ^= 1;
    assert!(decode(&bad).is_err());
    let mut bad = good.clone();
    bad[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(decode(&bad).is_err());
    let mut bad = good.clone();
    bad.push(0);
    assert!(decode(&bad).is_err());
    // Even a matching outer length cannot conceal data after the DEFLATE stream.
    let length = (bad.len() - codec::HEADER_SIZE) as u64;
    bad[20..28].copy_from_slice(&length.to_le_bytes());
    assert!(decode(&bad).is_err());
    let mut truncated = good;
    truncated.pop();
    let length = (truncated.len() - codec::HEADER_SIZE) as u64;
    truncated[20..28].copy_from_slice(&length.to_le_bytes());
    assert!(decode(&truncated).is_err());
}

#[test]
fn documentation_round_trips_and_does_not_change_semantic_identity() {
    let mut bundle = sample();
    bundle.scripts[0].documentation = Some("Script docs\nSecond line".into());
    bundle.scripts[0].members[0].documentation = Some("Callable docs".into());
    bundle.scripts[0].states.push(crate::State {
        name: "Busy".into(),
        documentation: Some("State docs".into()),
        auto: false,
        members: vec![],
    });
    let mut without_docs = bundle.clone();
    without_docs.scripts[0].documentation = None;
    without_docs.scripts[0].members[0].documentation = None;
    without_docs.scripts[0].states[0].documentation = None;
    assert_eq!(
        crate::semantic_digest(&bundle),
        crate::semantic_digest(&without_docs)
    );
    for format in [DeclarationFormat::Json, DeclarationFormat::Binary] {
        assert_eq!(decode(&encode(&bundle, format).unwrap()).unwrap(), bundle);
    }
    bundle.scripts[0].documentation = Some("x".repeat(crate::validation::MAX_STRING + 1));
    assert!(validate(&bundle).is_err());
    bundle.scripts[0].documentation = Some("   ".into());
    assert!(validate(&bundle).is_err());
}

#[test]
fn invalid_type_shapes_are_rejected_at_the_declaring_slot() {
    let mut bundle = sample();
    let member = &mut bundle.scripts[0].members[0];
    let crate::MemberData::UnknownCallable { parameters, .. } = &mut member.data else {
        panic!("expected callable");
    };
    parameters[1].ty = "Int[][]".into();
    assert!(matches!(
        ValidatedBundle::decode_cache_payload(&wire::encode(&bundle).unwrap()),
        Err(DecodeError::Invalid { field, .. })
            if field == "scripts[0].members[0].parameters[1].ty"
    ));
    // Use raw serializers to exercise both readers independently of encode's input checks.
    for bytes in [
        serde_json::to_vec(&bundle).unwrap(),
        encode_binary(&bundle).unwrap(),
    ] {
        assert!(matches!(
            decode(&bytes),
            Err(DecodeError::Invalid { field, .. })
                if field == "scripts[0].members[0].parameters[1].ty"
        ));
    }
}

#[test]
fn type_checks_cover_storage_and_state_returns_without_reinterpreting_names() {
    let mut bundle = sample();
    // An external declaration may retain a name that cannot be spelled in source.
    bundle.scripts[0].members[0].name = "\u{212a}ept".into();
    let mut callable = bundle.scripts[0].members.remove(0);
    let crate::MemberData::UnknownCallable { return_type, .. } = &mut callable.data else {
        panic!("expected callable");
    };
    *return_type = Some("None".into());
    bundle.scripts[0].states.push(crate::State {
        name: "Busy".into(),
        documentation: None,
        auto: false,
        members: vec![callable],
    });
    assert!(matches!(
        validate(&bundle),
        Err(DecodeError::Invalid { field, .. })
            if field == "scripts[0].states[0].members[0].return_type"
    ));
    let crate::MemberData::UnknownCallable { return_type, .. } =
        &mut bundle.scripts[0].states[0].members[0].data
    else {
        panic!("expected callable");
    };
    *return_type = None;
    assert!(validate(&bundle).is_ok());
    let crate::MemberData::Property { ty, .. } = &mut bundle.scripts[0].members[0].data else {
        panic!("expected property");
    };
    *ty = "Int[][]".into();
    assert!(matches!(
        validate(&bundle),
        Err(DecodeError::Invalid { field, .. }) if field == "scripts[0].members[0].ty"
    ));
}

#[test]
fn forward_type_references_and_unavailable_defaults_survive_round_trip() {
    let mut bundle = sample();
    let crate::MemberData::UnknownCallable {
        return_type,
        parameters,
        ..
    } = &mut bundle.scripts[0].members[0].data
    else {
        panic!("expected callable");
    };
    *return_type = Some("OtherScript[]".into());
    parameters[0].ty = "OtherScript".into();
    parameters[1].ty = "Int[]".into();
    parameters[1].default = crate::ParameterDefault::Literal("None".into());
    for format in [DeclarationFormat::Json, DeclarationFormat::Binary] {
        let decoded = decode(&encode(&bundle, format).unwrap()).unwrap();
        let member = &decoded.scripts[0].members[0];
        assert_eq!(member.ty(), Some("OtherScript[]"));
        assert_eq!(member.kind(), crate::MemberKind::UnknownCallable);
        assert_eq!(
            member.parameters()[0].default,
            crate::ParameterDefault::Required
        );
        assert_eq!(member.parameters()[1].default.literal(), Some("None"));
        assert_eq!(
            member.parameters()[2].default,
            crate::ParameterDefault::Unknown
        );
    }
}
