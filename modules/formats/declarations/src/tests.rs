use super::*;

const NULLABILITY: &str = r#"{
    "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim","origin":{"source":"test"},
    "scripts":[{"name":"Api","members":[{"name":"Get","kind":"function","native":true,
        "return_type":"Actor[]","parameters":[{"name":"who","ty":"Actor"}],
        "nullability":{"source":"SDK manual","version":"2.1","result":{"nullable":false,"element_nullable":true},
            "parameters":{"who":{"nullable":false}}}
    },{"name":"Plain","kind":"function"}]}]
}"#;

#[test]
fn supplemental_reference_contracts_survive_both_carriers_and_the_cache() {
    let bundle = decode(NULLABILITY.as_bytes()).unwrap();
    for format in [DeclarationFormat::Binary, DeclarationFormat::Json] {
        let bytes = encode(&bundle, format).unwrap();
        assert_eq!(decode(&bytes).unwrap(), bundle);
    }
    assert_eq!(
        decode_cache_payload(&encode_cache_payload(&bundle).unwrap()).unwrap(),
        bundle
    );
    let changed = decode(
        NULLABILITY
            .replace("nullable\":false", "nullable\":true")
            .as_bytes(),
    )
    .unwrap();
    assert_ne!(semantic_digest(&bundle), semantic_digest(&changed));
    let mut plain = bundle.clone();
    plain.scripts[0].members[0].nullability = None;
    assert_ne!(semantic_digest(&plain), semantic_digest(&bundle));
}

#[test]
fn supplemental_contracts_require_evidence_and_applicable_reference_slots() {
    for (before, after) in [
        ("SDK manual", " "),
        ("2.1", ""),
        ("Actor[]", "Actor"),
        ("Actor[]", "Int[]"),
        ("\"ty\":\"Actor\"", "\"ty\":\"Int\""),
        ("\"name\":\"who\"", "\"name\":\"Who\""),
        (
            "\"ty\":\"Actor\"",
            r#""ty":"Actor","default":{"kind":"literal","value":"None"}"#,
        ),
        ("\"kind\":\"function\"", "\"kind\":\"unknown-callable\""),
        ("\"element_nullable\"", "\"elements\""),
    ] {
        let input = NULLABILITY.replacen(before, after, 1);
        assert!(decode(input.as_bytes()).is_err(), "{input}");
    }
}

#[test]
fn local_payload_keeps_source_and_documentation_and_rejects_truncation() {
    let bundle = decode(br#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim",
        "origin":{"source":"api"},
        "scripts":[{"name":"Demo","documentation":"Read me","source":{"path":"Demo.psc","line":1,"column":1}}]
    }"#).unwrap();
    let mut bytes = encode_cache_payload(&bundle).unwrap();
    assert_eq!(decode_cache_payload(&bytes).unwrap(), bundle);
    bytes.pop();
    assert!(decode_cache_payload(&bytes).is_err());
}

#[test]
fn api_digest_preserves_the_normalized_carrier_identity() {
    // This bundle already has canonical order and no provenance. Its ordinary
    // serialization is the input used by existing artifact fingerprints.
    let mut bundle: DeclarationBundle = serde_json::from_str(
        r#"{
        "format":"folio-declarations","schema":2,"profile":"papyrus-skyrim",
        "origin":{"source":""},
        "scripts":[
            {"name":"alpha","flags":["Hidden","Native"],"imports":["A","b"],
             "members":[{"name":"Add","kind":"function","parameters":[{"name":"n","ty":"Int"}]},
                        {"name":"Size","kind":"variable","ty":"Int"}],
             "states":[{"name":"Busy","members":[{"name":"Add","kind":"function"}]},
                       {"name":"Idle"}]},
            {"name":"Zulu","parent":"alpha"}
        ]}"#,
    )
    .unwrap();
    let expected = blake3::hash(&serde_json::to_vec(&bundle).unwrap())
        .to_hex()
        .to_string();
    bundle.origin.source = "local".into();
    let script = &mut bundle.scripts[0];
    script.documentation = Some("Notes".into());
    script.states[0].members[0].documentation = Some("Native call".into());
    script.members.reverse();
    script.imports.reverse();
    script.flags.reverse();
    script.states.reverse();
    bundle.scripts.reverse();
    assert_eq!(semantic_digest(&bundle), expected);
}

#[test]
fn selected_api_identity_tracks_only_visible_signatures() {
    let mut bundle = decode(
        br#"{
        "format": "folio-declarations", "schema": 2, "profile": "papyrus-skyrim",
        "origin": {"source":"fixture"},
        "scripts": [
            {"name": "Other", "members": [{"name": "Read", "kind": "function"}]},
            {"name": "Selected", "members": [{"name": "Read", "kind": "function"}]}
        ]
    }"#,
    )
    .unwrap();
    let visible = |script: &Script| script.name == "Selected";
    let selected = selected_semantic_digest(&bundle, visible);
    let whole = semantic_digest(&bundle);
    bundle.scripts[0].members[0].name = "Write".into();
    assert_ne!(semantic_digest(&bundle), whole);
    assert_eq!(selected_semantic_digest(&bundle, visible), selected);

    bundle.scripts.remove(0);
    assert_eq!(semantic_digest(&bundle), selected);
    bundle.scripts[0].members[0].name = "Write".into();
    assert_ne!(selected_semantic_digest(&bundle, visible), selected);
}
