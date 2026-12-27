// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the daemon's rate-limit wake-up worker reads on each pass.
//!
//! The worker (`ah-rest-server/src/rate_limit_wake.rs`) asks every few seconds
//! which dormant session is parked for a rate-limit reset
//! ([`ah_local_db::parked_rate_limit_waits`]). A wait is replayed from the
//! session's own account-bearing events, so a pass must read those events of
//! the sessions that ever waited, and nothing of any other session's history.
//! Reading every dormant session's whole event log on every pass made an idle
//! daemon read its database continuously, at a rate that grew with the number
//! of ended sessions.
//!
//! # Mocks
//!
//! None. A real SQLite file under the real migrations and the real stores; the
//! bytes read are the process's own `rchar` counter (`/proc/self/io`), which
//! counts every `read()` SQLite makes, from disk or page cache. That counter is
//! Linux's, so the whole file is (the daemon whose reads this guards runs
//! there). The two tests of this binary take [`SERIAL`] so the measured window
//! holds no other test's reads.

#![cfg(target_os = "linux")]

#[path = "support/test_log.rs"]
mod test_log;

use ah_domain_types::{RateLimitWaitMode, SessionAccountEvent};
use ah_local_db::{
    Database, PoolConfig, SessionEventStore, SessionRecord, SessionStore, TenantContext,
    account_events_sql, park_session_for_rate_limit, parked_candidates_sql,
    parked_rate_limit_waits,
};
use ah_rest_api_contract::DURABLE_ACCOUNT_EVENT_CODEC as CODEC;
use test_log::TestLog;

/// Held by each test of this binary for its whole run (see the module notes).
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Dormant sessions with long histories and no rate-limit wait.
const ENDED_SESSIONS: usize = 200;
/// Non-account events per ended session.
const EVENTS_PER_SESSION: usize = 8;
/// Payload bytes per non-account event: 200 x 8 x 16 KiB = 25 MiB of history.
const PAYLOAD_BYTES: usize = 16 * 1024;

fn park_event(reset_at_ms: u64) -> SessionAccountEvent {
    SessionAccountEvent::SessionWaitingForRateLimitReset {
        account: "a".to_string(),
        provider: Some("anthropic".to_string()),
        limit_window: Some("5h".to_string()),
        reset_at_ms,
        wait_seconds: 600,
        mode: RateLimitWaitMode::ParkDormant,
    }
}

/// The process's `rchar`: bytes returned by every `read()` so far.
fn rchar() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").expect("/proc/self/io");
    io.lines()
        .find_map(|line| line.strip_prefix("rchar: "))
        .expect("rchar line")
        .trim()
        .parse()
        .expect("rchar value")
}

/// A database with [`ENDED_SESSIONS`] stopped sessions, each with one
/// account event (its start) and a long non-account history, and one session
/// parked for a reset at `reset`.
async fn seeded(path: &std::path::Path, reset: u64, log: &mut TestLog) -> Database {
    let database = Database::open_sqlite_path(path, &PoolConfig::default()).await.unwrap();
    let tenant = TenantContext::default();
    let store = SessionStore::for_database(&database, &tenant);
    let events = SessionEventStore::for_database(&database, tenant.org_id().as_str());
    let payload = format!("{{\"text\":\"{}\"}}", "x".repeat(PAYLOAD_BYTES));
    for index in 0..ENDED_SESSIONS {
        let id = format!("ended-{index:04}");
        store
            .insert(&SessionRecord::new(&id, "stopped", "2026-12-01T08:00:00Z"))
            .await
            .unwrap();
        let started = SessionAccountEvent::SessionStarted {
            account: Some("a".to_string()),
            provider: Some("anthropic".to_string()),
            policy: None,
        };
        events.append_account_event(CODEC, &id, &started, 0).await.unwrap();
        for _ in 0..EVENTS_PER_SESSION {
            events.append(&id, "terminal_output", Some(&payload)).await.unwrap();
        }
    }
    store
        .insert(&SessionRecord::new(
            "parked",
            "running",
            "2026-12-01T08:00:00Z",
        ))
        .await
        .unwrap();
    events.append("parked", "terminal_output", Some(&payload)).await.unwrap();
    assert!(
        park_session_for_rate_limit(&store, &events, CODEC, "parked", &park_event(reset), 1)
            .await
            .unwrap(),
        "the parked session moves dormant"
    );
    // Anti-vacuity: the history the worker must not read is really there.
    let size = std::fs::metadata(path).unwrap().len()
        + std::fs::metadata(path.with_extension("sqlite-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
    log.record(format!("database and WAL after seeding: {size} bytes"));
    assert!(
        size > (ENDED_SESSIONS * EVENTS_PER_SESSION * PAYLOAD_BYTES) as u64,
        "the seeded history is on disk ({size} bytes)"
    );
    database
}

/// One wake-up pass finds the parked session and reads a small, fixed amount,
/// not the history of the other dormant sessions.
#[tokio::test]
async fn a_wake_pass_reads_no_history_of_sessions_that_never_waited() {
    let _serial = SERIAL.lock().await;
    let mut log = TestLog::new("rate-limit-wake-reads");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let reset = 1_760_000_600_000;
    let database = seeded(&path, reset, &mut log).await;

    // A first pass warms SQLite's schema and statement caches; the second is
    // the steady state of the worker's timer.
    let first = parked_rate_limit_waits(&database, CODEC).await.unwrap();
    assert_eq!(first.len(), 1, "the parked session is found");
    let before = rchar();
    let parked = parked_rate_limit_waits(&database, CODEC).await.unwrap();
    let read = rchar() - before;
    log.record(format!("bytes read by one steady pass: {read}"));

    assert_eq!(
        parked
            .iter()
            .map(|p| (p.session_id.as_str(), p.wait.reset_at_ms))
            .collect::<Vec<_>>(),
        vec![("parked", reset)],
        "only the parked session, with its reset"
    );
    let history = (ENDED_SESSIONS * EVENTS_PER_SESSION * PAYLOAD_BYTES) as u64;
    // The bound: far below one tenth of the history it must not touch. A pass
    // that replays each dormant session's log reads all of it.
    assert!(
        read < history / 10,
        "one pass read {read} bytes; the other sessions' history is {history} bytes"
    );
}

/// The two statements the worker depends on read only what they must: the
/// replay searches the account kinds' partial index for one session, and the
/// candidate query starts from the partial index of the rate-limit waits and
/// reaches each waiting session by its key, never scanning `sessions` (so a
/// pass while no session ever waited reads only that empty index). A kind
/// bound as a parameter, or spelled differently from an index predicate, would
/// break both.
#[tokio::test]
async fn the_account_reads_use_their_partial_indexes() {
    let _serial = SERIAL.lock().await;
    let mut log = TestLog::new("rate-limit-wake-plans");
    let dir = tempfile::tempdir().expect("tempdir");
    let database =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .unwrap();
    let mut tx = database.pool().begin().await.unwrap();
    for (name, sql, binds, index) in [
        (
            "account events",
            account_events_sql(),
            1,
            "idx_session_events_account_kinds",
        ),
        (
            "parked candidates",
            parked_candidates_sql(),
            3,
            "idx_session_events_rate_limit_waits",
        ),
    ] {
        let statement = ah_local_db::dialect::portable_conn(&mut tx, &sql);
        let explain = format!("EXPLAIN QUERY PLAN {statement}");
        let mut query = sqlx::query(&explain);
        for _ in 0..binds {
            query = query.bind("x");
        }
        let plan: Vec<String> = query
            .fetch_all(&mut *tx)
            .await
            .unwrap()
            .iter()
            .map(|line| {
                use sqlx::Row as _;
                line.try_get::<String, _>("detail").unwrap()
            })
            .collect();
        log.record(format!("{name} plan: {plan:#?}"));
        assert!(
            plan.iter().any(|line| line
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|word| word == index)),
            "{name}: session_events is read through {index}: {plan:#?}"
        );
        // A SCAN is allowed only of that partial index; any other SCAN (of
        // `sessions`, or of `session_events` by another index) reads rows of
        // sessions or events the pass does not need.
        let stray: Vec<&String> = plan
            .iter()
            .filter(|line| line.trim_start().starts_with("SCAN") && !line.contains(index))
            .collect();
        assert!(
            stray.is_empty(),
            "{name}: no other scan: {stray:#?} in {plan:#?}"
        );
    }
    tx.rollback().await.unwrap();
}
