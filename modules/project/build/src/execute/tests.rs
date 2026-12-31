use folio_project_model::{PackageId, SourceId};

use super::*;
use crate::{
    output::ArtifactRecord,
    plan::{BuildUnit, PlannedScript},
};

#[test]
fn reed_library_expands_the_guard_without_a_new_script_or_helper_call() {
    use folio_skyrim_ir::Op;
    let source = "script ObjectReference {}
        script Actor : ObjectReference {}
        script Game { global native fn GetPlayer(): Actor?; }
        script Demo {
            global native fn Subject(): ObjectReference?;
            export global fn MatchPlayer(): Actor? => CK.AsPlayer(Subject());
        }";
    let project = crate::tests::with_reed_sources(&[("Demo", source)]);
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let target = target_plan(&snapshot, None, &|| false).unwrap();
    target.decision_keys(snapshot.view()).unwrap();
    assert!(
        target
            .scripts
            .values()
            .all(|(_, script)| script.name != "CK")
    );
    let (_, demo) = target
        .scripts
        .values()
        .find(|(_, script)| script.name == "Demo")
        .unwrap();
    let function = demo
        .functions
        .iter()
        .find(|f| f.name == "MatchPlayer")
        .unwrap();
    let calls = function
        .blocks
        .iter()
        .enumerate()
        .flat_map(|(i, block)| {
            block
                .instructions
                .iter()
                .filter_map(move |op| match &op.op {
                    Op::CallStatic { script, name, .. } => {
                        Some((i, script.as_str(), name.as_str()))
                    },
                    _ => None,
                })
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_eq!((calls[0].1, calls[0].2), ("Demo", "Subject"));
    assert_eq!((calls[1].1, calls[1].2), ("Game", "GetPlayer"));
    assert_ne!(calls[0].0, calls[1].0);
}

#[test]
fn emission_errors_preserve_warnings_from_the_same_target_plan() {
    let source = format!(
        "ScriptName Root\nFunction Take(Int n)\nEndFunction\nFunction Run()\n{} Take()\nEndFunction\n",
        "\n".repeat(usize::from(u16::MAX)),
    );
    let mut loaded = crate::tests::support::fixture(&source, "Root");
    loaded.root.manifest.compilation.fill_missing_arguments = true;
    let project = loaded.resolve().unwrap();
    let snapshot = ProjectAnalysis::new().sync_project(&project).unwrap();
    let plan = plan::project_plan(&project).unwrap();
    let target = target_plan(&snapshot, Some(plan), &|| false).unwrap();
    let context = BuildContext {
        snapshot: &snapshot,
        debug_info: true,
        target: &target,
        command_key: "key",
        clean_decisions: None,
        cache_root: Path::new("unused"),
        cancelled: &AtomicBool::new(false),
    };
    let Err(BuildError::Diagnostics(issues)) = context.generate_artifacts(&target.project.units[0])
    else {
        panic!("a source line beyond the PEX debug range must fail emission");
    };
    assert!(
        issues
            .issues
            .iter()
            .any(|issue| issue.code == "semantic.argument-defaulted")
    );
    assert!(issues.issues.iter().any(|issue| issue.code == "pex.debug"));
}

#[test]
fn a_semantic_error_in_a_non_emitting_file_prevents_artifact_generation() {
    for body in [
        "impl First; fn Fail() { Missing(); }",
        "module Unused; pub fn Fail() { Missing(); }",
    ] {
        let project = crate::tests::with_reed_sources(&[
            ("Bundle", "script First {} script Second {}"),
            ("Behavior", body),
        ]);
        let snapshot = crate::ProjectAnalysis::new()
            .sync_project(&project)
            .unwrap();
        let Err(BuildError::Diagnostics(issues)) = target_plan(&snapshot, None, &|| false) else {
            panic!("an invalid project must stop before generating any artifacts");
        };
        assert!(
            issues
                .issues
                .iter()
                .any(|issue| issue.severity == Severity::Error
                    && issue.primary.is_some_and(|span| {
                        let source = &snapshot.view().sources[&span.file];
                        source.display_path == "src/Behavior.reed"
                            && &source.text[span.range.start..span.range.end] == "Missing"
                    })),
            "{issues:?}"
        );
    }
}

fn fixture() -> (ProjectPlan, UnitRecord) {
    let package = PackageId {
        name: "app".into(),
        version: Some("1".into()),
        source: SourceId::Project,
    };
    let script = PlannedScript {
        script: "sky".into(),
        source_path: "src/Sky.psc".into(),
        package: package.clone(),
        artifact_path: "Sky.pex".into(),
    };
    let plan = ProjectPlan {
        schema: 5,
        root: package.clone(),
        output: "Scripts".into(),
        units: vec![BuildUnit {
            id: "abc".into(),
            package,
            target: "skyrim-se".into(),
            format: "pex-3.2-skyrim-se".into(),
            scripts: vec![script],
        }],
        external_requirements: vec![],
    };
    let record = UnitRecord {
        unit_id: "abc".into(),
        package: "app".into(),
        package_version: "1".into(),
        package_source: serde_json::json!({"source_kind":"project"}),
        target: "skyrim-se".into(),
        recorded_profile: None,
        fingerprint: "key".into(),
        clean_decisions: None,
        generation: "abc/generations/g123-abc-0".into(),
        artifacts: vec![ArtifactRecord {
            kind: "pex".into(),
            path: "Sky.pex".into(),
            digest: "digest".into(),
            format: "pex-3.2-skyrim-se".into(),
            script: "sky".into(),
            source_package: "app".into(),
            source_path: "src/Sky.psc".into(),
        }],
    };
    (plan, record)
}

#[test]
fn a_matching_pex_name_does_not_authorize_reuse_from_another_reed_primary() {
    let (mut plan, mut unit) = fixture();
    plan.units[0].scripts[0].source_path = "src/Bundle.reed".into();
    unit.artifacts[0].source_path = "src/Bundle.reed".into();
    unit.fingerprint = unit_fingerprint("key", &plan.units[0]);
    let mut previous = prepare_success(&plan, vec![unit], false).unwrap();
    assert!(plan.matches_output(&previous, "key"));
    previous.units[0].artifacts[0].source_path = "src/Other.reed".into();
    assert!(!plan.matches_output(&previous, "key"));
}

#[test]
fn early_reuse_requires_clean_decisions_bound_to_the_current_inputs_and_plan() {
    let (mut plan, mut unit) = fixture();
    let inputs = blake3::hash(b"all semantic inputs").to_hex().to_string();
    let decisions = fingerprint::decision_key(&[]);
    let command = fingerprint::command_key(&inputs, &decisions);
    unit.fingerprint = unit_fingerprint(&command, &plan.units[0]);
    let mut previous = prepare_success(&plan, vec![unit], false).unwrap();
    assert!(!plan.matches_clean_build(&previous, &inputs));
    previous.units[0].clean_decisions = Some(decisions.clone());
    assert!(plan.matches_clean_build(&previous, &inputs));
    assert!(!plan.matches_clean_build(&previous, "different inputs"));
    previous.units[0].clean_decisions = Some(blake3::hash(b"other").to_hex().to_string());
    assert!(!plan.matches_clean_build(&previous, &inputs));
    previous.units[0].clean_decisions = Some(decisions);
    plan.units[0].scripts[0].source_path = "src/Other.reed".into();
    assert!(!plan.matches_clean_build(&previous, &inputs));
}

#[test]
fn cached_pex_metadata_keeps_the_generation_digest_without_embedding_the_payload() {
    let (plan, mut unit) = fixture();
    let payload = b"compiled payload";
    let mut expected = unit.artifacts.remove(0);
    expected.digest = blake3::hash(payload).to_hex().to_string();
    let target = &plan.units[0];
    let artifact = PreparedArtifact::pex(&target.scripts[0], &target.format, payload.to_vec());
    assert_eq!(
        serde_json::to_value(&artifact).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    let (record, bytes) = artifact.into_parts();
    assert_eq!(record, expected);
    assert_eq!(bytes, payload);
}

#[test]
fn publication_requires_exact_completed_selection_and_no_cancellation() {
    let (plan, unit) = fixture();
    assert!(matches!(
        prepare_success(&plan, vec![], false),
        Err(BuildError::InvalidSelection(_))
    ));
    assert!(matches!(
        prepare_success(&plan, vec![unit.clone()], true),
        Err(BuildError::Cancelled)
    ));
    let mut wrong = unit.clone();
    wrong.artifacts[0].source_path = "src/Other.psc".into();
    assert!(matches!(
        prepare_success(&plan, vec![wrong], false),
        Err(BuildError::InvalidSelection(_))
    ));
    let complete = prepare_success(&plan, vec![unit.clone()], false).unwrap();
    assert_eq!(complete.units, vec![unit]);
}

#[test]
fn reused_artifacts_record_current_dependency_provenance() {
    let (mut plan, unit) = fixture();
    let current_source = SourceId::Dependency {
        index: 0,
        kind: folio_project_model::DependencyKind::Decl,
        path: "new/api.fdecl".into(),
        digest: "semantic-api".into(),
    };
    plan.external_requirements
        .push(folio_project_model::ExternalRequirement {
            package: PackageId {
                name: "api".into(),
                version: None,
                source: SourceId::Dependency {
                    index: 0,
                    kind: folio_project_model::DependencyKind::Decl,
                    path: "old/api.json".into(),
                    digest: "semantic-api".into(),
                },
            },
            target: "skyrim-se".into(),
            abi: "papyrus-skyrim".into(),
            reason: "runtime API".into(),
        });
    let previous = prepare_success(&plan, vec![unit], false).unwrap();
    plan.external_requirements[0].package.source = current_source.clone();
    let refreshed = prepare_success(&plan, previous.units.clone(), false).unwrap();
    assert_eq!(refreshed.units, previous.units);
    assert_ne!(
        refreshed.external_requirements,
        previous.external_requirements
    );
    assert_eq!(
        refreshed.external_requirements[0].package_source,
        serde_json::to_value(current_source).unwrap()
    );
    assert_eq!(refreshed.external_requirements[0].package_version, None);
}
