use super::*;

fn selection() -> SuccessRecord {
    let package = PackageId {
        name: "app".into(),
        version: Some("1".into()),
        source: SourceId::Project,
    };
    let unit_id = plan::unit_id(&package, "skyrim-se", "dev");
    SuccessRecord {
        schema: 2,
        output: "Scripts".into(),
        units: vec![UnitRecord {
            generation: format!("{unit_id}/generations/g1234-abc-0"),
            unit_id,
            package: "app".into(),
            package_version: "1".into(),
            package_source: serde_json::json!({"source_kind":"project"}),
            target: "skyrim-se".into(),
            profile: "dev".into(),
            fingerprint: "a".repeat(64),
            clean_decisions: None,
            artifacts: vec![ArtifactRecord {
                kind: "pex".into(),
                path: "Foo.pex".into(),
                digest: "0".repeat(64),
                format: "pex-3.2-skyrim-se".into(),
                script: "foo".into(),
                source_package: "app".into(),
                source_path: "Src/Foo.psc".into(),
            }],
        }],
        external_requirements: vec![],
    }
}

#[test]
fn multiple_folio_artifacts_can_share_a_primary_file_but_psc_keeps_its_stem() {
    let mut record = selection();
    let first = &mut record.units[0].artifacts[0];
    first.source_path = "Src/Set.FOLIO".into();
    let mut second = first.clone();
    second.path = "Bar.pex".into();
    second.script = "bar".into();
    record.units[0].artifacts.push(second);
    assert!(valid_index(&record));
    for source in ["Src/Set.psc", "../Src/Set.folio", "Src/Set.txt"] {
        record.units[0].artifacts[0].source_path = source.into();
        assert!(!valid_index(&record));
    }
}

#[test]
fn ownership_requires_a_consistent_record_even_without_generation_bytes() {
    let record = selection();
    assert!(valid_index(&record));
    let mut invalid = record.clone();
    invalid.output = "Build/D:/Scripts".into();
    assert!(!valid_index(&invalid));
    let mut invalid = record.clone();
    invalid.schema += 1;
    assert!(!valid_index(&invalid));
    let mut invalid = record.clone();
    invalid.units[0].package_version = "2".into();
    assert!(!valid_index(&invalid));
    let mut invalid = record.clone();
    invalid.units[0].generation.push_str("/../other");
    assert!(!valid_index(&invalid));
    let mut invalid = record.clone();
    invalid.units[0].artifacts[0].path = "Other.pex".into();
    assert!(!valid_index(&invalid));
    let mut invalid = record.clone();
    invalid.units[0].artifacts[0].digest.truncate(1);
    assert!(!valid_index(&invalid));
    let mut invalid = record;
    let mut duplicate = invalid.units[0].artifacts[0].clone();
    duplicate.path = "foo.pex".into();
    duplicate.source_path = "Src/foo.psc".into();
    invalid.units[0].artifacts.push(duplicate);
    assert!(!valid_index(&invalid));
}
