use super::*;

#[test]
fn editor_preferences_follow_the_deepest_workspace_folder_and_default_for_loose_files() {
    let mut discovery = Discovery::default();
    discovery.folders = vec!["mods/nested".into(), "mods".into()];
    let mut preferences = Preferences::default();
    preferences.folders.insert(
        "mods".into(),
        settings::EditorSettings::from_editor(&json!({"inlayHints": {"inferredTypes": false}})),
    );
    preferences.folders.insert(
        "mods/nested".into(),
        settings::EditorSettings::from_editor(&json!({"codeLens": {"enabled": false}})),
    );
    let selected =
        |manifest: &str| preferences.for_folder(discovery.folder_for(Path::new(manifest)));
    assert!(!selected("mods/first/folio.toml").inferred_types);
    assert!(selected("mods/first/folio.toml").lenses.enabled);
    assert!(selected("mods/nested/folio.toml").inferred_types);
    assert!(!selected("mods/nested/folio.toml").lenses.enabled);
    assert_eq!(selected("loose/folio.toml"), &preferences.window);
}
