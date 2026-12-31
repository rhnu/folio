use std::{collections::BTreeMap, sync::Arc};

use super::command_fingerprint;
use crate::tests::support;

#[test]
fn build_identity_uses_the_effective_settings_even_when_tables_are_omitted() {
    let key = |settings: &str| {
        let mut loaded = support::fixture("ScriptName A\n", "A");
        loaded.root.manifest = folio_project_resolve::manifest::parse(
            "folio.toml",
            &format!("[package]\nname='app'\nversion='1'\n[paths]\nsource='src'\n{settings}"),
        )
        .unwrap();
        command_fingerprint(&loaded.resolve().unwrap(), "compiler", &[])
    };
    let default = key("");
    assert_eq!(
        default,
        key(
            "[build]\ntarget='Skyrim-SE'\ndebug-info=true\n[languages.papyrus]\nfill-missing-arguments=false"
        )
    );
    assert_ne!(default, key("[build]\ndebug-info=false"));
    let reed = key("[experimental]\nreed=true");
    assert_ne!(default, reed);
    assert_eq!(reed, key("[languages.reed]\n[experimental]\nreed=true"));
    assert_eq!(
        reed,
        key("[languages.reed]\nskse=false\n[experimental]\nreed=true")
    );
    assert_ne!(
        reed,
        key("[languages.reed]\nskse=true\n[experimental]\nreed=true")
    );
}

#[test]
fn only_selected_dependency_apis_affect_artifact_identity() {
    let key = |changed: Option<&str>| {
        let mut loaded = support::fixture("ScriptName Sky\n", "Sky");
        let mut bundle = support::declarations();
        if let Some(name) = changed {
            let script = bundle
                .scripts
                .iter_mut()
                .find(|script| script.name == name)
                .unwrap();
            script.parent = Some("Base".into());
        }
        support::add_declarations(&mut loaded, "api", bundle);
        command_fingerprint(&loaded.resolve().unwrap(), "compiler", &[])
    };
    let original = key(None);
    assert_eq!(original, key(Some("Sky")));
    assert_ne!(original, key(Some("Actor")));
}

#[test]
fn only_documentation_emitted_by_the_current_build_affects_its_key() {
    let key = |text: &str, api_doc: &str| {
        let mut loaded = support::fixture(text, "Sky");
        let mut bundle = support::declarations();
        let actor = bundle
            .scripts
            .iter_mut()
            .find(|script| script.name == "Actor")
            .unwrap();
        actor.documentation = Some(api_doc.into());
        support::add_declarations(&mut loaded, "api", bundle);
        command_fingerprint(&loaded.resolve().unwrap(), "compiler", &[])
    };
    let text = "ScriptName Sky\n{ Original }\n";
    let original = key(text, "Actor docs");
    assert_ne!(
        original,
        key("ScriptName Sky\n{ Replaced }\n", "Actor docs")
    );
    assert_eq!(original, key(text, "Revised actor docs"));
}

#[test]
fn identity_follows_the_revision_and_target_limits() {
    let loaded = support::fixture("ScriptName Sky\n", "Sky");
    let path = loaded.source_inputs[0].canonical_path.clone();
    let disk = loaded.clone().resolve().unwrap();
    let original = command_fingerprint(&disk, "compiler", &[]);
    let updated = disk
        .with_overlays(BTreeMap::from([(
            path,
            Arc::from("ScriptName Sky\nInt value = 1\n"),
        )]))
        .unwrap();
    assert_ne!(original, command_fingerprint(&updated, "compiler", &[]));
    assert_eq!(original, command_fingerprint(&disk, "compiler", &[]));

    let mut changed = loaded;
    changed.root.manifest.compilation.target.max_array_length = 64;
    assert_ne!(
        original,
        command_fingerprint(&changed.resolve().unwrap(), "compiler", &[])
    );
}

#[test]
fn non_emitting_reed_source_edits_invalidate_the_artifact_cache() {
    let disk = crate::tests::with_reed_sources(&[
        ("Bundle", "script Main {}"),
        ("Behavior", "impl Main; fn Cost(): Int => 1;"),
        ("Tools", "module Tools; pub inline fn Level(): Int => 1;"),
    ]);
    let before = command_fingerprint(&disk, "compiler", &[]);
    for input in &disk.loaded().source_inputs[2..] {
        let buffers = BTreeMap::from([(
            input.canonical_path.clone(),
            Arc::from(input.text.replace('1', "2")),
        )]);
        let edited = disk.with_overlays(buffers).unwrap();
        assert_eq!(edited.metadata(), disk.metadata());
        assert_ne!(command_fingerprint(&edited, "compiler", &[]), before);
    }
}

#[test]
fn target_decisions_use_script_identity_and_offsets_independent_of_file_ids() {
    use folio_profiles::Feature;
    use folio_source::{FileId, SourceSpan, TextRange};
    let project = support::fixture("ScriptName Sky\n", "Sky")
        .resolve()
        .unwrap();
    let key = |file, name: &str, path: &str, feature| {
        let decision = folio_skyrim_ir::Decision {
            selection: project.context().target.abi.select(feature).unwrap(),
            source: SourceSpan {
                file: FileId(file),
                range: TextRange { start: 11, end: 14 },
            },
        };
        command_fingerprint(
            &project,
            "compiler",
            &[super::DecisionKey::new(name, path, &decision)],
        )
    };
    let original = key(1, "sky", "src/First.reed", Feature::StateMethods);
    assert_eq!(
        original,
        key(9, "sky", "src/First.reed", Feature::StateMethods)
    );
    assert_ne!(
        original,
        key(1, "sky", "src/Second.reed", Feature::StateMethods)
    );
    assert_ne!(
        original,
        key(1, "other", "src/First.reed", Feature::StateMethods)
    );
    assert_ne!(
        original,
        key(1, "sky", "src/First.reed", Feature::ParentDispatch)
    );
}
