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
//! behaviour (commit together) is observed in the database itself. The
//! rollback half is `test_failed_wait_state_write_rolls_back_the_event` in
//! `src/session_wait_state.rs`.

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
        wait_source: None,
        last_message: None,
        gates: None,
        commands: None,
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
        version: 0,
        updated_at: String::new(),
    }
}

/// A hook that records each event it is told of as the session's row
/// (`store_seq` = the event's seq, `state` = its kind), through the real
/// store.
struct RowWritingHook {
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
        Ok(())
    }
}

fn hook() -> (Arc<RowWritingHook>, SharedSessionEventHook) {
    let hook = Arc::new(RowWritingHook {
        calls: AtomicUsize::new(0),
    });
    (hook.clone(), hook)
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
            version: 0,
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

/// The compare-and-set (review finding M8): a writer that read a row writes
/// back only while the row is the one it read. Every write raises
/// `version`, so a status change that leaves both marks alone, a reset that
/// moves a mark back to a value read earlier, and a delete followed by a new
/// row are all seen; and a session that no longer exists gets no row.
#[tokio::test]
async fn replace_if_unchanged_never_overwrites_a_row_written_since_it_was_read() {
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    for id in ["s", "t"] {
        seed_session(&db, id, "2026-11-01T00:00:00Z").await;
    }
    let mut rebuilt = record("s", None);
    rebuilt.origin = WaitStateOrigin::Backfill;
    rebuilt.store_seq = 5;

    // It read no row, and none appeared: written.
    assert!(
        SessionWaitStateStore::replace_if_unchanged(pool, &rebuilt, None)
            .await
            .expect("cas")
    );
    let first = SessionWaitStateStore::get(pool, "s").await.expect("get").expect("row");
    assert!(first.version > 0, "a written row has a version");
    // Read again, unchanged: written, and the version moves on.
    assert!(
        SessionWaitStateStore::replace_if_unchanged(pool, &rebuilt, Some(first.version))
            .await
            .expect("cas")
    );
    let second = SessionWaitStateStore::get(pool, "s").await.expect("get").expect("row");
    assert!(second.version > first.version);
    // A write that moves no mark (a status change) still refuses a writer
    // that read the row before it.
    let mut status = second.clone();
    status.status = Some("cancelled".to_string());
    put(&db, &status).await;
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &rebuilt, Some(second.version))
            .await
            .expect("cas")
    );
    assert_eq!(
        SessionWaitStateStore::get(pool, "s")
            .await
            .expect("get")
            .expect("row")
            .status
            .as_deref(),
        Some("cancelled")
    );

    // It read no row, but a live event created one since: refused.
    let mut other = rebuilt.clone();
    other.session_id = "t".to_string();
    let mut live = record("t", None);
    live.origin = WaitStateOrigin::Partial;
    put(&db, &live).await;
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &other, None)
            .await
            .expect("cas")
    );
    // Deleted and created again after it was read: refused, though the new
    // row's marks equal the old one's.
    let read = SessionWaitStateStore::get(pool, "t").await.expect("get").expect("row");
    SessionWaitStateStore::delete(pool, "t").await.expect("delete");
    put(&db, &live).await;
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &other, Some(read.version))
            .await
            .expect("cas")
    );

    // A session that no longer exists gets no row back.
    let mut gone = rebuilt.clone();
    gone.session_id = "never-known".to_string();
    assert!(
        !SessionWaitStateStore::replace_if_unchanged(pool, &gone, None)
            .await
            .expect("cas")
    );
    assert!(SessionWaitStateStore::get(pool, "never-known").await.expect("get").is_none());
}

#[tokio::test]
async fn the_hook_writes_its_row_in_the_append_transaction_of_every_append_path() {
    let mut log = TestLog::new("wait-state-hook-paths");
    let db = Database::open_in_memory().await.expect("open database");
    let (calls, shared) = hook();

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

/// A recording summary row for `session_id`, as the REST server's maintainer
/// writes one (only the columns the queries under test read matter).
async fn seed_recording(db: &Database, session_id: &str, modified_ms: i64) {
    sqlx::query(
        "INSERT INTO recording_summaries (session_id, org_id, fold_version, file_identity, \
         head_bytes, boundary_bytes, folded_offset, recording_len, recording_modified_ms, \
         agent_event_count, fold_state, updated_at) \
         VALUES (?, ?, 1, 'f', x'', x'', 0, 0, ?, 0, '{}', '2026-11-18T00:00:00Z')",
    )
    .bind(session_id)
    .bind(ah_local_db::DEFAULT_TENANT_ID)
    .bind(modified_ms)
    .execute(db.pool())
    .await
    .expect("seed recording summary");
}

async fn put(db: &Database, row: &SessionWaitStateRecord) {
    let mut tx = SessionWaitStateStore::begin_write(db.pool()).await.expect("begin");
    SessionWaitStateStore::upsert_in_tx(&mut tx, row).await.expect("upsert");
    tx.commit().await.expect("commit");
}

/// The backfill's view of the sessions that exist only as a recording, and
/// its progress over every session the server knows: a `sessions` row or a
/// recording summary, each counted once.
#[tokio::test]
async fn backfill_progress_counts_store_and_recording_only_sessions_once() {
    let mut log = TestLog::new("wait-state-backfill-progress");
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    seed_session(&db, "store-done", "2026-11-01T00:00:00Z").await;
    seed_session(&db, "store-missing", "2026-11-02T00:00:00Z").await;
    // A store session that also has a recording: counted once.
    seed_session(&db, "store-recorded", "2026-11-03T00:00:00Z").await;
    seed_recording(&db, "store-recorded", 50).await;
    seed_recording(&db, "rec-done", 10).await;
    seed_recording(&db, "rec-missing-old", 20).await;
    seed_recording(&db, "rec-partial", 40).await;
    seed_recording(&db, "rec-stale", 30).await;
    for (id, origin, version) in [
        ("store-done", WaitStateOrigin::Live, 2),
        ("store-recorded", WaitStateOrigin::Backfill, 2),
        ("rec-done", WaitStateOrigin::Backfill, 2),
        ("rec-partial", WaitStateOrigin::Partial, 2),
        ("rec-stale", WaitStateOrigin::Backfill, 1),
    ] {
        let mut row = record(id, None);
        row.origin = origin;
        row.fold_version = version;
        put(&db, &row).await;
    }

    let recorded = SessionWaitStateStore::recording_only_missing_or_stale(pool, 10, 2)
        .await
        .expect("recording-only batch");
    log.record(format!("recording-only batch: {recorded:?}"));
    assert_eq!(
        recorded,
        ["rec-partial", "rec-stale", "rec-missing-old"],
        "newest recording first; a store session's recording is the store's"
    );
    assert_eq!(
        SessionWaitStateStore::recording_only_missing_or_stale(pool, 1, 2)
            .await
            .expect("batch"),
        ["rec-partial"]
    );

    let progress = SessionWaitStateStore::progress(pool, 2).await.expect("progress");
    log.record(format!("progress: {progress:?}"));
    // 3 store sessions + 4 recording-only ones; done: store-done,
    // store-recorded, rec-done; unknown: store-missing, rec-missing-old,
    // rec-partial (rec-stale is read as it is, and refolded).
    assert_eq!(
        progress,
        ah_local_db::WaitStateProgress {
            total: 7,
            done: 3,
            unknown: 3,
        }
    );
    let empty = Database::open_in_memory().await.expect("open database");
    assert_eq!(
        SessionWaitStateStore::progress(empty.pool(), 2).await.expect("progress"),
        ah_local_db::WaitStateProgress::default(),
        "no session: nothing to do"
    );
}

/// A status written to the `sessions` table without the row (the daemon's
/// own status writes) is found by comparing the two; recording-only rows and
/// rows that agree are not.
#[tokio::test]
async fn status_drift_finds_rows_whose_status_the_sessions_table_moved() {
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    seed_session(&db, "agrees", "2026-11-01T00:00:00Z").await;
    seed_session(&db, "moved", "2026-11-01T00:00:00Z").await;
    seed_session(&db, "never-projected", "2026-11-01T00:00:00Z").await;
    for (id, status) in [
        ("agrees", Some("running")),
        ("moved", Some("running")),
        ("never-projected", None),
        ("recording-only", Some("running")),
    ] {
        let mut row = record(id, None);
        row.status = status.map(str::to_string);
        put(&db, &row).await;
    }
    sqlx::query("UPDATE sessions SET status = 'interrupted' WHERE id = 'moved'")
        .execute(pool)
        .await
        .expect("move the status");

    let mut drift = SessionWaitStateStore::status_drift(pool, None).await.expect("drift");
    drift.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    assert_eq!(
        drift,
        [
            ah_local_db::StatusDrift {
                session_id: "moved".to_string(),
                row_status: Some("running".to_string()),
                session_status: "interrupted".to_string(),
            },
            ah_local_db::StatusDrift {
                session_id: "never-projected".to_string(),
                row_status: None,
                session_status: "running".to_string(),
            },
        ]
    );
    let narrowed = SessionWaitStateStore::status_drift(
        pool,
        Some(&["moved".to_string(), "agrees".to_string()]),
    )
    .await
    .expect("drift");
    assert_eq!(
        narrowed.iter().map(|d| d.session_id.as_str()).collect::<Vec<_>>(),
        ["moved"]
    );
}

/// The listing's scope, for a known set of ids: the organization's rows,
/// narrowed to a team's and the organization-level ones when a team is
/// active; unknown ids are left out.
#[tokio::test]
async fn list_by_ids_reads_only_the_named_sessions_in_scope() {
    let db = Database::open_in_memory().await.expect("open database");
    let pool = db.pool();
    let org = ah_local_db::DEFAULT_TENANT_ID;
    for id in ["a", "b", "c"] {
        ah_local_db::models::test_insert_minimal_session_row(pool, id, org)
            .await
            .expect("insert");
    }
    sqlx::query(
        "UPDATE sessions SET team_id = '22222222-2222-2222-2222-222222222222' WHERE id = 'c'",
    )
    .execute(pool)
    .await
    .expect("team");
    let tenant = ah_local_db::TenantContext::default();
    let store = ah_local_db::models::SessionStore::new(pool, &tenant);
    let ids = |records: Vec<ah_local_db::models::SessionRecord>| {
        let mut ids: Vec<String> = records.into_iter().map(|record| record.id).collect();
        ids.sort();
        ids
    };
    let wanted = ["a".to_string(), "c".to_string(), "missing".to_string()];
    assert_eq!(
        ids(store.list_by_ids(&wanted).await.expect("list")),
        ["a", "c"]
    );
    let other_team = ah_local_db::models::SessionStore::new(pool, &tenant).with_team(Some(
        ah_local_db::TeamId::new("33333333-3333-3333-3333-333333333333").expect("team id"),
    ));
    assert_eq!(
        ids(other_team.list_by_ids(&wanted).await.expect("list")),
        ["a"],
        "another team's session is out of scope"
    );
    assert!(store.list_by_ids(&[]).await.expect("list").is_empty());
}
