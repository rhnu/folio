use super::*;

#[test]
fn virtual_requests_keep_a_project_until_the_last_read_finishes() {
    let mut pending = PendingQueries::default();
    pending.register("physical".into(), Some("User.psc".into()));
    assert!(!pending.has_virtual_request());
    pending.register("first".into(), None);
    pending.register("second".into(), None);
    pending.finish("first");
    assert!(pending.has_virtual_request());
    pending.cancel("second");
    assert_eq!(pending.poll("second", true, false), DeferredAction::Cancel);
    assert!(!pending.has_virtual_request());
}

#[test]
fn reassignment_cancels_only_the_previous_projects_queries_for_this_document() {
    let path = Path::new("src/nested/src/X.psc");
    let mut previous = PendingQueries::default();
    let mut next = PendingQueries::default();
    for id in ["running", "queued", "deferred"] {
        previous.register(id.into(), Some(path.to_owned()));
    }
    previous.register("other".into(), Some("src/Other.psc".into()));
    previous.register("virtual".into(), None);
    next.register("new".into(), Some(path.to_owned()));
    assert_eq!(previous.poll("deferred", true, false), DeferredAction::Wait);
    assert_eq!(
        previous.cancel_document(path),
        BTreeSet::from(["running".into(), "queued".into(), "deferred".into()])
    );
    assert!(previous.is_cancelled("running"));
    assert!(previous.is_cancelled("queued"));
    // Rebinding may occur after readiness but before the deferred queue drains.
    assert_eq!(
        previous.poll("deferred", false, false),
        DeferredAction::Cancel
    );
    assert_eq!(
        previous.poll("other", false, false),
        DeferredAction::Submit(Some("src/Other.psc".into()))
    );
    assert_eq!(
        previous.poll("virtual", false, false),
        DeferredAction::Submit(None)
    );
    assert!(!next.is_cancelled("new"));
}

#[test]
fn close_retires_deferred_work_even_if_the_same_binding_is_immediately_reopened() {
    let mut pending = PendingQueries::default();
    let path = Path::new("src/X.psc");
    pending.register("old".into(), Some(path.to_owned()));
    pending.cancel_document(path);
    pending.register("new".into(), Some(path.to_owned()));
    assert_eq!(pending.poll("old", true, false), DeferredAction::Cancel);
    assert_eq!(pending.poll("new", true, false), DeferredAction::Wait);
    assert_eq!(
        pending.poll("new", false, false),
        DeferredAction::Submit(Some(path.to_owned()))
    );
    assert!(!pending.cancel("old"));
}
