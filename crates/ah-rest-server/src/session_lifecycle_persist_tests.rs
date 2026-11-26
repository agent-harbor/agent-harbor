// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the persisted session lifecycle journal (HHP-M3 L9). The restart
//! of a real server is tested in `tests/lifecycle_journal_restart.rs`.

use ah_rest_api_contract::{SessionLifecycleKind, SessionLifecycleResyncReason};

use super::*;
use crate::session_lifecycle::{RESTORE_GAP, SessionLifecycleJournal, SubscriptionStart};
use crate::test_harness::rest_harness::RestHarness;

/// A session as the server builds one, with `id` and `status`.
fn session(id: &str, status: SessionStatus) -> ah_rest_api_contract::Session {
    static TEMPLATE: std::sync::OnceLock<ah_rest_api_contract::Session> =
        std::sync::OnceLock::new();
    let template = TEMPLATE.get_or_init(|| {
        std::thread::spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(async {
                    use crate::models::SessionStore;
                    let store = crate::models::InMemorySessionStore::new();
                    let id = store
                        .create_session(&RestHarness::sample_task_request())
                        .await
                        .expect("create")
                        .remove(0);
                    store.get_session(&id).await.expect("read").expect("session").session
                })
        })
        .join()
        .expect("template thread")
    });
    let mut session = template.clone();
    session.id = id.to_string();
    session.status = status;
    session.org_id = Some(ah_local_db::DEFAULT_TENANT_ID.to_string());
    session
}

fn replayed(start: &SubscriptionStart) -> Vec<(u64, String, SessionLifecycleKind)> {
    match start {
        SubscriptionStart::Replay(records) => records
            .iter()
            .map(|record| {
                (
                    record.seq,
                    record.event.session_id.clone(),
                    record.event.kind,
                )
            })
            .collect(),
        SubscriptionStart::Resync(reason) => panic!("a resync ({reason:?}), not a replay"),
    }
}

fn resync_reason(start: &SubscriptionStart) -> SessionLifecycleResyncReason {
    match start {
        SubscriptionStart::Resync(reason) => *reason,
        SubscriptionStart::Replay(records) => panic!("a replay of {}, not a resync", records.len()),
    }
}

/// A journal with a running `a`, a completed `b` and a team-owned running
/// `c`, as a previous process left it.
fn previous_journal() -> SessionLifecycleJournal {
    let journal = SessionLifecycleJournal::new();
    journal.session_created(&session("a", SessionStatus::Queued), Some(None));
    journal.session_updated(&session("a", SessionStatus::Running), None, Some(None));
    journal.session_created(&session("b", SessionStatus::Running), None);
    journal.session_updated(&session("b", SessionStatus::Completed), None, None);
    journal.session_created(
        &session("c", SessionStatus::Running),
        Some(Some("team-1".into())),
    );
    journal
}

#[test]
fn a_snapshot_survives_its_file_format() {
    let snapshot = previous_journal().snapshot();
    assert_eq!(snapshot.head, 5);
    let mut active = snapshot.active.clone();
    active.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        active
            .iter()
            .map(|(id, status, _, team)| (id.as_str(), status.clone(), team.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("a", SessionStatus::Running, Some(None)),
            (
                "c",
                SessionStatus::Running,
                Some(Some("team-1".to_string()))
            ),
        ],
        "only the active sessions, each with its team scope (an ended one is dropped)"
    );
    let decoded = decode(&encode(&snapshot).expect("encode")).expect("decode");
    assert_eq!(
        decoded, snapshot,
        "every team scope round-trips, the unknown one included"
    );
}

#[test]
fn a_file_of_another_format_is_refused() {
    let bad = br#"{"version":99,"epoch":"e","head":1,"window":[],"active":[]}"#;
    assert!(decode(bad).is_err());
}

#[test]
fn a_restored_journal_replays_what_a_cursor_missed_and_resyncs_lost_positions() {
    let previous = previous_journal();
    let epoch = previous.epoch().to_string();
    let snapshot = previous.snapshot();
    let journal = SessionLifecycleJournal::new();
    assert!(journal.restore(snapshot.clone()));
    assert_eq!(journal.epoch(), epoch, "the same epoch");
    assert_eq!(journal.head(), 5 + RESTORE_GAP);

    // A daemon that had seen everything persisted: nothing to replay.
    assert!(replayed(&journal.subscribe(Some(&format!("{epoch}-5"))).start).is_empty());
    // One that had seen up to 3: the persisted changes after it.
    assert_eq!(
        replayed(&journal.subscribe(Some(&format!("{epoch}-3"))).start),
        vec![
            (4, "b".to_string(), SessionLifecycleKind::SessionCompleted),
            (5, "c".to_string(), SessionLifecycleKind::SessionCreated),
        ]
    );
    // A position the previous process may have assigned after persisting.
    assert_eq!(
        resync_reason(&journal.subscribe(Some(&format!("{epoch}-6"))).start),
        SessionLifecycleResyncReason::CursorExpired
    );
    // The position a client is given after the restart is a real one.
    let head = journal.head();
    assert!(replayed(&journal.subscribe(Some(&journal.cursor(head))).start).is_empty());
    // Changes after the restart are numbered past the gap and replayed.
    journal.session_updated(&session("a", SessionStatus::Completed), None, Some(None));
    assert_eq!(
        replayed(&journal.subscribe(Some(&format!("{epoch}-5"))).start),
        vec![(
            head + 1,
            "a".to_string(),
            SessionLifecycleKind::SessionCompleted
        )]
    );
    // Another epoch still resyncs.
    assert_eq!(
        resync_reason(&journal.subscribe(Some("someotherepoch00-5")).start),
        SessionLifecycleResyncReason::UnknownEpoch
    );
}

#[test]
fn a_restored_journal_deduplicates_against_what_it_published_before() {
    let journal = SessionLifecycleJournal::new();
    assert!(journal.restore(previous_journal().snapshot()));
    let head = journal.head();
    // `a` was published running: the same status again is no change.
    journal.session_updated(&session("a", SessionStatus::Running), None, Some(None));
    assert_eq!(journal.head(), head);
    let snapshot = journal.snapshot();
    assert!(
        snapshot.active.iter().any(|(id, ..)| id == "a"),
        "a restore keeps the active set"
    );
}

#[test]
fn a_journal_that_recorded_or_was_read_is_not_restored() {
    let snapshot = previous_journal().snapshot();
    let recorded = SessionLifecycleJournal::new();
    recorded.session_created(&session("x", SessionStatus::Queued), Some(None));
    assert!(!recorded.restore(snapshot.clone()));
    let read = SessionLifecycleJournal::new();
    let _ = read.epoch();
    assert!(!read.restore(snapshot));
}

#[test]
fn the_journal_file_is_beside_the_database_and_written_atomically() {
    assert_eq!(journal_path(":memory:"), None);
    assert_eq!(journal_path(""), None);
    let dir = tempfile::tempdir().expect("temp dir");
    let database = dir.path().join("hub.sqlite");
    let path = journal_path(&database.to_string_lossy()).expect("a file database");
    assert_eq!(path, dir.path().join("hub.sqlite.lifecycle-journal.json"));
    assert_eq!(read(&path).expect("read"), None, "no journal yet");
    let snapshot = previous_journal().snapshot();
    write(&path, &snapshot).expect("write");
    assert_eq!(read(&path).expect("read"), Some(snapshot));
    assert!(!dir.path().join("hub.sqlite.lifecycle-journal.json.tmp").exists());
}
