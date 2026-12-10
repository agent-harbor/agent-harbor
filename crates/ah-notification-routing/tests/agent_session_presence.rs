// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Notification Channel M9 — a session's own `ah agent notifications` records
//! that it is attached ([`MonitorPresence`]), and the LLM API proxy reads that
//! record before its first-response bootstrap.
//!
//! Presence is written and read by different processes — the monitor writes,
//! the proxy reads through a read-only connection — so these tests do the same
//! over one real SQLite file migrated by the real schema.
//!
//! @tag notifications
//! @tag integration
//! @spec specs/Agent-Notification-Channel.md

#[path = "support/agent_queue_harness.rs"]
mod support;

use std::time::Duration;

use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, MONITOR_DELIVERED_READER, MONITOR_PRESENCE_HEARTBEAT,
    MONITOR_PRESENCE_TTL, MONITOR_READER, MonitorObservation, MonitorPresence, PresenceRecord,
};
use chrono::Utc;
use support::{QueueHarness, TestLog, event, kind};

const ORG: &str = "org-1";
const OTHER_ORG: &str = "org-2";
const SESSION: &str = "ses_presence";

fn ago(duration: Duration) -> chrono::DateTime<Utc> {
    Utc::now() - chrono::Duration::from_std(duration).expect("duration")
}

/// A heartbeat makes the session's monitor attached until the TTL passes; a
/// withdrawal ends it at once; neither touches another session or another
/// organization holding the same session id.
#[tokio::test]
async fn presence_is_fresh_for_one_ttl_and_scoped_to_its_session_and_organization() {
    let mut log = TestLog::new("monitor-presence-ttl");
    let harness = QueueHarness::default_deny().await;
    let writer = MonitorPresence::new(harness.store.pool().clone());
    let reader = MonitorPresence::open_read_only(&harness.database_path())
        .await
        .expect("open the presence read-only, as the proxy does");

    assert!(!reader.attached(ORG, SESSION, Utc::now()).await.expect("read"));

    writer
        .heartbeat(ORG, SESSION, 0, ago(Duration::from_secs(1)))
        .await
        .expect("heartbeat");
    assert!(
        reader.attached(ORG, SESSION, Utc::now()).await.expect("read"),
        "fresh"
    );
    assert!(
        !reader.attached(OTHER_ORG, SESSION, Utc::now()).await.expect("read"),
        "other org"
    );
    assert!(
        !reader.attached(ORG, "ses_other", Utc::now()).await.expect("read"),
        "other session"
    );

    let later = Utc::now() + chrono::Duration::from_std(MONITOR_PRESENCE_TTL).expect("ttl");
    assert!(
        !reader.attached(ORG, SESSION, later).await.expect("read"),
        "a monitor killed without withdrawing stops counting once its heartbeat is a TTL old"
    );
    assert!(
        MONITOR_PRESENCE_TTL >= MONITOR_PRESENCE_HEARTBEAT * 3,
        "a reader that misses a heartbeat or two is not mistaken for a dead one"
    );

    writer.withdraw(ORG, SESSION).await.expect("withdraw");
    assert!(
        !reader.attached(ORG, SESSION, Utc::now()).await.expect("read"),
        "withdrawn"
    );
    log.record("presence TTL, withdrawal and scoping hold");
}

/// The presence row is the `monitor` reader's row in the reader-cursor table:
/// its position only moves forward, and the hook reader's cursor beside it is
/// left alone — a monitor's heartbeat never redelivers or swallows a hook's
/// events.
#[tokio::test]
async fn presence_keeps_the_furthest_position_and_leaves_the_hook_cursor_alone() {
    let mut log = TestLog::new("monitor-presence-position");
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        kind("session.finished"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let harness = QueueHarness::with_allowlist(allowlist).await;
    for summary in ["one", "two", "three"] {
        harness
            .queue
            .append(ORG, SESSION, event("session.finished", summary))
            .await
            .expect("append");
    }
    let hook = harness
        .queue
        .drain_for_reader(ORG, SESSION, "native-hook", 2)
        .await
        .expect("drain");
    assert_eq!(hook.events.len(), 2);

    let presence = MonitorPresence::new(harness.store.pool().clone());
    presence.heartbeat(ORG, SESSION, 3, Utc::now()).await.expect("heartbeat");
    presence
        .heartbeat(ORG, SESSION, 1, Utc::now())
        .await
        .expect("an older position");
    let positions: Vec<(String, i64)> = sqlx::query_as(
        "SELECT reader, last_id FROM agent_session_reader_cursors \
         WHERE org_id = ? AND session_id = ? ORDER BY reader",
    )
    .bind(ORG)
    .bind(SESSION)
    .fetch_all(harness.store.pool())
    .await
    .expect("read the cursors");
    log.record(format!("cursors: {positions:?}"));
    assert_eq!(
        positions,
        vec![
            (MONITOR_READER.to_string(), 3),
            // M5: the high-water mark the Active Proxy note skips, kept
            // after the monitor withdraws.
            (MONITOR_DELIVERED_READER.to_string(), 3),
            ("native-hook".to_string(), 2)
        ]
    );
    let rest = harness
        .queue
        .drain_for_reader(ORG, SESSION, "native-hook", 10)
        .await
        .expect("drain");
    assert_eq!(
        rest.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![3]
    );
}

/// The proxy's read-only connection never creates a database and cannot
/// write presence: a missing database is an error, not an empty one.
#[tokio::test]
async fn the_read_only_presence_never_creates_or_writes_the_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing.sqlite");
    assert!(MonitorPresence::open_read_only(&missing).await.is_err());
    assert!(
        !missing.exists(),
        "the read-only open must not create the database"
    );

    let harness = QueueHarness::default_deny().await;
    let reader = MonitorPresence::open_read_only(&harness.database_path()).await.expect("open");
    assert!(
        reader.heartbeat(ORG, SESSION, 0, Utc::now()).await.is_err(),
        "read-only"
    );
}

/// `observe` tells the proxy's re-arm (`specs/Agent-Notification-Channel.md`
/// § "Keeping the monitor armed") apart the three presence states — no
/// record, a fresh one, and a stale one naming the dead monitor's last
/// heartbeat — and how far the session's monitors delivered
/// (`monitor-delivered`), which survives a withdrawal.
#[tokio::test]
async fn observe_reports_absent_fresh_and_stale_presence_and_the_delivered_position() {
    let _log = TestLog::new("monitor-presence-observe");
    let harness = QueueHarness::default_deny().await;
    let writer = MonitorPresence::new(harness.store.pool().clone());
    let reader = MonitorPresence::open_read_only(&harness.database_path())
        .await
        .expect("open the presence read-only, as the proxy does");
    let observe = || async { reader.observe(ORG, SESSION, Utc::now()).await.expect("observe") };

    assert_eq!(
        observe().await,
        MonitorObservation {
            presence: PresenceRecord::Absent,
            delivered: 0
        }
    );
    writer
        .heartbeat(ORG, SESSION, 41, ago(Duration::from_secs(1)))
        .await
        .expect("heartbeat");
    assert_eq!(
        observe().await,
        MonitorObservation {
            presence: PresenceRecord::Fresh,
            delivered: 41
        }
    );
    let dead_at = ago(MONITOR_PRESENCE_TTL + Duration::from_secs(5));
    writer.heartbeat(ORG, SESSION, 41, dead_at).await.expect("heartbeat");
    assert_eq!(
        observe().await,
        MonitorObservation {
            presence: PresenceRecord::Stale {
                updated_at: dead_at.to_rfc3339()
            },
            delivered: 41
        }
    );
    assert_eq!(
        reader.observe(OTHER_ORG, SESSION, Utc::now()).await.expect("observe").presence,
        PresenceRecord::Absent,
        "another organization's session of the same id is not this one"
    );
    writer.withdraw(ORG, SESSION).await.expect("withdraw");
    assert_eq!(
        observe().await,
        MonitorObservation {
            presence: PresenceRecord::Absent,
            delivered: 41
        },
        "a withdrawn monitor leaves no presence, and its deliveries stay recorded"
    );
}
