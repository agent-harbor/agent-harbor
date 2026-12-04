// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The agent-notification queue in the hub's PostgreSQL (FHA-M4,
//! `specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ3: the hub holds no
//! state outside its database), against a real PostgreSQL.
//!
//! No mocks. `DATABASE_URL` names the throwaway cluster
//! `scripts/with-ephemeral-postgres.sh` starts (the tests refuse to pass when it
//! is unset), and each test creates a database of its own.
//!
//! * `a_hub_store_keeps_its_queue_in_postgres_and_opens_no_file`: a store
//!   opened with `NotificationStore::open_postgres_hub` writes the queue to
//!   PostgreSQL, and its SQLite half (an in-memory database) stays empty.
//! * `the_queue_behaves_on_postgres_as_on_sqlite`: append, coalescing,
//!   replacement, retraction, the hook drain, the peek-and-claim protocol and
//!   the monitor's presence, on PostgreSQL, with the outcomes the SQLite queue
//!   tests (`agent_session_queue.rs`, `agent_session_reader_cursor.rs`) assert.
//! * `concurrent_appends_from_two_replicas_get_distinct_ids`: two stores on one
//!   database (two hub replicas) appending to one session at once. Without the
//!   per-session advisory lock (`queue_pool::SessionLock`) two appends compute
//!   the same `MAX(id) + 1` under READ COMMITTED and one fails on the primary
//!   key.
//! * `a_write_by_another_replica_wakes_this_ones_waiters`: the foreign-write
//!   watch on PostgreSQL finds a row another replica committed, including one
//!   that commits after a row with a higher `seq` (the overlap the watch reads).

#[path = "support/agent_queue_harness.rs"]
mod harness;
#[path = "support/ephemeral_postgres.rs"]
mod pg;

use std::sync::Arc;
use std::time::Duration;

use ah_notification_routing::queue_signal::{ForeignQueueWrites, QueueSignals};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, BatchClaim, ClaimOutcome, MonitorPresence,
    NO_EVENT_SEEN, NotificationStore, QueuePool,
};
use harness::{TestLog, event, kind};
use sqlx::Row;

const ORG: &str = "org-1";
const SESSION: &str = "ses_pg_01";
const FINISHED: &str = "session.finished";
const SLOW: &str = "session.slow";

fn allowlist() -> AdmissionAllowlist {
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(kind(FINISHED), AdmissionClass::SpawnedSessionProgress);
    allowlist.register(kind(SLOW), AdmissionClass::SpawnedSessionProgress);
    allowlist
}

async fn hub_store(url: &str) -> NotificationStore {
    NotificationStore::open_postgres_hub(url)
        .await
        .expect("open the hub's notification store")
}

async fn pg_queue_rows(url: &str, session: &str) -> i64 {
    let mut connection = pg::connect(url).await;
    sqlx::query("SELECT count(*) FROM agent_session_events WHERE org_id = $1 AND session_id = $2")
        .bind(ORG)
        .bind(session)
        .fetch_one(&mut connection)
        .await
        .expect("count PostgreSQL queue rows")
        .get(0)
}

#[tokio::test]
async fn a_hub_store_keeps_its_queue_in_postgres_and_opens_no_file() {
    let mut log = TestLog::new("pg-queue-placement");
    let url = pg::fresh_database("nrq").await;
    let store = hub_store(&url).await;
    assert!(
        store.queue_in_postgres(),
        "the hub's queue is in PostgreSQL"
    );
    assert!(store.inbox_in_postgres() && store.routes_in_postgres());
    assert!(matches!(store.queue_pool(), QueuePool::Postgres(_)));

    let queue = AgentEventQueue::new(store.queue_pool(), allowlist());
    let stored = queue.append(ORG, SESSION, event(FINISHED, "done")).await.expect("append");
    assert_eq!(stored.id, 1);
    assert_eq!(
        pg_queue_rows(&url, SESSION).await,
        1,
        "the row is in PostgreSQL"
    );

    // The store's SQLite half is the private in-memory database: it has the
    // genesis tables, and the queue wrote none of its rows there.
    let sqlite_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_session_events")
        .fetch_one(store.pool())
        .await
        .expect("the in-memory database has the genesis tables");
    assert_eq!(sqlite_rows, 0, "nothing of the queue is in SQLite");
    let file: String =
        sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
            .fetch_one(store.pool())
            .await
            .expect("database list");
    assert_eq!(file, "", "the SQLite half is in memory, not a file");
    log.record("result=ok");
}

#[tokio::test]
async fn the_queue_behaves_on_postgres_as_on_sqlite() {
    let mut log = TestLog::new("pg-queue-semantics");
    let url = pg::fresh_database("nrq").await;
    let store = hub_store(&url).await;
    let queue = AgentEventQueue::new(store.queue_pool(), allowlist());

    // Ids are per session, from 1; a standing correlation coalesces in place.
    let slow = queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "slow 1m").with_correlation_id("stall:1"),
        )
        .await
        .expect("append slow");
    assert_eq!(slow.id, 1);
    let refreshed = queue
        .append(
            ORG,
            SESSION,
            event(SLOW, "slow 2m").with_correlation_id("stall:1"),
        )
        .await
        .expect("refresh slow");
    assert_eq!(refreshed.id, 1, "a refresh keeps the entry's id");
    assert_eq!(pg_queue_rows(&url, SESSION).await, 1);
    let other = queue.append(ORG, "ses_other", event(FINISHED, "x")).await.expect("append");
    assert_eq!(other.id, 1, "ids are per session");

    // A replacement appends at the tail and hides the replaced entry.
    let replaced = queue
        .supersede(
            ORG,
            SESSION,
            1,
            event(SLOW, "slow 5m").with_correlation_id("stall:1"),
        )
        .await
        .expect("supersede");
    assert_eq!(replaced.replacement.id, 2);
    assert_eq!(replaced.replacement.supersedes, Some(1));
    let read = queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    assert_eq!(read.iter().map(|e| e.id).collect::<Vec<_>>(), vec![2]);

    // A retraction marks and appends once; a second one adds nothing.
    let first = queue.retract(ORG, SESSION, 2).await.expect("retract");
    assert_eq!(first.retraction.id, 3);
    assert_eq!(first.retraction.supersedes, Some(2));
    let again = queue.retract(ORG, SESSION, 2).await.expect("retract again");
    assert_eq!(again.retraction.id, 3, "idempotent");
    assert_eq!(queue.latest_id(ORG, SESSION).await.expect("latest"), 3);
    // Retracting a replaced entry keeps it replaced (the portable `CASE` for
    // SQLite's scalar `MAX`).
    queue.retract(ORG, SESSION, 1).await.expect("retract replaced");
    let read = queue.read_from(ORG, SESSION, NO_EVENT_SEEN).await.expect("read");
    assert!(
        read.iter().all(|e| e.id != 1),
        "a replaced entry stays hidden: {read:?}"
    );

    // The hook drain hands each event once.
    let drained = queue.drain_for_reader(ORG, SESSION, "native-hook", 10).await.expect("drain");
    assert_eq!(
        drained.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        vec![2, 3]
    );
    let again = queue.drain_for_reader(ORG, SESSION, "native-hook", 10).await.expect("drain");
    assert!(again.events.is_empty(), "never twice: {again:?}");

    // Peek and claim: the compare-and-set wins once.
    queue.append(ORG, SESSION, event(FINISHED, "finished")).await.expect("append");
    let peek = queue.peek_for_reader(ORG, SESSION, "proxy-inject", 10).await.expect("peek");
    let to = peek.events.last().expect("events").id;
    assert!(
        queue
            .advance_reader_cursor(ORG, SESSION, "proxy-inject", peek.cursor, to)
            .await
            .expect("advance")
    );
    assert!(
        !queue
            .advance_reader_cursor(ORG, SESSION, "proxy-inject", peek.cursor, to)
            .await
            .expect("advance")
    );

    // A claim is refused while the session's own monitor is attached.
    let presence = MonitorPresence::new(store.queue_pool());
    let now = chrono::Utc::now();
    presence.heartbeat(ORG, "ses_other", 0, now).await.expect("heartbeat");
    presence
        .heartbeat(ORG, "ses_other", 0, now)
        .await
        .expect("a second heartbeat upserts");
    assert!(presence.attached(ORG, "ses_other", now).await.expect("attached"));
    let peek = queue.peek_for_reader(ORG, "ses_other", "proxy-inject", 10).await.expect("peek");
    let claim = BatchClaim::of(&peek, peek.events.last().expect("events").id);
    assert_eq!(
        queue
            .claim_unless_monitor_attached(ORG, "ses_other", "proxy-inject", claim, now)
            .await
            .expect("claim"),
        ClaimOutcome::MonitorAttached
    );
    // The monitor's delivery record only moves forward.
    let furthest = presence
        .record_delivery_above(ORG, "ses_other", &[], 1, now)
        .await
        .expect("record delivery");
    assert_eq!(furthest, NO_EVENT_SEEN);
    presence.heartbeat(ORG, "ses_other", 0, now).await.expect("heartbeat");
    let observed = presence.observe(ORG, "ses_other", now).await.expect("observe");
    assert_eq!(
        observed.delivered, 1,
        "a heartbeat at 0 leaves the furthest position"
    );
    presence.withdraw(ORG, "ses_other").await.expect("withdraw");
    assert!(!presence.attached(ORG, "ses_other", now).await.expect("attached"));
    log.record("result=ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_from_two_replicas_get_distinct_ids() {
    let mut log = TestLog::new("pg-queue-concurrent-appends");
    let url = pg::fresh_database("nrq").await;
    let replicas = [hub_store(&url).await, hub_store(&url).await];
    const PER_REPLICA: usize = 24;
    let mut tasks = Vec::new();
    for (index, store) in replicas.iter().enumerate() {
        for n in 0..PER_REPLICA {
            let queue = AgentEventQueue::new(store.queue_pool(), allowlist());
            tasks.push(tokio::spawn(async move {
                queue
                    .append(
                        ORG,
                        SESSION,
                        event(FINISHED, &format!("replica {index} event {n}")),
                    )
                    .await
            }));
        }
    }
    let mut ids = Vec::new();
    for task in tasks {
        ids.push(task.await.expect("join").expect("every concurrent append succeeds").id);
    }
    ids.sort_unstable();
    let expected: Vec<u64> = (1..=(2 * PER_REPLICA) as u64).collect();
    log.record(format!("ids: {ids:?}"));
    assert_eq!(ids, expected, "each append got its own id, with no gap");
    log.record("result=ok");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_by_another_replica_wakes_this_ones_waiters() {
    const LATE: &str = "ses_late";
    const LONG: Duration = Duration::from_secs(30);
    let mut log = TestLog::new("pg-queue-foreign-writes");
    let url = pg::fresh_database("nrq").await;
    let here = hub_store(&url).await;
    let there = hub_store(&url).await;
    let signals = Arc::new(QueueSignals::starting_at(0));
    let mut foreign = ForeignQueueWrites::default();
    let pool = here.queue_pool();
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "the first look records"
    );

    let waiter = |session: &'static str| {
        let signals = Arc::clone(&signals);
        tokio::spawn(async move { signals.wait(ORG, session, 0, LONG).await })
    };

    // A row the other replica commits wakes this one's waiter of its session.
    let mine = waiter(SESSION);
    tokio::time::sleep(Duration::from_millis(50)).await;
    AgentEventQueue::new(there.queue_pool(), allowlist())
        .append(ORG, SESSION, event(FINISHED, "from the other replica"))
        .await
        .expect("append");
    assert_eq!(foreign.check(&pool, &signals).await.expect("look"), 1);
    let woken = tokio::time::timeout(Duration::from_secs(1), mine)
        .await
        .expect("woken")
        .expect("join");
    assert!(woken.changed);
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "found once"
    );

    // A row inserted first but committed last: its `seq` is below the highest
    // one the next look sees, and the overlap still finds it.
    let mut held = pg::connect(&url).await;
    sqlx::query("BEGIN").execute(&mut held).await.expect("begin");
    sqlx::query(
        "INSERT INTO agent_session_events \
         (org_id, session_id, id, ts, kind, severity, source, summary, trust) \
         VALUES ($1, $2, 1, $3, $4, 'info', 'executor:builder-02', 'late', 'substrate')",
    )
    .bind(ORG)
    .bind(LATE)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(FINISHED)
    .execute(&mut held)
    .await
    .expect("insert, uncommitted");
    AgentEventQueue::new(there.queue_pool(), allowlist())
        .append(ORG, SESSION, event(FINISHED, "committed first"))
        .await
        .expect("append");
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        1,
        "the committed row"
    );
    let late = waiter(LATE);
    tokio::time::sleep(Duration::from_millis(50)).await;
    sqlx::query("COMMIT").execute(&mut held).await.expect("commit");
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        1,
        "the late row"
    );
    let woken = tokio::time::timeout(Duration::from_secs(1), late)
        .await
        .expect("the late row's waiter is woken")
        .expect("join");
    assert!(woken.changed);
    assert_eq!(
        foreign.check(&pool, &signals).await.expect("look"),
        0,
        "each row once"
    );
    log.record("result=ok");
}
