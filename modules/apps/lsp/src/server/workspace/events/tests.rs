use super::*;

#[test]
fn a_replaced_alias_and_its_parent_invalidate_the_old_selection() {
    let plan = io::WatchPlan {
        files: vec![
            "home/repo/link/api.json".into(),
            "previous/api.json".into(),
            "root/src".into(),
        ],
        directories: vec!["root/src".into()],
    };
    for changed in ["home/repo/link", "home/repo/link/api.json"] {
        assert!(declaration_changed(
            &plan,
            &BTreeSet::from([changed.into()])
        ));
    }
    for changed in ["new/api.json", "home/repo/lin", "root/src/User.psc"] {
        assert!(!declaration_changed(
            &plan,
            &BTreeSet::from([changed.into()])
        ));
    }
}

#[cfg(windows)]
#[test]
fn client_events_match_both_windows_watch_spellings() {
    let plan = io::WatchPlan {
        files: vec![
            r"\\?\C:\home\repo\ck\api.json".into(),
            r"C:\home\repo\ck\api.fdecl".into(),
        ],
        directories: vec![],
    };
    for name in ["api.json", "api.fdecl"] {
        let path = file_uri_path(&format!("file:///c%3A/home/repo/ck/{name}")).unwrap();
        assert!(declaration_changed(&plan, &BTreeSet::from([path])));
    }
}
