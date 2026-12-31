use super::scaffold;

#[test]
fn names_produce_valid_nonreserved_starter_scripts() {
    let (script, manifest) = scaffold("CON").unwrap();
    assert_eq!(script, "FolioCON");
    let parsed = folio_project_resolve::manifest::parse("folio.toml", &manifest).unwrap();
    assert_eq!(parsed.name, "CON");
    assert_eq!(parsed.version, "0.1.0");
    let (script, _) = scaffold("my-mod").unwrap();
    assert_eq!(script, "FolioMyMod");
    assert!(scaffold("---").is_err());
    assert!(scaffold("../other").is_err());
}
