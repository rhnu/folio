use std::time::Duration;

use super::*;

#[test]
fn eviction_keeps_the_selected_build_and_newest_entries() {
    let candidates = (0..CACHE_ENTRIES + 2)
        .map(|index| {
            (
                index.to_string(),
                SystemTime::UNIX_EPOCH + Duration::from_secs(index as u64),
            )
        })
        .collect();
    let pinned = BTreeSet::from(["0".to_owned()]);
    let removed = expired(candidates, &pinned).collect::<BTreeSet<_>>();
    assert_eq!(removed, BTreeSet::from(["1".into(), "2".into()]));
}

#[test]
fn cleanup_is_limited_to_a_manifest_and_its_own_flat_artifact_names() {
    let names = BTreeSet::from(["Mine.pex", "../Outside.pex", "note.txt"]);
    assert!(recognized("Mine.pex", &names));
    assert!(recognized("manifest.json", &names));
    for other in [
        "Unknown.pex",
        "../Outside.pex",
        "note.txt",
        "manifest.json.bak",
    ] {
        assert!(!recognized(other, &names));
    }
}
