// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session's account handoff travels in its recording (FM2 Spec Changes
//! record 20; `specs/Persistent-Agents.md` § Seeding a session, "A seeded
//! parent's history exposure"; `specs/Credentials-Management.md` § Durable
//! Persistence and Lifecycle Preservation).
//!
//! The recording carries a `SessionAccountHandoff` event written at session
//! start and again whenever the handoff changes, and replaying the recording
//! reconstructs the handoff as it stands at any point of it, as replaying it
//! reconstructs the account lineage.
//!
//! No mocks: the real contract types, their JSON (the `.ahr` payload and the
//! durable log form) and their SSZ (the runner wire form).

use ah_domain_types::{
    AccountLineageReason, DataSourceGovernance, SessionAccountAffinity, WorkspaceFacts,
};
use ah_rest_api_contract::{
    SessionEvent, SwitchOsAccountHandoff, durable_session_event, replay_account_handoff,
};
use ssz::{Decode, Encode};

fn handoff(account: &str, repositories: &[&str], sources: &[&str]) -> SwitchOsAccountHandoff {
    SwitchOsAccountHandoff {
        associated_account: Some(account.to_string()),
        associated_provider: Some("anthropic".to_string()),
        effective_allowed_providers: Some(vec!["anthropic".to_string()]),
        effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
        history_exposed_repositories: repositories.iter().map(|r| r.to_string()).collect(),
        governing_data_sources: sources
            .iter()
            .map(|source| DataSourceGovernance {
                source: source.to_string(),
                allowed_providers: None,
                allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
            })
            .collect(),
        workspace_facts: None,
    }
}

/// Each event as the recording stores it (its JSON payload) and as a runner
/// sends it (SSZ), read back.
fn through_the_recording(events: &[SessionEvent]) -> Vec<SessionEvent> {
    events
        .iter()
        .map(|event| {
            let (_, payload) = durable_session_event(event).expect("encode");
            let from_json: SessionEvent = serde_json::from_str(&payload).expect("decode JSON");
            let from_ssz = SessionEvent::from_ssz_bytes(&event.as_ssz_bytes()).expect("decode SSZ");
            assert_eq!(from_json, from_ssz, "the two forms agree");
            from_json
        })
        .collect()
}

/// A recording written at start (`corp-a`, exposed to `api`), changed when a
/// data source joined the governing set and a second repository was exposed,
/// and then switched to `corp-b` by a rotation. Replaying the whole recording
/// gives the latest handoff on the switched account; replaying a prefix gives
/// the handoff as of that prefix.
#[test]
fn the_account_handoff_is_written_at_start_and_on_change_and_replays() {
    let started = handoff("corp-a", &["api"], &[]);
    let grown = handoff("corp-a", &["api", "billing"], &["directory:finance"]);
    let recording = through_the_recording(&[
        SessionEvent::session_started_bound(Some("corp-a"), Some("anthropic"), None, 10),
        SessionEvent::session_account_handoff(&started, 11),
        SessionEvent::user_input("look at the books".to_string(), "text", None, None, 12),
        SessionEvent::session_account_handoff(&grown, 13),
        SessionEvent::thought("reading".to_string(), None, 14),
        SessionEvent::session_account_switched(
            Some("corp-a"),
            "corp-b",
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            15,
        ),
    ]);

    assert_eq!(
        recording[1].account_handoff().as_ref(),
        Some(&started),
        "the event carries the handoff it was written with"
    );
    assert_eq!(
        replay_account_handoff(&recording[..3]),
        Some(started.clone()),
        "as of the first turn: the handoff written at start"
    );
    let mut expected = grown.clone();
    expected.associated_account = Some("corp-b".to_string());
    assert_eq!(
        replay_account_handoff(&recording),
        Some(expected),
        "the whole recording: the grown exposure, on the account the rotation switched to"
    );
}

/// A recording written before the recording carried the handoff has none, so
/// a replay reconstructs none (the caller keeps its own fallback; the spec
/// leaves how to derive such a parent's exposure open).
#[test]
fn a_recording_without_a_handoff_replays_to_none() {
    let recording = through_the_recording(&[
        SessionEvent::session_started_bound(Some("corp-a"), Some("anthropic"), None, 10),
        SessionEvent::user_input("hello".to_string(), "text", None, None, 11),
    ]);
    assert_eq!(replay_account_handoff(&recording), None);
}

/// FM2 Spec Changes record 23: the workspace facts travel in the handoff
/// like the rest of the record. A session row's facts reach its handoff
/// (`from_affinity`) and come back out of a replay of the recording (JSON
/// and SSZ) and as the affinity a migration binds (`policy`), beside the
/// exposure set and not in it.
#[test]
fn the_workspace_facts_travel_in_the_handoff() {
    let facts = WorkspaceFacts {
        repositories: vec!["api".to_string(), "personal".to_string()],
        view_is_subset: true,
    };
    let row = SessionAccountAffinity {
        associated_account: Some("corp-a".to_string()),
        history_exposed_repositories: vec!["api".to_string()],
        workspace_facts: Some(facts.clone()),
        ..SessionAccountAffinity::default()
    };
    let handoff = SwitchOsAccountHandoff::from_affinity(&row);
    assert_eq!(handoff.workspace_facts, Some(facts.clone()));
    let recording = through_the_recording(&[
        SessionEvent::session_started_bound(Some("corp-a"), Some("anthropic"), None, 10),
        SessionEvent::session_account_handoff(&handoff, 11),
    ]);
    let replayed = replay_account_handoff(&recording).expect("the recording carries it");
    assert_eq!(replayed, handoff);
    let policy = replayed.policy();
    assert_eq!(policy.workspace_facts, Some(facts));
    assert_eq!(
        policy.history_exposed_repositories,
        vec!["api".to_string()],
        "the parked repository is a fact, not exposure"
    );
}

/// A handoff written before the workspace facts were recorded (its JSON has
/// no `workspace_facts` key) still parses and replays, with no facts; the
/// one an import writes (facts of no repository, a whole view) is kept apart
/// from it.
#[test]
fn a_handoff_without_workspace_facts_still_parses() {
    let older = handoff("corp-a", &["api"], &[]);
    let event = SessionEvent::session_account_handoff(&older, 11);
    let (_, payload) = durable_session_event(&event).expect("encode");
    assert!(
        !payload.contains("workspace_facts"),
        "a handoff without facts writes no key: {payload}"
    );
    let old_json = r#"{"associated_account":"corp-a","history_exposed_repositories":["api"]}"#;
    let parsed: SwitchOsAccountHandoff = serde_json::from_str(old_json).expect("older JSON");
    assert_eq!(parsed.workspace_facts, None);
    assert_eq!(parsed.history_exposed_repositories, vec!["api".to_string()]);
    let recording = through_the_recording(&[event]);
    assert_eq!(
        replay_account_handoff(&recording).and_then(|handoff| handoff.workspace_facts),
        None
    );

    let imported = SwitchOsAccountHandoff {
        workspace_facts: Some(WorkspaceFacts::default()),
        ..SwitchOsAccountHandoff::default()
    };
    let recording = through_the_recording(&[SessionEvent::session_account_handoff(&imported, 1)]);
    assert_eq!(replay_account_handoff(&recording), Some(imported));
}

/// FM2 Spec Changes record 23's merge rule, applied to the recording: a
/// handoff that carries no workspace facts keeps the latest facts an earlier
/// handoff carried, as a write without facts keeps the row's. A session that
/// two writers see (the executor's producer, whose row holds the launch's
/// facts, and the REST server's store, whose row has none) therefore
/// replays to the launch's facts whichever wrote last; a later handoff with
/// other facts (a later launch of the session) replaces them. The rest of
/// the handoff is the last one's, as before.
#[test]
fn a_handoff_without_workspace_facts_keeps_the_facts_an_earlier_one_carried() {
    let launch = WorkspaceFacts {
        repositories: vec!["api".to_string(), "personal".to_string()],
        view_is_subset: true,
    };
    let mut from_the_executor = handoff("corp-a", &["api"], &[]);
    from_the_executor.workspace_facts = Some(launch.clone());
    let from_the_server = handoff("corp-a", &["api", "billing"], &[]);
    let recording = through_the_recording(&[
        SessionEvent::session_account_handoff(&from_the_executor, 10),
        SessionEvent::user_input("look".to_string(), "text", None, None, 11),
        SessionEvent::session_account_handoff(&from_the_server, 12),
    ]);
    let replayed = replay_account_handoff(&recording).expect("a handoff");
    let mut expected = from_the_server.clone();
    expected.workspace_facts = Some(launch.clone());
    assert_eq!(
        replayed, expected,
        "the server's later handoff, with the executor's facts kept"
    );

    let relaunch = WorkspaceFacts {
        repositories: vec!["api".to_string()],
        view_is_subset: false,
    };
    let mut resumed = handoff("corp-a", &["api", "billing"], &[]);
    resumed.workspace_facts = Some(relaunch.clone());
    let recording = through_the_recording(&[
        SessionEvent::session_account_handoff(&from_the_executor, 10),
        SessionEvent::session_account_handoff(&from_the_server, 12),
        SessionEvent::session_account_handoff(&resumed, 13),
        SessionEvent::session_account_handoff(&from_the_server, 14),
    ]);
    assert_eq!(
        replay_account_handoff(&recording).and_then(|handoff| handoff.workspace_facts),
        Some(relaunch),
        "a later launch's facts replace the earlier ones, and survive a later handoff without"
    );
}

/// FM2 Spec Changes records 20 and 23: the exposure record never shrinks and
/// every writer merges, so replaying a recording folds each handoff into the
/// ones before it with the merge the session row applies
/// (`SessionAccountAffinity::keep_exposure_of`). A REST-launched session's
/// recording holds the executor producer's handoff (repositories, a data
/// source, a narrowed account allow-list) and, later, the REST server's
/// handoff from its own row, which holds none of that (the empty handoff):
/// the replay keeps the full exposure set and the narrowed allow-lists, and
/// the binding is the last handoff's.
#[test]
fn a_later_smaller_handoff_does_not_shrink_the_replayed_exposure() {
    let mut from_the_executor = handoff("corp-a", &["api", "billing"], &["directory:finance"]);
    from_the_executor.effective_allowed_accounts = Some(vec!["corp-a".to_string()]);
    let from_the_server = SwitchOsAccountHandoff::default();
    let recording = through_the_recording(&[
        SessionEvent::session_account_handoff(&from_the_executor, 10),
        SessionEvent::user_input("look".to_string(), "text", None, None, 11),
        SessionEvent::session_account_handoff(&from_the_server, 12),
    ]);
    let replayed = replay_account_handoff(&recording).expect("a handoff");
    assert_eq!(
        replayed.history_exposed_repositories,
        vec!["api".to_string(), "billing".to_string()],
        "the exposed repositories stay"
    );
    assert_eq!(
        replayed.governing_data_sources, from_the_executor.governing_data_sources,
        "the data source stays in the governing set"
    );
    assert_eq!(
        replayed.effective_allowed_accounts,
        Some(vec!["corp-a".to_string()]),
        "the account allow-list stays narrowed"
    );
    assert_eq!(
        replayed.effective_allowed_providers,
        Some(vec!["anthropic".to_string()]),
        "the provider allow-list stays narrowed"
    );
    assert_eq!(
        replayed.associated_account, None,
        "the binding is the last handoff's"
    );

    // A later handoff that narrows further is written, and one that adds a
    // repository adds it.
    let mut narrower = handoff("corp-b", &["docs"], &[]);
    narrower.effective_allowed_accounts = Some(vec!["corp-b".to_string()]);
    let recording = through_the_recording(&[
        SessionEvent::session_account_handoff(&from_the_executor, 10),
        SessionEvent::session_account_handoff(&narrower, 12),
    ]);
    let replayed = replay_account_handoff(&recording).expect("a handoff");
    assert_eq!(
        replayed.history_exposed_repositories,
        vec!["docs".to_string(), "api".to_string(), "billing".to_string()]
    );
    assert_eq!(
        replayed.effective_allowed_accounts,
        Some(Vec::new()),
        "disjoint allow-lists permit nothing"
    );
    assert_eq!(replayed.associated_account.as_deref(), Some("corp-b"));
}
