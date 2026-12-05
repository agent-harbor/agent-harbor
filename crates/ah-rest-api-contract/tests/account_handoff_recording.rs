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

use ah_domain_types::{AccountLineageReason, DataSourceGovernance};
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
