use super::*;

const MANIFEST: &str = r#"
[package]
name="Demo"
version="1.0.0"
[paths]
source="src"
"#;

fn layout(source: &str) -> Layout {
    let manifest = folio_project_resolve::manifest::parse("folio.toml", MANIFEST).unwrap();
    Layout {
        manifest,
        source: PathBuf::from(source),
        dependencies: vec![],
        modules: vec![],
    }
}

#[test]
fn reed_library_files_follow_the_selecting_project_even_outside_its_root() {
    let manifest = Path::new("A/folio.toml");
    let mut discovery = Discovery::default();
    let mut config = layout("A/src");
    config.modules.push("lib".into());
    discovery.manifests.insert(manifest.into(), Some(config));
    let path = Path::new("lib/Shared.reed");
    assert_eq!(
        discovery.input(manifest, path, None),
        Some(Input::Dependency)
    );
    assert_eq!(
        discovery.input(manifest, Path::new("lib/Demo.psc"), None),
        None
    );
    let mut index = DocumentIndex::default();
    assert_eq!(
        discovery.input(manifest, path, Some(&index)),
        Some(Input::Dependency)
    );
    index.paths.insert(path.into(), folio_source::FileId(4));
    assert_eq!(
        discovery.input(manifest, path, Some(&index)),
        Some(Input::Dependency)
    );
}

#[test]
fn reed_is_a_root_language_only_when_enabled_for_this_manifest() {
    let manifest = Path::new("A/folio.toml");
    let source = Path::new("A/src/Demo.REED");
    let mut discovery = Discovery::default();
    let mut config = layout("A/src");
    config.dependencies.push(PathBuf::from("lib"));
    discovery
        .manifests
        .insert(manifest.into(), Some(config.clone()));
    assert_eq!(discovery.source(manifest, source), None);
    let disabled = discovery.owner(source, Some(manifest)).unwrap_err();
    assert!(disabled.contains("reed = true"));
    assert!(disabled.contains("folio.toml"));
    let outside = discovery
        .owner(Path::new("A/other/Demo.psc"), Some(manifest))
        .unwrap_err();
    assert!(outside.contains("[paths]"));
    config.manifest = folio_project_resolve::manifest::parse(
        "folio.toml",
        &format!("{MANIFEST}\n[experimental]\nreed=true\n"),
    )
    .unwrap();
    discovery.manifests.insert(manifest.into(), Some(config));
    assert_eq!(
        discovery.source(manifest, source),
        Some(SourceLanguage::Reed)
    );
    assert!(matches!(
        discovery.source(manifest, Path::new("A/src/Demo.psc")),
        Some(SourceLanguage::Papyrus(_))
    ));
    assert!(
        discovery
            .input(manifest, Path::new("lib/X.reed"), None)
            .is_none()
    );
}

#[test]
fn nearest_manifest_scope_checks_directory_components_and_extensions() {
    let layout = layout("mods/One/src");
    assert!(layout.contains(Path::new("mods/One/src/sub/Script.PSC")));
    assert!(!layout.contains(Path::new("mods/One/src-old/Script.psc")));
    assert!(!layout.contains(Path::new("mods/One/src/Script.pex")));
    assert!(!layout.contains(Path::new("mods/Two/src/Script.psc")));
}

#[test]
fn nested_project_owns_the_query_but_both_source_roots_consume_the_buffer() {
    let mut discovery = Discovery::default();
    let user = Path::new("A/src/B/src/User.psc");
    let outer = Path::new("A/folio.toml");
    let inner = Path::new("A/src/B/folio.toml");
    discovery.folders.push("A".into());
    discovery
        .ancestors
        .insert("A/src/B/src".into(), Some(inner.into()));
    discovery
        .manifests
        .insert(outer.into(), Some(layout("A/src")));
    discovery
        .manifests
        .insert(inner.into(), Some(layout("A/src/B/src")));
    assert_eq!(discovery.owner(user, None).unwrap(), inner);
    // The file might have been created in the editor and have no disk identity yet.
    let selected = DocumentIndex::default();
    let outer_input = discovery.input(outer, user, Some(&selected)).unwrap();
    let inner_input = discovery.input(inner, user, Some(&selected)).unwrap();
    assert!(matches!(outer_input, Input::Source(_)));
    assert!(inner_input > outer_input);
    assert_eq!(discovery.owner(user, Some(outer)).unwrap(), outer);
}

#[test]
fn retirement_forgets_the_prior_layout_and_its_cached_discovery_only() {
    let mut discovery = Discovery::default();
    for root in ["One", "Two"] {
        let manifest = Path::new(root).join("folio.toml");
        let source = format!("{root}/src");
        discovery
            .manifests
            .insert(manifest.clone(), Some(layout(&source)));
        discovery.ancestors.insert(source.into(), Some(manifest));
    }
    let first = Path::new("One/folio.toml");
    let id = project_id(first);
    discovery.park(&id, first);
    assert_eq!(discovery.parked_manifest(&id), Some(first));
    assert_eq!(discovery.parked_manifest("unknown"), None);
    assert!(
        discovery
            .source(Path::new("One/folio.toml"), Path::new("One/src/Script.psc"))
            .is_none()
    );
    assert!(!discovery.ancestors.contains_key(Path::new("One/src")));
    assert!(
        discovery
            .source(Path::new("Two/folio.toml"), Path::new("Two/src/Script.psc"))
            .is_some()
    );
    assert!(discovery.ancestors.contains_key(Path::new("Two/src")));
    discovery.unpark(&id);
    assert_eq!(discovery.parked_manifest(&id), None);
}

#[test]
fn resolved_psc_inputs_replace_tentative_directory_membership() {
    let mut discovery = Discovery::default();
    let manifest = Path::new("A/folio.toml");
    let prior = Path::new("old/Foo.psc");
    let selected = Path::new("new/Foo.psc");
    let mut config = layout("A/src");
    config.dependencies.push("old".into());
    discovery.manifests.insert(manifest.into(), Some(config));
    let mut index = DocumentIndex::default();
    index.external_paths.insert(selected.into(), "foo".into());
    assert_eq!(
        discovery.input(manifest, prior, None),
        Some(Input::Dependency)
    );
    assert_eq!(discovery.input(manifest, prior, Some(&index)), None);
    assert_eq!(
        discovery.input(manifest, selected, Some(&index)),
        Some(Input::Dependency)
    );
}

#[test]
fn scoped_overrides_beat_cached_discovery_only_in_their_folder() {
    let mut discovery = Discovery {
        folders: vec!["mods/One".into(), "mods".into()],
        ..Discovery::default()
    };
    discovery
        .overrides
        .insert("mods/One".into(), "custom/folio.toml".into());
    discovery
        .ancestors
        .insert("mods/Two/src".into(), Some("mods/Two/folio.toml".into()));
    discovery.ancestors.insert("mods/unowned".into(), None);
    assert_eq!(
        discovery.find(Path::new("mods/One/x.psc")),
        Ok("custom/folio.toml".into())
    );
    assert_eq!(
        discovery.find(Path::new("mods/Two/src/x.psc")),
        Ok("mods/Two/folio.toml".into())
    );
    assert!(discovery.find(Path::new("mods/unowned/x.psc")).is_err());
    assert_eq!(
        discovery.folder_for(Path::new("custom/folio.toml")),
        Some(Path::new("mods/One"))
    );
    assert_eq!(
        discovery.folder_for(Path::new("mods/Two/folio.toml")),
        Some(Path::new("mods"))
    );
    assert_eq!(discovery.folder_for(Path::new("loose/folio.toml")), None);
}
