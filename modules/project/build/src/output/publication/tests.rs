use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use super::{Change, Owned, Revision, Spellings, WriteScope, changed_directories, select};

fn revision(path: &str, digest: &'static str) -> Revision<'static> {
    Revision {
        path: path.into(),
        digest,
    }
}

#[test]
fn flat_publication_protects_recursive_pex_inputs_but_allows_an_sdk_below_output() {
    let mut names = Spellings::default();
    let sdk = Path::new("workspace/Scripts/SDK");
    for directory in ["workspace/Scripts/SDK", "workspace/Scripts/SDK/Old"] {
        assert!(
            names
                .check_inputs(Path::new(directory), &[sdk], WriteScope::Flat)
                .is_err()
        );
    }
    for directory in ["workspace/Scripts", "workspace/Scripts/SDK2"] {
        names
            .check_inputs(Path::new(directory), &[sdk], WriteScope::Flat)
            .unwrap();
    }
}

#[test]
fn private_generation_and_cache_cleanup_cannot_overlap_pex_inputs_in_either_direction() {
    let mut names = Spellings::default();
    for path in ["workspace/.folio/build", "workspace/.folio/cache"] {
        let directory = Path::new(path);
        for dependency in [
            Path::new("workspace"),
            directory,
            &directory.join("generation"),
        ] {
            assert!(
                names
                    .check_inputs(directory, &[dependency], WriteScope::Recursive)
                    .is_err()
            );
        }
        names
            .check_inputs(
                directory,
                &[Path::new("workspace/.folio/sdk")],
                WriteScope::Recursive,
            )
            .unwrap();
    }
}

#[test]
fn pex_input_paths_distinguish_case_aliases_from_separate_directories() {
    let root = Path::new("workspace/Scripts");
    let directory = Path::new("workspace/scripts/subdir");
    for same_entry in [true, false] {
        let mut names = Spellings::default();
        names.directories.insert(
            "workspace".into(),
            BTreeMap::from([("scripts".into(), same_entry)]),
        );
        assert_eq!(
            names
                .check_inputs(directory, &[root], WriteScope::Flat)
                .is_err(),
            same_entry
        );
        assert_eq!(
            names
                .check_inputs(root, &[directory], WriteScope::Recursive)
                .is_err(),
            same_entry
        );
    }
}

#[test]
fn changed_directories_cover_additions_replacements_and_removals_after_output_moves() {
    let additions = Change {
        destination: "New/Added.pex".into(),
        prior: None,
        source: Some(revision("generation/Added.pex", "new")),
    };
    let replacement = Change {
        destination: "New/Kept.pex".into(),
        prior: Some(revision("New/Kept.pex", "old")),
        source: Some(revision("generation/Kept.pex", "new")),
    };
    let removal = Change {
        destination: "Old/Removed.pex".into(),
        prior: Some(revision("Old/Removed.pex", "old")),
        source: None,
    };
    assert_eq!(changed_directories(&[]), BTreeSet::new());
    for change in [&additions, &replacement] {
        assert_eq!(
            changed_directories(std::slice::from_ref(change)),
            BTreeSet::from([Path::new("New")])
        );
    }
    assert_eq!(
        changed_directories(&[additions, replacement, removal]),
        BTreeSet::from([Path::new("Old"), Path::new("New")])
    );
}

#[test]
fn case_aliases_require_unique_entries_at_each_differently_spelled_component() {
    for (one_directory, one_file, same) in [
        (true, true, true),
        (false, true, false),
        (true, false, false),
    ] {
        let mut names = Spellings::default();
        names.directories.insert(
            "workspace".into(),
            BTreeMap::from([("scripts".into(), one_directory)]),
        );
        names.directories.insert(
            "workspace/Scripts".into(),
            BTreeMap::from([("foo.pex".into(), one_file)]),
        );
        assert_eq!(
            names
                .unique_alias(
                    Path::new("workspace/Scripts/Foo.pex"),
                    Path::new("workspace/scripts/foo.pex"),
                )
                .unwrap(),
            same
        );
    }
}

#[test]
fn case_only_rename_consumes_the_prior_entry_and_keeps_its_rollback_name() {
    let key = "workspace/Scripts/Foo.pex";
    let mut owned = Owned::from([(key.into(), revision("Scripts/Foo.pex", "same"))]);
    let change = select(
        &mut owned,
        "scripts/foo.pex".into(),
        Some(key.into()),
        revision("generation/foo.pex", "same"),
    )
    .unwrap()
    .unwrap();

    assert!(owned.is_empty());
    assert_eq!(change.destination.to_str(), Some("scripts/foo.pex"));
    assert_eq!(change.prior.unwrap().path.to_str(), Some("Scripts/Foo.pex"));
}

#[test]
fn distinct_entries_with_matching_contents_do_not_share_ownership() {
    let key = "workspace/Scripts/Foo.pex";
    let mut owned = Owned::from([(key.into(), revision("Scripts/Foo.pex", "same"))]);
    assert!(
        select(
            &mut owned,
            "Scripts/foo.pex".into(),
            Some("workspace/Scripts/foo.pex".into()),
            revision("generation/foo.pex", "same"),
        )
        .is_err()
    );
    assert_eq!(owned.len(), 1);

    // On a case-sensitive volume, a missing destination is a fresh install.
    // The old entry remains available for a separate removal.
    let change = select(
        &mut owned,
        "Scripts/foo.pex".into(),
        None,
        revision("generation/foo.pex", "same"),
    )
    .unwrap()
    .unwrap();
    assert!(change.prior.is_none());
    assert_eq!(owned.len(), 1);
}

#[test]
fn matching_names_and_bytes_keep_the_existing_output_in_place() {
    let key = "workspace/Scripts/Foo.pex";
    let mut owned = Owned::from([(key.into(), revision("Scripts/Foo.pex", "same"))]);
    let change = select(
        &mut owned,
        "Scripts/Foo.pex".into(),
        Some(key.into()),
        revision("generation/Foo.pex", "same"),
    )
    .unwrap();
    assert!(change.is_none());
    assert!(owned.is_empty());
}

#[test]
fn replacement_keeps_both_expected_digests_for_installation_and_rollback() {
    let key = "workspace/Scripts/Foo.pex";
    let mut owned = Owned::from([(key.into(), revision("Scripts/Foo.pex", "old"))]);
    let change = select(
        &mut owned,
        "Scripts/Foo.pex".into(),
        Some(key.into()),
        revision("generation/Foo.pex", "new"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(change.prior.unwrap().digest, "old");
    assert_eq!(change.source.unwrap().digest, "new");
}
