// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rows of the inbox cursors (`inbox_cursors`, `specs/REST-Service/API.md`
//! § "Inbox cursors", FES-AREQ11, milestone FES-M13), through
//! [`InboxCursorStore`].
//!
//! What the store promises (module docs of `inbox_cursors`): a cursor never
//! moved reads as absent; every move is a compare-and-swap on the version the
//! caller read (`0`: no row yet), so of two devices moving one cursor at once
//! the second's swap fails and it reads again; a swap writes the state it is
//! given, whole.
//!
//! # Mocks
//!
//! None: every test runs against the real migrated schema of an in-memory
//! SQLite database (the table is unserved on hosted PostgreSQL).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{Database, InboxCursorKey, InboxCursorRecord, InboxCursorStore};
use test_log::TestLog;

fn key(org_id: &str, owner_user_id: &str, name: &str) -> InboxCursorKey {
    InboxCursorKey {
        org_id: org_id.to_string(),
        owner_user_id: owner_user_id.to_string(),
        name: name.to_string(),
    }
}

fn state(
    item_id: Option<&str>,
    visited: &[&str],
    lap_start: usize,
    version: u64,
) -> InboxCursorRecord {
    InboxCursorRecord {
        item_id: item_id.map(str::to_string),
        visited: visited.iter().map(|item| item.to_string()).collect(),
        lap_start,
        version,
    }
}

/// Fails if a cursor never moved does not read as absent, if a first move is
/// not stored whole, or if a swap against a version that is no longer stored
/// writes anything.
#[tokio::test]
async fn moves_are_compare_and_swap_on_the_stored_version() {
    let mut log = TestLog::new("inbox_cursor_compare_and_swap");
    let db = Database::open_in_memory().await.expect("open database");
    let mut conn = db.pool().acquire().await.expect("acquire");
    let cursor = key("org-1", "user-1", "triage");

    assert_eq!(
        InboxCursorStore::get(&mut conn, &cursor).await.expect("get"),
        None
    );

    let first = state(Some("item-a"), &["item-a"], 0, 1);
    assert!(
        InboxCursorStore::compare_and_swap(&mut conn, &cursor, 0, &first)
            .await
            .expect("first move"),
        "the first move creates the row"
    );
    assert_eq!(
        InboxCursorStore::get(&mut conn, &cursor).await.expect("get"),
        Some(first.clone())
    );

    // Another device's first move lost the race: nothing is written.
    let rival_first = state(Some("item-z"), &["item-z"], 0, 1);
    assert!(
        !InboxCursorStore::compare_and_swap(&mut conn, &cursor, 0, &rival_first)
            .await
            .expect("rival first move"),
        "a second first move finds the row and writes nothing"
    );

    let second = state(Some("item-b"), &["item-a", "item-b"], 1, 2);
    assert!(
        InboxCursorStore::compare_and_swap(&mut conn, &cursor, 1, &second)
            .await
            .expect("second move")
    );
    // A move computed from the first state is stale now.
    let stale = state(Some("item-c"), &["item-a", "item-c"], 0, 2);
    for expected in [1, 3] {
        assert!(
            !InboxCursorStore::compare_and_swap(&mut conn, &cursor, expected, &stale)
                .await
                .expect("stale move"),
            "expected version {expected} is not the stored one"
        );
    }
    let stored = InboxCursorStore::get(&mut conn, &cursor).await.expect("get");
    log.record(format!("after the stale moves: {stored:?}"));
    assert_eq!(stored, Some(second.clone()));

    // Moving off every item stores no item, and the version written is the
    // one given.
    let parked = state(None, &[], 0, 7);
    assert!(
        InboxCursorStore::compare_and_swap(&mut conn, &cursor, 2, &parked)
            .await
            .expect("third move")
    );
    assert_eq!(
        InboxCursorStore::get(&mut conn, &cursor).await.expect("get"),
        Some(parked)
    );
}

/// Fails if cursors stop being keyed by organization, owner and name.
#[tokio::test]
async fn cursors_are_keyed_by_org_owner_and_name() {
    let mut log = TestLog::new("inbox_cursor_keys");
    let db = Database::open_in_memory().await.expect("open database");
    let mut conn = db.pool().acquire().await.expect("acquire");
    let mine = key("org-1", "user-1", "triage");
    let operator = key("org-1", "", "triage");
    let other_name = key("org-1", "user-1", "review");
    let other_org = key("org-2", "user-1", "triage");

    let moved = state(Some("item-a"), &["item-a"], 0, 1);
    assert!(
        InboxCursorStore::compare_and_swap(&mut conn, &mine, 0, &moved)
            .await
            .expect("move")
    );
    for other in [&operator, &other_name, &other_org] {
        assert_eq!(
            InboxCursorStore::get(&mut conn, other).await.expect("get"),
            None,
            "{other:?} was never moved"
        );
    }
    // Each of them starts its own row at version 0.
    let theirs = state(Some("item-q"), &["item-q"], 0, 1);
    for other in [&operator, &other_name, &other_org] {
        assert!(
            InboxCursorStore::compare_and_swap(&mut conn, other, 0, &theirs)
                .await
                .expect("move"),
            "{other:?} has a row of its own"
        );
    }
    let stored = InboxCursorStore::get(&mut conn, &mine).await.expect("get");
    log.record(format!("mine after the others moved: {stored:?}"));
    assert_eq!(stored, Some(moved));
}

/// Fails if a state the row cannot hold is written instead of refused.
#[tokio::test]
async fn out_of_range_states_are_refused() {
    let mut log = TestLog::new("inbox_cursor_ranges");
    let db = Database::open_in_memory().await.expect("open database");
    let mut conn = db.pool().acquire().await.expect("acquire");
    let cursor = key("org-1", "user-1", "triage");
    let too_far = u64::try_from(i64::MAX).expect("fits") + 1;

    for (what, expected, next) in [
        ("version", 0, state(Some("item-a"), &["item-a"], 0, too_far)),
        (
            "expected version",
            too_far,
            state(Some("item-a"), &["item-a"], 0, 1),
        ),
        (
            "lap start",
            0,
            state(
                Some("item-a"),
                &["item-a"],
                usize::try_from(too_far).expect("64-bit usize"),
                1,
            ),
        ),
    ] {
        let outcome = InboxCursorStore::compare_and_swap(&mut conn, &cursor, expected, &next).await;
        log.record(format!("{what}: {outcome:?}"));
        assert!(outcome.is_err(), "an out-of-range {what} must be refused");
    }
    assert_eq!(
        InboxCursorStore::get(&mut conn, &cursor).await.expect("get"),
        None
    );
}
