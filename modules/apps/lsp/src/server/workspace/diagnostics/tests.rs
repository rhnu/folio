use super::*;

fn issue(owner: &str, version: Option<i32>, message: &str) -> Entry {
    Entry {
        owner: owner.into(),
        path: "A/src/B/src/User.psc".into(),
        version,
        values: Arc::from([json!({"message": message})]),
    }
}

#[test]
fn owner_switch_and_empty_result_clear_once_without_clearing_a_new_publisher() {
    let live = SessionDocuments::default();
    let mut published = Published::default();
    let uri = "file:///A/src/B/src/User.psc";
    let mut updates = Vec::new();
    for next in [
        BTreeMap::from([(uri.into(), issue("outer", None, "outer"))]),
        BTreeMap::from([(uri.into(), issue("inner", None, "inner"))]),
        BTreeMap::from([(uri.into(), issue("inner", None, "inner"))]),
        BTreeMap::new(),
        BTreeMap::new(),
    ] {
        published
            .replace(next, &live, |_, _, values| {
                updates.push(
                    values
                        .first()
                        .map(|item| item["message"].as_str().unwrap().to_owned()),
                );
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(updates, [Some("outer".into()), Some("inner".into()), None]);
}

#[test]
fn discarding_a_buffer_cannot_rebind_old_errors_to_disk_or_another_version() {
    let mut published = Published::default();
    let uri = "file:///A/src/B/src/User.psc";
    let entry = issue("inner", Some(7), "unsaved");
    let path = entry.path.clone();
    published.entries.insert(uri.into(), entry);
    assert!(published.can_retain(uri, "inner", &path, Some(7)));
    assert!(!published.can_retain(uri, "inner", &path, None));
    assert!(!published.can_retain(uri, "inner", &path, Some(8)));
    assert!(!published.can_retain(uri, "outer", &path, Some(7)));
}

#[test]
fn uri_changes_clear_the_old_spelling_before_republishing() {
    let mut published = Published::default();
    let old = "file:///A/src/B/src/User.psc";
    let opened = "file:///link/User.psc";
    published
        .entries
        .insert(old.into(), issue("inner", None, "saved"));
    let mut live = SessionDocuments::default();
    live.open(opened, 4, Arc::from("source"), |_| {
        Some("A/src/B/src/User.psc".into())
    })
    .unwrap();
    let mut updates = Vec::new();
    published
        .replace(
            BTreeMap::from([(opened.into(), issue("inner", Some(4), "saved"))]),
            &live,
            |uri, version, values| {
                updates.push((uri.to_owned(), version, values.len()));
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(
        updates,
        [(old.into(), None, 0), (opened.into(), Some(4), 1)]
    );
}
