use folio_project_model::{
    DeclarationLocation, DeclaredScript, LoadedDependency, LoadedRoot, SourceFile,
};

use super::{
    super::{FolioHome, WatchPlan},
    *,
};

pub(super) fn project() -> LoadedProject {
    let manifest=crate::manifest::parse("folio.toml",
        "[package]\nname='demo'\nversion='0.1.0'\n[languages.papyrus]\ndialect='skyrim'\nextensions=['psc']\n[build]\ntarget='skyrim-se'\nprofile='dev'\nemit=['pex']\n[[dependencies]]\nname='api'\nkind='psc'\npath='../api'\nencoding='windows1252'\n").unwrap();
    let source = "ScriptName External\nString Function Run() Native\n{Original documentation.}\n";
    let bundle = generate(
        GenerationOptions {
            source: "dependency/0",
            dialect: manifest.compilation.dialect,
        },
        &[SourceInput {
            path: "External.psc",
            text: source,
        }],
    )
    .unwrap();
    let specification = &manifest.dependencies[0];
    let dependency = LoadedDependency {
        source_key: "dependency:0".into(),
        source_id: SourceId::Dependency {
            index: 0,
            kind: DependencyKind::Psc,
            path: "../api".into(),
            digest: semantic_digest(&bundle),
        },
        kind: DependencyKind::Psc,
        name: "api".into(),
        declared_path: "../api".into(),
        canonical_path: PathBuf::from("D:/synthetic/api"),
        declaration: specification.path.span.clone(),
        profile: bundle.profile.clone(),
        scripts: bundle
            .scripts
            .iter()
            .map(|script| DeclaredScript {
                name: script.name.clone(),
                location: DeclarationLocation {
                    carrier_path: "../api".into(),
                    script_name: script.name.to_ascii_lowercase(),
                    source_path: Some("External.psc".into()),
                    line: Some(1),
                    column: Some(1),
                },
            })
            .collect(),
    };
    LoadedProject {
        root_key: "root".into(),
        root: LoadedRoot {
            source_key: "root".into(),
            source_id: SourceId::Project,
            manifest,
            source_files: Vec::new(),
        },
        dependencies: vec![dependency],
        declaration_bundles: BTreeMap::from([("dependency:0".into(), Arc::new(bundle))]),
        source_inputs: Vec::new(),
        input_snapshots: vec![InputSnapshot::File {
            path: PathBuf::from("D:/synthetic/api/External.psc"),
            bytes: Arc::from(source.as_bytes()),
        }],
        watch_plan: WatchPlan::default(),
        folio_home: FolioHome {
            path: PathBuf::from("D:/synthetic/home"),
        },
    }
}

#[test]
fn closing_an_initial_dependency_overlay_reprojects_the_original_bytes() {
    let mut loaded = project();
    let path = PathBuf::from("D:/synthetic/api/External.psc");
    let current = Arc::<str>::from(
        "ScriptName External\nString Function Run() Native\n{Original documentation.}\n",
    );
    let InputSnapshot::File { bytes, .. } = &mut loaded.input_snapshots[0] else {
        panic!("expected file")
    };
    *bytes = Arc::from("ScriptName External\nInt Function Run() Native\n".as_bytes());
    let initial = loaded
        .resolve_with_buffers(BTreeMap::from([(path.clone(), Arc::clone(&current))]))
        .unwrap();
    let amended = initial
        .with_overlays(BTreeMap::from([(
            path,
            Arc::from("ScriptName External\nBool Function Run() Native\n"),
        )]))
        .unwrap();
    let closed = amended.with_overlays(BTreeMap::new()).unwrap();
    for (project, expected) in [(&initial, "String"), (&amended, "Bool"), (&closed, "Int")] {
        let member = &project.loaded().declaration_bundles["dependency:0"].scripts[0].members[0];
        assert_eq!(member.ty(), Some(expected));
        let text = project.declaration_source("External").unwrap().unwrap().1;
        assert!(text.contains(&format!("{expected} Function Run")));
    }
}

#[test]
fn discarding_the_only_valid_buffer_reports_the_invalid_disk_declaration() {
    let mut loaded = project();
    let path = PathBuf::from("D:/synthetic/api/External.psc");
    let InputSnapshot::File { bytes, .. } = &mut loaded.input_snapshots[0] else {
        panic!("expected file")
    };
    *bytes = Arc::from("ScriptName Wrong\n".as_bytes());
    let revision = loaded
        .resolve_with_buffers(BTreeMap::from([(path, Arc::from("ScriptName External\n"))]))
        .unwrap();
    assert!(matches!(
        revision.with_overlays(BTreeMap::new()),
        Err(LoadError::PscDeclarations { .. })
    ));
}

#[test]
fn opening_a_dependency_or_editing_only_its_body_keeps_the_selected_graph() {
    let disk = project().resolve().unwrap();
    let (path, source) = disk.declaration_source("External").unwrap().unwrap();
    let amended: Arc<str> = format!("{source}; editor-only comment\n").into();
    for text in [source, amended] {
        let revision = disk
            .with_overlays(BTreeMap::from([(path.clone(), Arc::clone(&text))]))
            .unwrap();
        assert!(std::ptr::eq(revision.metadata(), disk.metadata()));
        assert_eq!(
            revision.declaration_source("External").unwrap().unwrap().1,
            text
        );
    }
}

#[test]
fn dependency_buffers_update_docs_and_navigation_without_compiling_bodies() {
    let loaded = project();
    let original_id = loaded.dependencies[0].source_id.clone();
    let path = PathBuf::from("D:/synthetic/api/External.psc");
    let text = Arc::<str>::from(
        "; unsaved\nScriptName External\nString Function Run() Native\n{New café documentation.}\n",
    );
    let buffers = BTreeMap::from([(path.clone(), Arc::clone(&text))]);
    let disk = loaded.resolve().unwrap();
    let revision = disk.with_overlays(buffers).unwrap();
    let loaded = revision.loaded();
    assert_eq!(loaded.dependencies[0].source_id, original_id);
    assert_eq!(loaded.dependencies[0].scripts[0].location.line, Some(2));
    assert_eq!(
        loaded.declaration_bundles["dependency:0"].scripts[0].members[0]
            .documentation
            .as_deref(),
        Some("New café documentation.")
    );
    assert!(loaded.source_inputs.is_empty());
    let (selected_path, selected_text) = revision.declaration_source("External").unwrap().unwrap();
    let original = disk.declaration_source("External").unwrap().unwrap();
    assert!(original.1.contains("Original documentation"));
    assert_eq!(selected_path, path);
    assert_eq!(selected_text, text);
}

#[test]
fn dependency_edits_require_the_exact_captured_relative_path() {
    let mut loaded = project();
    let root = &loaded.dependencies[0].canonical_path;
    let source = root.join("nested/External.psc");
    let unrelated = root.join("other/External.psc");
    let InputSnapshot::File { path, .. } = &mut loaded.input_snapshots[0] else {
        panic!("expected file")
    };
    path.clone_from(&source);
    let bundle = Arc::make_mut(loaded.declaration_bundles.get_mut("dependency:0").unwrap());
    bundle.scripts[0].source.as_mut().unwrap().path = "nested/External.psc".into();
    loaded.dependencies[0].scripts = declared_scripts(bundle, "../api", None);

    let disk = loaded.resolve().unwrap();
    let ignored = BTreeMap::from([(unrelated, Arc::<str>::from("ScriptName Wrong\n"))]);
    let mut edits = ignored.clone();
    let replacement: Arc<str> = "ScriptName External\nBool Function Updated() Native\n".into();
    edits.insert(source.clone(), Arc::clone(&replacement));
    let revision = disk.with_overlays(edits).unwrap();
    let api = &revision.loaded().declaration_bundles["dependency:0"];
    assert_eq!(api.scripts[0].members[0].name, "Updated");
    assert_eq!(
        revision.declaration_source("External").unwrap(),
        Some((source, replacement))
    );
    let closed = revision.with_overlays(ignored).unwrap();
    let api = &closed.loaded().declaration_bundles["dependency:0"];
    assert_eq!(api.scripts[0].members[0].name, "Run");
}

#[test]
fn dependency_signature_edits_change_provider_identity_and_reject_wrong_filenames() {
    let disk = project().resolve().unwrap();
    let original_id = disk.loaded().dependencies[0].source_id.clone();
    let path = PathBuf::from("D:/synthetic/api/External.psc");
    let changed = disk
        .with_overlays(BTreeMap::from([(
            path.clone(),
            Arc::from("ScriptName External\nInt Function Run(Int count = 3) Native\n"),
        )]))
        .unwrap();
    assert_ne!(changed.loaded().dependencies[0].source_id, original_id);
    assert!(
        disk.with_overlays(BTreeMap::from([(path, Arc::from("ScriptName Wrong\n"))]))
            .is_err()
    );
    assert_eq!(disk.loaded().dependencies[0].source_id, original_id);
}

#[test]
fn unsaved_reed_sources_project_only_primary_scripts_when_enabled() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    let path = PathBuf::from("D:/workspace/Source/Scripts/Bundle.REED");
    let text = "module Tools {} script External {} impl External {} script Extra {}";
    let buffers = BTreeMap::from([(path, Arc::<str>::from(text))]);
    let disabled = loaded
        .clone()
        .resolve()
        .unwrap()
        .with_overlays(buffers.clone())
        .unwrap();
    assert!(disabled.loaded().source_inputs.is_empty());
    loaded.root.manifest.extensions.push("reed".into());
    let initial = loaded.resolve().unwrap();
    let view = initial.with_overlays(buffers).unwrap();
    assert_eq!(
        view.metadata().packages.last().unwrap().language.as_deref(),
        Some("reed")
    );
    let providers = &view.metadata().scripts;
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0].providers.len(), 2);
    assert_eq!(providers[0].selected.script, "External");
    assert_eq!(providers[1].selected.script, "Extra");
    for selected in providers.iter().map(|entry| &entry.selected) {
        assert_eq!(selected.package.source, SourceId::Project);
        let location = selected.definition.as_ref().unwrap();
        assert_eq!(location.source, "Source/Scripts/Bundle.REED");
        assert_eq!(&text[location.start..location.end], selected.script);
    }
    let closed = view.with_overlays(BTreeMap::new()).unwrap();
    assert_eq!(closed.metadata(), initial.metadata());
}

#[test]
fn reed_revision_tracks_position_changes_and_closes_unsaved_sources() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    loaded.root.manifest.extensions.push("reed".into());
    let disk = loaded.resolve().unwrap();
    let path = PathBuf::from("D:/workspace/Source/Scripts/New.reed");
    let open = |project: &ResolvedProject, text: &str| {
        project
            .with_overlays(BTreeMap::from([(path.clone(), Arc::from(text))]))
            .unwrap()
    };
    let first = open(&disk, "script A {} script B {}");
    let edited = open(&first, "script A {} script B { fn Foo() {} }");
    assert!(std::ptr::eq(first.metadata(), edited.metadata()));
    let moved_text = "script A { fn Foo() {} } script B {}";
    let moved = open(&edited, moved_text);
    let provider = moved
        .metadata()
        .scripts
        .iter()
        .find(|item| item.script == "b")
        .unwrap();
    let range = provider.selected.definition.as_ref().unwrap();
    assert_eq!(&moved_text[range.start..range.end], "B");
    let same = open(&moved, moved_text);
    assert!(Arc::ptr_eq(
        moved.reed_source(&path).unwrap().tree(),
        same.reed_source(&path).unwrap().tree()
    ));
    let closed = same.with_overlays(BTreeMap::new()).unwrap();
    assert!(closed.reed_source(&path).is_none());
    assert_eq!(closed.metadata(), disk.metadata());
}

#[test]
fn opening_a_reed_buffer_can_correct_a_duplicate_primary_before_first_selection() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    loaded.root.manifest.extensions.push("reed".into());
    let path = PathBuf::from("D:/workspace/Source/Scripts/Bundle.reed");
    let source = LoadedSourceInput {
        package_key: loaded.root_key.clone(),
        canonical_path: path.clone(),
        display_path: "Source/Scripts/Bundle.reed".into(),
        script_candidate: "Bundle".into(),
        text: Arc::from("script One {} script ONE {}"),
    };
    loaded
        .root
        .source_files
        .push(source.source_file(loaded.root.manifest.compilation.dialect));
    loaded.source_inputs.push(source);
    assert!(matches!(
        loaded.clone().resolve(),
        Err(LoadError::Resolve(_))
    ));
    let fixed = loaded
        .resolve_with_buffers(BTreeMap::from([(
            path.clone(),
            Arc::from("script One {} script Two {}"),
        )]))
        .unwrap();
    assert_eq!(fixed.metadata().scripts.len(), 3);
    assert_eq!(
        fixed.reed_source(&path).unwrap().tree().fragments[1]
            .name
            .text,
        "Two"
    );
    let updated = fixed
        .with_overlays(BTreeMap::from([(path, Arc::from("script JustOne;"))]))
        .unwrap();
    assert_eq!(updated.metadata().scripts.len(), 2);
    assert!(matches!(
        updated.with_overlays(BTreeMap::new()),
        Err(LoadError::Resolve(_))
    ));
}

#[test]
fn folded_reed_and_psc_artifact_conflicts_retain_both_providers() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    loaded.root.manifest.extensions.push("reed".into());
    let root = Path::new("D:/workspace/Source/Scripts");
    let inputs = BTreeMap::from([
        (root.join("Bundle.reed"), Arc::<str>::from("script Seen;")),
        (root.join("sEEn.psc"), Arc::from("ScriptName seen\n")),
    ]);
    let Err(LoadError::Resolve(error)) = loaded.resolve().unwrap().with_overlays(inputs) else {
        panic!("two roots claimed the same Skyrim script");
    };
    assert_eq!(
        error.kind,
        graph::ResolveErrorKind::ScriptConflict("seen".into())
    );
    assert_eq!(error.providers.len(), 2);
    assert_eq!(error.location.unwrap().source, "Source/Scripts/Bundle.reed");
}

#[test]
fn root_edits_share_the_disk_selection_until_membership_changes() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    let first = "Source/Scripts/Root.psc";
    let path = PathBuf::from("D:/workspace").join(first);
    loaded
        .root
        .source_files
        .push(SourceFile::papyrus(first, "Root"));
    loaded.source_inputs.push(LoadedSourceInput {
        package_key: loaded.root_key.clone(),
        display_path: first.into(),
        canonical_path: path.clone(),
        text: Arc::from("ScriptName Root\n"),
        script_candidate: "Root".into(),
    });
    let disk = loaded.resolve().unwrap();
    let changed = disk
        .with_overlays(BTreeMap::from([(
            path,
            Arc::from("ScriptName Root Hidden\n"),
        )]))
        .unwrap();
    let input = &disk.loaded().source_inputs[0];
    assert_eq!(disk.source_text(input).as_ref(), "ScriptName Root\n");
    assert_eq!(
        changed.source_text(input).as_ref(),
        "ScriptName Root Hidden\n"
    );
    assert!(std::ptr::eq(disk.metadata(), changed.metadata()));

    let added = disk
        .with_overlays(BTreeMap::from([
            (
                PathBuf::from("D:/workspace/Source/Scripts/new/Extra.psc"),
                Arc::from("ScriptName Extra\n"),
            ),
            (
                PathBuf::from("D:/workspace/other/Outside.psc"),
                Arc::from("ScriptName Outside\n"),
            ),
        ]))
        .unwrap();
    assert!(
        added
            .metadata()
            .scripts
            .iter()
            .any(|script| script.script == "extra")
    );
    assert!(
        !added
            .metadata()
            .scripts
            .iter()
            .any(|script| script.script == "outside")
    );
    assert!(
        !disk
            .metadata()
            .scripts
            .iter()
            .any(|script| script.script == "extra")
    );
}

#[test]
fn replacing_buffers_restores_the_original_provider_and_drops_closed_roots() {
    let mut loaded = project();
    loaded.root_key = "D:/workspace/folio.toml".into();
    let disk = loaded.resolve().unwrap();
    let root = PathBuf::from("D:/workspace/Source/Scripts/Extra.psc");
    let dependency = PathBuf::from("D:/synthetic/api/External.psc");
    let edit = Arc::<str>::from("ScriptName External\nInt Function Run(Int n) Native\n");
    let edited = disk
        .with_overlays(BTreeMap::from([
            (root.clone(), Arc::from("ScriptName Extra\n")),
            (dependency, Arc::clone(&edit)),
        ]))
        .unwrap();
    let root_only = edited
        .with_overlays(BTreeMap::from([(
            root,
            Arc::from("ScriptName Extra Hidden\n"),
        )]))
        .unwrap();
    let closed = root_only.with_overlays(BTreeMap::new()).unwrap();

    assert_eq!(
        edited.declaration_source("external").unwrap().unwrap().1,
        edit
    );
    assert_eq!(
        root_only.declaration_source("external").unwrap(),
        disk.declaration_source("external").unwrap()
    );
    assert_eq!(root_only.loaded().dependencies, disk.loaded().dependencies);
    assert_eq!(root_only.loaded().source_inputs.len(), 1);
    assert_eq!(closed.metadata(), disk.metadata());
    assert!(closed.loaded().source_inputs.is_empty());
}

#[test]
fn only_an_immutable_capture_can_supply_the_precomputed_api_identity() {
    let loaded = project();
    let expected = semantic_digest(&loaded.declaration_bundles["dependency:0"]);
    let captured = loaded
        .clone()
        .resolve_capture(Path::new("."), None, ParsedRoots::default())
        .unwrap();
    assert_eq!(captured.captured_api_digest(0), Some(expected.as_str()));
    assert_eq!(captured.captured_api_digest(1), None);

    let editing = captured
        .with_overlays(BTreeMap::from([(
            PathBuf::from("D:/synthetic/api/External.psc"),
            Arc::from("ScriptName External\nBool Function Run() Native\n"),
        )]))
        .unwrap();
    assert_eq!(editing.captured_api_digest(0), None);
    assert_eq!(captured.captured_api_digest(0), Some(expected.as_str()));

    let mut altered = loaded;
    Arc::make_mut(altered.declaration_bundles.get_mut("dependency:0").unwrap()).scripts[0].parent =
        Some("Other".into());
    assert_eq!(altered.resolve().unwrap().captured_api_digest(0), None);
}
