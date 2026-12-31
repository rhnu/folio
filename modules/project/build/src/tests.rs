use super::*;

mod reed_modules;
#[path = "../tests/common/support.rs"]
pub(super) mod support;

pub(super) fn with_reed_sources(files: &[(&str, &str)]) -> ResolvedProject {
    reed_inputs(files).resolve().unwrap()
}

pub(super) fn reed_inputs(files: &[(&str, &str)]) -> folio_project_resolve::io::LoadedProject {
    let mut loaded = support::fixture("ScriptName Legacy\n", "Legacy");
    loaded.root.manifest.experimental.reed = true;
    loaded.root_key = "C:/workspace/folio.toml".into();
    loaded.root.source_key.clone_from(&loaded.root_key);
    loaded.source_inputs[0]
        .package_key
        .clone_from(&loaded.root_key);
    for &(name, text) in files {
        let input = folio_project_resolve::io::LoadedSourceInput {
            package_key: loaded.root_key.clone(),
            canonical_path: PathBuf::from(format!("C:/workspace/src/{name}.reed")),
            display_path: format!("src/{name}.reed"),
            script_candidate: name.into(),
            text: Arc::from(text),
        };
        loaded
            .root
            .source_files
            .push(input.source_file(loaded.root.manifest.compilation.dialect()));
        loaded.source_inputs.push(input);
    }
    loaded
}

fn source(path: &str, text: &str) -> ProjectSource {
    ProjectSource {
        package_key: "package".into(),
        canonical_path: PathBuf::from(path),
        display_path: path.into(),
        script_candidate: Path::new(path)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        dialect: PapyrusDialect::Skyrim,
        text: Arc::from(text),
    }
}

#[test]
fn physical_reed_files_survive_projection_independently_of_output_count() {
    let project = with_reed_sources(&[
        ("Bundle", "script One {} script Two {}"),
        ("Behavior", "impl One;"),
        ("Tools", "module Tools;"),
    ]);
    let mut analysis = ProjectAnalysis::new();
    let snapshot = analysis.sync_project(&project).unwrap();
    let view = snapshot.view();
    assert_eq!(view.issues, [] as [SourceIssue; 0]);
    assert_eq!(view.sources.len(), 4);
    for (&file, input) in &view.sources {
        let expected = if input.display_path == "src/Legacy.psc" {
            SourceLanguage::Papyrus(PapyrusDialect::Skyrim)
        } else {
            SourceLanguage::Reed
        };
        assert_eq!(view.analysis.language(file), Some(expected));
    }
}

#[test]
fn reed_syntax_is_shared_with_analysis_across_body_edits_and_reselection() {
    let disk = with_reed_sources(&[
        ("A", "script A; fn Value() => 1;"),
        ("B", "script B; fn Value() => 2;"),
    ]);
    let a = PathBuf::from("C:/workspace/src/A.reed");
    let b = PathBuf::from("C:/workspace/src/B.reed");
    let mut service = ProjectAnalysis::new();
    let first = service.sync_project(&disk).unwrap();
    let key = &disk.loaded().root_key;
    let file = first.view().file_for(key, &a).unwrap();
    let mut buffers = BTreeMap::from([
        (a.clone(), Arc::from("script Edited; fn Value() => 3;")),
        (b.clone(), Arc::from("script B; fn Value() => 4;")),
    ]);
    let renamed = disk.with_overlays(buffers.clone()).unwrap();
    let second = service.sync_project(&renamed).unwrap();
    buffers.insert(a.clone(), Arc::from("script Edited; fn Value() => true;"));
    let live = renamed.with_overlays(buffers).unwrap();
    let third = service.sync_project(&live).unwrap();
    assert!(std::ptr::eq(renamed.metadata(), live.metadata()));
    assert!(Arc::ptr_eq(
        renamed.reed_source(&b).unwrap().tree(),
        live.reed_source(&b).unwrap().tree()
    ));
    let closed = live.with_overlays(BTreeMap::new()).unwrap();
    let restored = service.sync_project(&closed).unwrap();
    assert_eq!(closed.metadata(), disk.metadata());
    assert!(Arc::ptr_eq(
        closed.reed_source(&a).unwrap().tree(),
        disk.reed_source(&a).unwrap().tree()
    ));
    for (snapshot, revision) in [(&first, 1), (&second, 2), (&third, 3), (&restored, 4)] {
        let view = snapshot.view();
        assert_eq!(view.file_for(key, &a), Some(file));
        assert_eq!(view.analysis.revision(file), Some(Revision(revision)));
        for path in [&a, &b] {
            let id = view.file_for(key, path).unwrap();
            let parsed = snapshot.project().reed_source(path).unwrap();
            assert_eq!(view.analysis.text(id), Some(parsed.text().as_ref()));
            assert!(Arc::ptr_eq(
                &view.analysis.reed_parse(id).unwrap(),
                parsed.tree()
            ));
        }
    }
    assert!(first.view().analysis.script("Edited").is_none());
    assert!(third.view().analysis.script("A").is_none());
    assert!(restored.view().analysis.script("A").is_some());
}

#[test]
fn reed_syntax_rebases_live_files_without_restoring_removed_roots() {
    let disk = with_reed_sources(&[("A", "script A;"), ("B", "script B;")]);
    let a = PathBuf::from("C:/workspace/src/A.reed");
    let b = a.with_file_name("B.reed");
    let c = a.with_file_name("C.reed");
    let mut service = ProjectAnalysis::new();
    let buffers = BTreeMap::from([
        (a.clone(), Arc::from("script Changed;")),
        (c.clone(), Arc::from("script New;")),
    ]);
    let live = disk.with_overlays(buffers.clone()).unwrap();
    service.sync_project(&live).unwrap();
    let refreshed = with_reed_sources(&[("A", "script Disk;")]);
    let rebased = refreshed
        .rebase_overlays(buffers, service.selected_project().unwrap())
        .unwrap();
    let snapshot = service.sync_project(&rebased).unwrap();
    let view = snapshot.view();
    assert!(view.analysis.script("B").is_none());
    assert!(rebased.reed_source(&b).is_none());
    assert!(view.analysis.script("Changed").is_some());
    for path in [&a, &c] {
        let file = view.file_for(&rebased.loaded().root_key, path).unwrap();
        assert!(Arc::ptr_eq(
            rebased.reed_source(path).unwrap().tree(),
            &view.analysis.reed_parse(file).unwrap()
        ));
        assert!(Arc::ptr_eq(
            rebased.reed_source(path).unwrap().tree(),
            live.reed_source(path).unwrap().tree()
        ));
    }
    let closed = rebased.with_overlays(BTreeMap::new()).unwrap();
    assert!(closed.reed_source(&c).is_none());
    assert_eq!(
        closed.reed_source(&a).unwrap().text().as_ref(),
        "script Disk;"
    );
}

#[test]
fn removing_a_primary_restores_the_dependency_without_attaching_local_impls() {
    let project = with_reed_sources(&[
        ("Bundle", "script Sky {} script Other {}"),
        (
            "Behavior",
            "impl Sky { export fn Local() {} } impl Other { export fn Live() {} }",
        ),
    ]);
    let mut loaded = project.loaded().clone();
    support::add_declarations(&mut loaded, "api", support::declarations());
    let disk = loaded.resolve().unwrap();
    let mut service = ProjectAnalysis::new();
    let original = service.sync_project(&disk).unwrap();
    assert_eq!(original.view().diagnostics(), [] as [Diagnostic; 0]);

    let edited = disk
        .with_overlays(BTreeMap::from([(
            PathBuf::from("C:/workspace/src/Bundle.reed"),
            Arc::from("script Other {}"),
        )]))
        .unwrap();
    let snapshot = service.sync_project(&edited).unwrap();
    let view = snapshot.view();
    assert!(
        view.diagnostics()
            .iter()
            .any(|issue| issue.code == "reed.orphan-impl")
    );
    let external = view
        .analysis
        .external_declarations()
        .iter()
        .flat_map(|bundle| &bundle.scripts)
        .find(|script| script.name == "Sky")
        .unwrap();
    assert_eq!(
        external.members,
        [] as [folio_format_declarations::Member; 0]
    );
    let exports = view.analysis.reed_exports();
    assert_eq!(exports.len(), 1);
    assert_eq!(exports[0].name, "Other");
    assert_eq!(exports[0].members[0].name, "Live");

    let restored = service.sync_project(&disk).unwrap();
    assert_eq!(restored.view().diagnostics(), [] as [Diagnostic; 0]);
    assert_eq!(restored.view().analysis.reed_exports().len(), 2);
}

#[test]
fn stable_file_identity_and_header_feedback_use_shared_analysis() {
    let mut project = ProjectAnalysis::new();
    let first = project
        .sync_sources([source("Sky.psc", "Scriptname SKY\nFunction F() Native\n")])
        .unwrap();
    let file = first.file_for("package", Path::new("Sky.psc")).unwrap();
    assert_eq!(first.issues, [] as [SourceIssue; 0]);
    let second = project
        .sync_sources([source("Sky.psc", "Scriptname Other\nFunction F() Native\n")])
        .unwrap();
    assert_eq!(second.file_for("package", Path::new("Sky.psc")), Some(file));
    assert_eq!(second.analysis.revision(file), Some(Revision(2)));
    assert_eq!(
        second.issues,
        vec![SourceIssue::NameMismatch {
            file,
            candidate: "Sky".into(),
            declared: "Other".into()
        }]
    );
    assert_eq!(first.analysis.revision(file), Some(Revision(1)));
    let empty = project.sync_sources([]).unwrap();
    assert!(empty.analysis.parse(file).is_none());
    let readded = project
        .sync_sources([source("Sky.psc", "Scriptname Sky\n")])
        .unwrap();
    assert_eq!(
        readded.file_for("package", Path::new("Sky.psc")),
        Some(file)
    );
    assert_eq!(readded.analysis.revision(file), Some(Revision(4)));
}

#[test]
fn projected_sources_refresh_identity_feedback_and_share_unchanged_files() {
    let mut service = ProjectAnalysis::new();
    let mut first = source("Sky.psc", "ScriptName Sky\n");
    let sibling = source("Other.psc", "ScriptName Other\n");
    let original = service
        .sync_sources([first.clone(), sibling.clone()])
        .unwrap();
    let sky = original.file_for("package", Path::new("Sky.psc")).unwrap();
    let other = original
        .file_for("package", Path::new("Other.psc"))
        .unwrap();
    let declarations = original.analysis.declarations(other).unwrap();

    first.script_candidate = "Cloud".into();
    first.display_path = "new/Sky.psc".into();
    let renamed = service
        .sync_sources([first.clone(), sibling.clone()])
        .unwrap();
    assert_eq!(
        renamed.analysis.revision(sky),
        original.analysis.revision(sky)
    );
    assert_eq!(renamed.sources[&sky].display_path, "new/Sky.psc");
    assert!(matches!(
        renamed.issues.as_slice(),
        [SourceIssue::NameMismatch { file, candidate, .. }] if *file == sky && candidate == "Cloud"
    ));
    assert_eq!(original.issues, [] as [SourceIssue; 0]);
    assert_eq!(original.sources[&sky].script_candidate, "Sky");

    first.text = Arc::from("ScriptName Cloud\n");
    let corrected = service
        .sync_sources([first.clone(), sibling.clone()])
        .unwrap();
    assert_eq!(corrected.issues, [] as [SourceIssue; 0]);
    assert!(Arc::ptr_eq(
        &original.sources[&other],
        &corrected.sources[&other]
    ));
    assert!(Arc::ptr_eq(
        &declarations,
        &corrected.analysis.declarations(other).unwrap()
    ));

    first.package_key = "another".into();
    let moved = service.sync_sources([first, sibling]).unwrap();
    assert!(moved.analysis.text(sky).is_none());
    let replacement = moved.file_for("another", Path::new("Sky.psc")).unwrap();
    assert_ne!(replacement, sky);
    assert_eq!(moved.analysis.text(replacement), Some("ScriptName Cloud\n"));
}

#[test]
fn complete_apis_are_shared_and_partial_selections_keep_carrier_order() {
    let mut bundle = support::declarations();
    let mut extra = bundle.scripts[0].clone();
    extra.name = "Ability".into();
    bundle.scripts.push(extra);
    let mut loaded = support::fixture("ScriptName Root\n", "Root");
    support::add_declarations(&mut loaded, "api", bundle);
    let project = support::resolve(&loaded);
    let mut service = ProjectAnalysis::new();
    let snapshot = service.sync_project(&project).unwrap();
    let complete = &snapshot.view().analysis.external_declarations()[0];
    assert!(Arc::ptr_eq(
        complete,
        &loaded.declaration_bundles["dependency:0"]
    ));

    loaded.root.source_files[0].scripts[0].name = "Sky".into();
    loaded.source_inputs[0].script_candidate = "Sky".into();
    loaded.source_inputs[0].text = Arc::from("ScriptName Sky\n");
    let shadowed = service.sync_project(&support::resolve(&loaded)).unwrap();
    let visible = &shadowed.view().analysis.external_declarations()[0];
    let names = visible
        .scripts
        .iter()
        .map(|script| script.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Actor", "Ability"]);
    assert_eq!(complete.scripts.len(), 3);
}

#[test]
fn equal_script_counts_do_not_authorize_a_missing_selected_api() {
    let mut loaded = support::fixture("ScriptName Root\n", "Root");
    support::add_declarations(&mut loaded, "api", support::declarations());
    let bundle = Arc::make_mut(loaded.declaration_bundles.get_mut("dependency:0").unwrap());
    bundle.scripts[1].name = "sKy".into();
    assert!(matches!(
        selected_inputs(&support::resolve(&loaded)),
        Err(ProjectionError::MissingSelectedProvider)
    ));
}

#[test]
fn duplicate_project_source_keeps_previous_generation() {
    let mut project = ProjectAnalysis::new();
    let first = project
        .sync_sources([source("One.psc", "Scriptname One\n")])
        .unwrap();
    let failure = project.sync_sources([
        source("Two.psc", "Scriptname Two\n"),
        source("Two.psc", "Scriptname Two\n"),
    ]);
    assert!(matches!(
        failure,
        Err(ProjectionError::DuplicateSource { .. })
    ));
    let same = project
        .sync_sources([source("One.psc", "Scriptname One\n")])
        .unwrap();
    assert_eq!(same.analysis.generation(), first.analysis.generation());
}

#[test]
fn reed_library_project_switches_rebind_unchanged_sources() {
    let script = "script Client; const State = CameraStates.Dragon; fn Current() => State;";
    let mut loaded = reed_inputs(&[("Client", script)]);
    let mut service = ProjectAnalysis::new();
    let baseline = support::resolve(&loaded);
    let before = service.sync_project(&baseline).unwrap();
    assert!(
        before
            .view()
            .diagnostics()
            .iter()
            .any(|issue| issue.code == "reed.skse-disabled")
    );
    loaded.root.manifest.compilation.reed_skse = true;
    let enabled = service.sync_project(&support::resolve(&loaded)).unwrap();
    assert_eq!(enabled.view().diagnostics(), [] as [Diagnostic; 0]);
    assert!(enabled.project().metadata().reed_skse);
    let after = service.sync_project(&baseline).unwrap();
    assert!(
        after
            .view()
            .diagnostics()
            .iter()
            .any(|issue| issue.code == "reed.skse-disabled")
    );
    assert_eq!(enabled.view().diagnostics(), [] as [Diagnostic; 0]);
    service.sync_project(&support::resolve(&loaded)).unwrap();
    let isolated = service
        .sync_sources([source("Client.reed", script)])
        .unwrap();
    assert!(!isolated.analysis.reed_skse());
}

#[test]
fn cached_projection_keeps_source_edits_and_language_policy_current() {
    let mut loaded = support::fixture("Scriptname Root\n", "Root");
    support::add_declarations(&mut loaded, "api", support::declarations());
    let mut service = ProjectAnalysis::new();
    let first = service.sync_project(&support::resolve(&loaded)).unwrap();
    let first = first.view();
    let file = first.analysis.file_ids().next().unwrap();
    loaded.source_inputs[0].text = Arc::from("Scriptname Other\n");
    loaded.root.manifest.compilation.fill_missing_arguments = true;
    let mut flag = folio_profiles::UserFlag::from("Custom");
    flag.bit = Some(2);
    loaded
        .root
        .manifest
        .compilation
        .user_flags
        .push(flag.clone());
    let edited = service.sync_project(&support::resolve(&loaded)).unwrap();
    let edited = edited.view();
    assert!(
        matches!(edited.issues.as_slice(), [SourceIssue::NameMismatch { declared, .. }] if declared == "Other")
    );
    assert_eq!(edited.analysis.revision(file), Some(Revision(2)));
    assert!(edited.analysis.fill_missing_arguments());
    assert_eq!(edited.analysis.user_flags(), &[flag]);
    assert_eq!(first.analysis.text(file), Some("Scriptname Root\n"));
}

#[test]
fn projection_refreshes_replaced_declaration_content_and_root_selection() {
    let mut loaded = support::fixture("Scriptname Root\n", "Root");
    support::add_declarations(&mut loaded, "api", support::declarations());
    let mut service = ProjectAnalysis::new();
    let first = service.sync_project(&support::resolve(&loaded)).unwrap();
    let first = first.view();
    // Documentation can change without changing semantic provider identity.
    let bundle = Arc::make_mut(loaded.declaration_bundles.get_mut("dependency:0").unwrap());
    bundle
        .scripts
        .iter_mut()
        .find(|script| script.name == "Actor")
        .unwrap()
        .documentation = Some("Updated API".into());
    let updated = service.sync_project(&support::resolve(&loaded)).unwrap();
    let updated = updated.view();
    let actor = updated
        .analysis
        .external_declarations()
        .iter()
        .flat_map(|bundle| &bundle.scripts)
        .find(|script| script.name == "Actor")
        .unwrap();
    assert_eq!(actor.documentation.as_deref(), Some("Updated API"));
    assert!(
        first
            .analysis
            .external_declarations()
            .iter()
            .flat_map(|bundle| &bundle.scripts)
            .find(|script| script.name == "Actor")
            .unwrap()
            .documentation
            .is_none()
    );
    loaded.root.source_files[0].scripts[0].name = "Actor".into();
    loaded.source_inputs[0].script_candidate = "Actor".into();
    loaded.source_inputs[0].text = Arc::from("Scriptname Actor\n");
    let selected = service.sync_project(&support::resolve(&loaded)).unwrap();
    let selected = selected.view();
    assert!(
        selected
            .analysis
            .external_declarations()
            .iter()
            .flat_map(|bundle| &bundle.scripts)
            .all(|script| script.name != "Actor")
    );
    assert_eq!(
        selected.diagnostics(),
        [] as [folio_diagnostics::Diagnostic; 0]
    );
}

#[test]
fn cached_projection_rejects_missing_selected_source_without_removing_previous_file() {
    let mut loaded = support::fixture("Scriptname Root\n", "Root");
    let mut service = ProjectAnalysis::new();
    let first = service.sync_project(&support::resolve(&loaded)).unwrap();
    let first = first.view();
    loaded.source_inputs.clear();
    assert!(matches!(
        service.sync_project(&support::resolve(&loaded)),
        Err(ProjectionError::MissingSelectedProvider)
    ));
    assert_eq!(
        service.analysis.view().generation(),
        first.analysis.generation()
    );
}

#[test]
fn missing_selected_dependency_does_not_publish_an_empty_api() {
    let mut loaded = support::fixture("Scriptname Root\n", "Root");
    support::add_declarations(&mut loaded, "api", support::declarations());
    let mut service = ProjectAnalysis::new();
    let original = service.sync_project(&support::resolve(&loaded)).unwrap();
    loaded.dependencies[0].source_key = "unmapped-dependency".into();
    let changed = loaded.resolve().unwrap();
    assert!(matches!(
        service.sync_project(&changed),
        Err(ProjectionError::MissingDeclaration(_))
    ));
    assert_eq!(
        service.analysis.view().generation(),
        original.view().analysis.generation()
    );
    assert!(original.view().analysis.external_script("Actor").is_some());
}

#[test]
fn changing_only_artifact_options_reuses_analysis_but_preserves_both_contexts() {
    let mut loaded = support::fixture("Scriptname Root\n", "Root");
    let mut service = ProjectAnalysis::new();
    let original = service.sync_project(&support::resolve(&loaded)).unwrap();
    loaded.root.manifest.compilation.debug_info = false;
    let updated = service.sync_project(&support::resolve(&loaded)).unwrap();
    assert_eq!(
        original.view().analysis.generation(),
        updated.view().analysis.generation()
    );
    assert!(original.project().context().debug_info);
    assert!(!updated.project().context().debug_info);
}

#[test]
fn live_root_edits_and_discard_keep_file_identity_and_snapshot_isolation() {
    let disk = support::resolve(&support::fixture("Scriptname Root\n", "Root"));
    let path = disk.loaded().source_inputs[0].canonical_path.clone();
    let mut service = ProjectAnalysis::new();
    let first = service.sync_project(&disk).unwrap();
    let file = first.view().analysis.file_ids().next().unwrap();
    let edited = disk
        .with_overlays(BTreeMap::from([(path, Arc::from("Scriptname Other\n"))]))
        .unwrap();
    let live = service.sync_project(&edited).unwrap();
    let repeated = service.sync_project(&edited).unwrap();
    let closed = service.sync_project(&disk).unwrap();
    assert_eq!(first.view().analysis.text(file), Some("Scriptname Root\n"));
    assert_eq!(live.view().analysis.text(file), Some("Scriptname Other\n"));
    assert!(matches!(
        live.view().issues.as_slice(),
        [SourceIssue::NameMismatch { .. }]
    ));
    assert_eq!(
        repeated.view().analysis.revision(file),
        live.view().analysis.revision(file)
    );
    assert_eq!(closed.view().analysis.text(file), Some("Scriptname Root\n"));
    assert_eq!(closed.view().issues, [] as [SourceIssue; 0]);
}
