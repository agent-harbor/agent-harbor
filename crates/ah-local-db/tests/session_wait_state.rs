// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The persisted per-session wait state's store and the in-transaction
//! session-event hook (milestone M1 of the persisted wait state, plan §§1–2).
//!
//! Every test runs against a real SQLite database migrated from genesis and
//! goes through the production append paths (`SessionEventStore::append`,
//! `append_fenced`, the delivery journal's projection append). The hook in
//! these tests is a small recording hook, not a mock of anything the product
//! runs: this crate does not know the REST fold, so the hook is the seam the
//! REST server plugs it into, and the test hook writes a real
//! `session_wait_state` row through the real store so that the transaction
//! behaviour (commit together, roll back together) is observed in the
//! database itself.

#[path = "support/test_log.rs"]
mod test_log;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_local_db::{
    AppendedSessionEvent, Database, SessionDeliveryEvent, SessionDeliveryStore, SessionEventHook,
    SessionEventStore, SessionWaitStateRecord, SessionWaitStateStore, SharedSessionEventHook,
    WaitStateOrigin,
};
use test_log::TestLog;

fn record(session_id: &str, org: Option<&str>) -> SessionWaitStateRecord {
    SessionWaitStateRecord {
        session_id: session_id.to_string(),
        org_id: org.map(str::to_string),
        team_id: None,
        state: None,
        state_source: None,
        state_since: None,
        needs_input: false,
        kind: None,
        entered_at: None,
        question: None,
        request_id: None,
        budget: None,
        counts: None,
        unobservable: None,
        sources: None,
        status: None,
        fold: "{}".to_string(),
        fold_version: 1,
        origin: WaitStateOrigin::Live,
        store_seq: 0,
        recording_seq: 0,
        route: None,
        alive: None,
        runner_lease_until: None,
        manager_due_at: None,
        updated_at: String::new(),
    }
}

/// A hook that records each event it is told of as the session's row
/// (`store_seq` = the event's seq, `state` = its kind), through the real
/// store, and then fails when `fail` is set.
struct RowWritingHook {
    fail: bool,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl SessionEventHook for RowWritingHook {
    async fn after_append(
        &self,
        conn: &mut sqlx::AnyConnection,
        event: AppendedSessionEvent<'_>,
    ) -> ah_local_db::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut row = SessionWaitStateStore::get_in_tx(conn, event.session_id)
            .await?
            .unwrap_or_else(|| record(event.session_id, None));
        row.store_seq = event.seq;
        row.state = Some(event.kind.to_string());
        SessionWaitStateStore::upsert_in_tx(conn, &row).await?;
        if self.fail {
            return Err(ah_local_db::Error::generic("the hook refuses this event"));
        }
        Ok(())
    }
}

fn hook(fail: bool) -> (Arc<RowWritingHook>, SharedSessionEventHook) {
    let hook = Arc::new(RowWritingHook {
        fail,
        calls: AtomicUsize::new(0),
    });
    (hook.clone(), hook)
}

async fn event_count(db: &Database, session_id: &str) -> usize {
    SessionEventStore::new(db.pool())
        .read_after(session_id, 0)
        .await
        .expect("read events")
        .len()
}

async fn seed_session(db: &Database, session_id: &str, started_at: &str) {
    sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
        .bind(session_id)
        .bind(started_at)
        .execute(db.pool())
        .await
        .expect("seed session");
}

#[tokio::test]
async fn wait_state_rows_round_trip_and_are_read_by_id_org_and_wait() {
    let mut log = TestLog::new("wait-state-round-trip");
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();

    let mut waiting = record("s-wait", Some("org-a"));
    waiting.needs_input = true;
    waiting.kind = Some("blocked_question".to_string());
    waiting.entered_at = Some("2026-11-17T10:00:00.000Z".to_string());
    waiting.state = Some("waiting_on_operator".to_string());
    waiting.state_since = Some(1_763_373_600_000);
    waiting.alive = Some(true);
    waiting.origin = WaitStateOrigin::Partial;
    waiting.store_seq = 7;
    waiting.recording_seq = 3;
    let mut other_org = record("s-other", Some("org-b"));
    other_org.needs_input = true;
    other_org.entered_at = Some("2026-11-17T09:00:00.000Z".to_string());
    let idle = record("s-idle", Some("org-a"));
    for row in [&waiting, &other_org, &idle] {
        let mut tx = SessionWaitStateStore::begin_write(pool).await.expect("begin");
        SessionWaitStateStore::upsert_in_tx(&mut tx, row).await.expect("upsert");
        tx.commit().await.expect("commit");
    }

    let read = SessionWaitStateStore::get(pool, "s-wait").await.expect("get").expect("row");
    log.record(format!("read={read:?}"));
    assert!(!read.updated_at.is_empty(), "the store sets updated_at");
    assert_eq!(
        SessionWaitStateRecord {
            updated_at: String::new(),
            ..read
        },
        waiting
    );

    let many = SessionWaitStateStore::get_many(
        pool,
        &[
            "s-wait".to_string(),
            "s-idle".to_string(),
            "s-missing".to_string(),
        ],
    )
    .await
    .expect("get_many");
    let mut ids: Vec<_> = many.iter().map(|row| row.session_id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["s-idle", "s-wait"]);

    let org_a = SessionWaitStateStore::waiting(pool, Some("org-a")).await.expect("waiting");
    assert_eq!(
        org_a.iter().map(|row| row.session_id.as_str()).collect::<Vec<_>>(),
        ["s-wait"]
    );
    let all = SessionWaitStateStore::waiting(pool, None).await.expect("waiting");
    assert_eq!(
        all.iter().map(|row| row.session_id.as_str()).collect::<Vec<_>>(),
        ["s-other", "s-wait"],
        "oldest wait first"
    );

    SessionWaitStateStore::delete(pool, "s-wait").await.expect("delete");
    assert!(SessionWaitStateStore::get(pool, "s-wait").await.expect("get").is_none());
}

#[tokio::test]
async fn missing_or_stale_lists_sessions_without_a_complete_current_row_newest_first() {
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    seed_session(&db, "old-missing", "2026-11-01T00:00:00Z").await;
    seed_session(&db, "new-missing", "2026-11-03T00:00:00Z").await;
    seed_session(&db, "partial", "2026-11-02T00:00:00Z").await;
    seed_session(&db, "stale", "2026-11-04T00:00:00Z").await;
    seed_session(&db, "current", "2026-11-05T00:00:00Z").await;
    let rows = [
        ("partial", WaitStateOrigin::Partial, 2),
        ("stale", WaitStateOrigin::Backfill, 1),
        ("current", WaitStateOrigin::Live, 2),
    ];
    for (id, origin, version) in rows {
        let mut row = record(id, None);
        row.origin = origin;
        row.fold_version = version;
        let mut tx = SessionWaitStateStore::begin_write(pool).await.expect("begin");
        SessionWaitStateStore::upsert_in_tx(&mut tx, &row).await.expect("upsert");
        tx.commit().await.expect("commit");
    }
    let batch = SessionWaitStateStore::missing_or_stale(pool, 10, 2).await.expect("batch");
    assert_eq!(batch, ["stale", "new-missing", "partial", "old-missing"]);
    let first_two = SessionWaitStateStore::missing_or_stale(pool, 2, 2).await.expect("batch");
    assert_eq!(first_two, ["stale", "new-missing"]);
}

#[tokio::test]
async fn replace_if_unchanged_never_overwrites_a_row_a_live_event_moved() {
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    let mut rebuilt = record("s", None);
    rebuilt.origin = WaitStateOrigin::Backfill;
    rebuilt.store_seq = 5;

    // The backfill read no row, and none appeared: written.
    assert!(
        SessionWaitStateStore::replace_if_unchanged(pool, &rebuilt, None, None)
            .await
            .expect("cas")
    );
    // It read no row, but a live event created one since: refused.
    let mut other = rebuilt.clone();
    other.session_id = "t".to_string();
    let mut live = record("t", None);
    live.origin = WaitStateOrigin::Partial;
    live.store_seq = 9;
    let mut tx = SessionWaitStateStore::begin_write(pool).await.expect("begin");
    SessionWaitStateStore::upsert_in_tx(&mut tx, &live).await.expect("upsert");
    tx.commit().await.expect("commit");
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &other, None, None)
            .await
            .expect("cas")
    );
    // It read marks (9, 0) and they still hold: written.
    assert!(
        SessionWaitStateStore::replace_if_unchanged(pool, &other, Some(9), Some(0))
            .await
            .expect("cas")
    );
    // The row is now at (5, 0): an expectation read before that, (9, 0), is
    // stale and refused.
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &other, Some(9), Some(0))
            .await
            .expect("cas")
    );
    let kept = SessionWaitStateStore::get(pool, "t").await.expect("get").expect("row");
    assert_eq!(kept.origin, WaitStateOrigin::Backfill);
    assert_eq!(kept.store_seq, 5);
}

#[tokio::test]
async fn the_hook_writes_its_row_in_the_append_transaction_of_every_append_path() {
    let mut log = TestLog::new("wait-state-hook-paths");
    let db = Database::open_in_memory().await.expect("open database");
    let (calls, shared) = hook(false);

    let seq = SessionEventStore::new(db.pool())
        .with_hook(Some(shared.clone()))
        .append("s-append", "status", Some("{}"))
        .await
        .expect("append");
    let row = SessionWaitStateStore::get(db.pool(), "s-append")
        .await
        .expect("get")
        .expect("row");
    assert_eq!((row.store_seq, row.state.as_deref()), (seq, Some("status")));

    let fenced = SessionEventStore::new(db.pool())
        .with_hook(Some(shared.clone()))
        .append_fenced("cell", "shard", 1, "s-fenced", "log", None)
        .await
        .expect("append_fenced")
        .expect("unfenced single node");
    let row = SessionWaitStateStore::get(db.pool(), "s-fenced")
        .await
        .expect("get")
        .expect("row");
    assert_eq!((row.store_seq, row.state.as_deref()), (fenced, Some("log")));

    seed_session(&db, "s-projection", "2026-11-17T00:00:00Z").await;
    let projected = SessionDeliveryStore::new(db.pool())
        .with_hook(Some(shared.clone()))
        .append_projection_event_once(
            "s-projection",
            "projection-1",
            0,
            &SessionDeliveryEvent {
                kind: "user_input".to_string(),
                payload: "{}".to_string(),
            },
        )
        .await
        .expect("projection append");
    let row = SessionWaitStateStore::get(db.pool(), "s-projection")
        .await
        .expect("get")
        .expect("row");
    assert_eq!(
        (row.store_seq, row.state.as_deref()),
        (projected, Some("user_input"))
    );
    log.record(format!("hook calls={}", calls.calls.load(Ordering::SeqCst)));
    assert_eq!(calls.calls.load(Ordering::SeqCst), 3);

    // Without a hook nothing is written: the store adds no work of its own.
    SessionEventStore::new(db.pool())
        .append("s-plain", "log", None)
        .await
        .expect("append");
    assert!(SessionWaitStateStore::get(db.pool(), "s-plain").await.expect("get").is_none());
}

#[tokio::test]
async fn a_failing_hook_stores_neither_the_event_nor_the_row() {
    let mut log = TestLog::new("wait-state-hook-rollback");
    let db = Database::open_in_memory().await.expect("open database");
    let (_, failing) = hook(true);

    let appended = SessionEventStore::new(db.pool())
        .with_hook(Some(failing.clone()))
        .append("s-append", "status", Some("{}"))
        .await;
    log.record(format!("append={appended:?}"));
    assert!(appended.is_err(), "the hook's error fails the append");
    assert_eq!(
        event_count(&db, "s-append").await,
        0,
        "the event is rolled back"
    );
    assert!(
        SessionWaitStateStore::get(db.pool(), "s-append").await.expect("get").is_none(),
        "the row is rolled back"
    );

    let fenced = SessionEventStore::new(db.pool())
        .with_hook(Some(failing.clone()))
        .append_fenced("cell", "shard", 1, "s-fenced", "log", None)
        .await;
    assert!(fenced.is_err());
    assert_eq!(event_count(&db, "s-fenced").await, 0);
    assert!(SessionWaitStateStore::get(db.pool(), "s-fenced").await.expect("get").is_none());

    seed_session(&db, "s-projection", "2026-11-17T00:00:00Z").await;
    let projected = SessionDeliveryStore::new(db.pool())
        .with_hook(Some(failing))
        .append_projection_event_once(
            "s-projection",
            "projection-1",
            0,
            &SessionDeliveryEvent {
                kind: "user_input".to_string(),
                payload: "{}".to_string(),
            },
        )
        .await;
    assert!(projected.is_err());
    assert_eq!(event_count(&db, "s-projection").await, 0);
    assert!(
        SessionWaitStateStore::get(db.pool(), "s-projection")
            .await
            .expect("get")
            .is_none()
    );

    // The store is still usable: the next append, without the failing
    // hook, takes seq 1.
    let seq = SessionEventStore::new(db.pool()).append("s-append", "status", None).await;
    assert_eq!(seq.expect("append"), 1);
}
