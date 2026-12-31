use super::*;
use crate::server::documents::SessionDocuments;

fn routed() -> OpenUris {
    let mut live = SessionDocuments::default();
    live.open(
        "file:///shared/Source.psc",
        1,
        "ScriptName Source".into(),
        |_| Some("shared/Source.psc".into()),
    )
    .unwrap();
    live.opened
}

#[test]
fn the_last_close_keeps_one_project_and_a_reopened_project_becomes_active_again() {
    let mut state = Residency::default();
    let active = routed();
    let idle = OpenUris::default();
    assert_eq!(
        state.evictions(
            [("z", &idle), ("a", &active)].into_iter(),
            Some("z"),
            |_| false
        ),
        [] as [String; 0]
    );
    assert_eq!(
        state.evictions([("z", &idle), ("a", &idle)].into_iter(), Some("a"), |_| {
            false
        }),
        ["z"]
    );
    assert_eq!(
        state.evictions([("a", &active), ("b", &idle)].into_iter(), None, |_| false),
        [] as [String; 0]
    );
    // A provider change may detach the last buffer without an explicit close.
    assert_eq!(
        state.evictions([("a", &idle), ("b", &idle)].into_iter(), None, |_| false),
        ["b"]
    );
}

#[test]
fn all_consumers_remain_active_until_the_shared_input_closes() {
    let mut state = Residency::default();
    let active = routed();
    let idle = OpenUris::default();
    let shared = [
        ("outer", &active),
        ("owner", &active),
        ("consumer", &active),
        ("prior", &idle),
    ];
    assert_eq!(
        state.evictions(shared.into_iter(), None, |_| false),
        [] as [String; 0]
    );
    let closed = [
        ("outer", &idle),
        ("owner", &idle),
        ("consumer", &idle),
        ("prior", &idle),
    ];
    assert_eq!(
        state.evictions(closed.into_iter(), Some("owner"), |_| false),
        ["outer", "consumer", "prior"]
    );
}

#[test]
fn read_only_declarations_keep_their_project_until_the_last_document_closes() {
    let mut state = Residency::default();
    let idle = OpenUris::default();
    let projects = [("a", &idle), ("b", &idle)];
    state.open_declaration("a", "Actor".into());
    state.open_declaration("a", "Game".into());
    assert_eq!(
        state.evictions(projects.into_iter(), Some("b"), |_| false),
        [] as [String; 0]
    );
    state.close_declaration("a", "Actor");
    assert_eq!(
        state.evictions(projects.into_iter(), Some("a"), |_| false),
        [] as [String; 0]
    );
    state.close_declaration("a", "Game");
    assert_eq!(
        state.evictions(projects.into_iter(), Some("a"), |_| false),
        ["b"]
    );
}

#[test]
fn only_open_declarations_need_their_retired_project_when_its_manifest_returns() {
    let mut state = Residency::default();
    state.open_declaration("a", "Actor".into());
    state.open_declaration("a", "Game".into());
    state.retired("a", 4);
    state.retired("b", 6);
    assert!(state.has_declarations("a"));
    assert!(!state.has_declarations("b"));
    state.close_declaration("a", "Actor");
    assert!(state.has_declarations("a"));
    state.close_declaration("a", "Game");
    assert!(!state.has_declarations("a"));
}

#[test]
fn reopening_cannot_reuse_a_retired_generation_even_after_another_project_closes() {
    let mut state = Residency::default();
    state.retired("old", 18);
    state.retired("other", 2);
    assert!(state.generation_floor() >= 18);
}

#[test]
fn concurrent_requests_before_did_open_delay_retirement_until_content_is_ready() {
    let mut state = Residency::default();
    let idle = OpenUris::default();
    let projects = [("a", &idle), ("b", &idle)];
    assert_eq!(
        state.evictions(projects.into_iter(), Some("b"), |id| id == "a"),
        [] as [String; 0]
    );
    assert!(state.recheck);
    state.open_declaration("a", "Actor".into());
    assert_eq!(
        state.evictions(projects.into_iter(), None, |_| false),
        [] as [String; 0]
    );
    assert!(!state.recheck);
    state.close_declaration("a", "Actor");
    assert_eq!(
        state.evictions(projects.into_iter(), Some("a"), |_| false),
        ["b"]
    );
}
