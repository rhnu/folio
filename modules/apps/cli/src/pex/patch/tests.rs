use super::check_source;

#[test]
fn exported_source_is_tied_to_the_original_state_and_pex_digest() {
    let source =
        "Event OnUpdate()\nEndEvent\n; Folio PEX BLAKE3 a2\n; Folio PEX member Scene.OnUpdate\n";
    assert!(check_source(source, "scene.onupdate", "a2", None).is_ok());
    assert!(check_source(source, "OnUpdate", "a2", None).is_err());
    assert!(check_source(source, "Scene.OnUpdate", "b2", Some("b2")).is_err());
    assert!(check_source(source, "Scene.OnUpdate", "a2", Some("b2")).is_err());
    assert!(check_source("Event OnUpdate()\nEndEvent", "Scene.OnUpdate", "a2", None).is_ok());
}
