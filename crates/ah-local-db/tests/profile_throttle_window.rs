// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The throttle window one browser profile shares between the chat-history
//! backfill and the account limits browser collector
//! ([`BrowserProfileThrottle`], `specs/Account-Limits-Dashboard.md`
//! § Collectors, "One throttle state per profile, shared with the
//! chat-history backfill"), for windows that do not end on a whole second.
//!
//! A collector computes its window as "now plus a backoff", which carries a
//! fraction of a second. The window is stored to the second (as the backfill
//! writes it); `extend` returns the window now stored, and extending a stored
//! window to a later time moves it.
//!
//! # Mocks
//!
//! None: an in-memory SQLite daemon database with the real migrated schema.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::Database;
use ah_local_db::chat_history::BrowserProfileThrottle;
use chrono::{Duration, TimeZone as _, Utc};
use test_log::TestLog;

/// Fails if a window ending within a second cannot be stored, read back or
/// extended: each `extend` must return the window it stored, to the second.
#[tokio::test]
async fn windows_with_a_fraction_of_a_second_are_stored_and_extended() {
    let mut log = TestLog::new("profile-throttle-subsecond-windows");
    let db = Database::open_in_memory().await.expect("open the daemon database");
    let throttle = BrowserProfileThrottle::new(db.pool());

    let first = Utc.with_ymd_and_hms(2026, 10, 24, 9, 30, 0).single().expect("time");
    let stored = throttle
        .extend(
            "claude",
            "work-a-profile",
            first + Duration::milliseconds(250),
        )
        .await
        .expect("open a window");
    log.record(format!("first window stored as {stored}"));
    assert_eq!(stored, first, "the window is stored to the second");
    assert_eq!(
        throttle.throttled_until("claude", "work-a-profile").await.expect("read"),
        Some(first)
    );

    // A later window, again ending within a second, moves the stored one.
    let later = first + Duration::hours(1);
    let stored = throttle
        .extend(
            "claude",
            "work-a-profile",
            later + Duration::milliseconds(750),
        )
        .await
        .expect("extend the stored window");
    log.record(format!("extended window stored as {stored}"));
    assert_eq!(stored, later);
    assert_eq!(
        throttle.throttled_until("claude", "work-a-profile").await.expect("read"),
        Some(later)
    );

    // An earlier window still never shortens it.
    assert_eq!(
        throttle
            .extend(
                "claude",
                "work-a-profile",
                first + Duration::milliseconds(500)
            )
            .await
            .expect("an earlier window"),
        later
    );
}
