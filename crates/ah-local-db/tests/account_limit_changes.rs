// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Change notification of the account limits tables
//! (`specs/Account-Limits-Dashboard.md` § REST API, "Change detection for
//! SSE"; milestone AL3).
//!
//! # Mocks
//!
//! None. Each test runs the real store and the real watcher over a SQLite
//! file, or, for the PostgreSQL leg, over a fresh database of its own in the
//! real PostgreSQL that `DATABASE_URL` names
//! (`scripts/with-ephemeral-postgres.sh`). "Another process" is a second,
//! independently opened [`Database`] on the same file or database: a
//! separate pool whose commits reach the first database's connections
//! exactly as `llm-api-proxy`'s do. Fixture accounts, devices and values
//! are invented.

#[path = "support/test_log.rs"]
mod test_log;

use std::str::FromStr as _;
use std::time::Duration;

use ah_account_limits::{
    CredentialFacts, LimitProvider, LimitSource, ObservationId, ResetBasis, SignedInState,
    WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use ah_local_db::{
    AccountLimitChange, AccountLimitStore, ChangeOrigin, DEFAULT_TENANT_ID, Database,
    LatestBindingRow, PoolConfig, PostgresConfig, SslMode,
};
use sqlx::ConnectOptions as _;
use sqlx::postgres::PgConnectOptions;
use test_log::TestLog;
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

const NOW: i64 = 1_800_000_000_000;

/// How long a notification may take: the watcher polls once a second.
const WITHIN: Duration = Duration::from_secs(3);

async fn open_sqlite(path: &std::path::Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

fn observation(account_id: &str, used_percent: f64, observed_at_ms: i64) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account_id.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(observed_at_ms + 3_600_000),
            window_seconds: Some(18_000),
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "dev-changes-fixture".into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

fn facts(account_id: &str, observed_at_ms: i64) -> CredentialFacts {
    CredentialFacts {
        account_id: account_id.into(),
        device_id: "dev-changes-fixture".into(),
        signed_in: SignedInState::SignedIn,
        credential_kind: None,
        access_expires_at_ms: Some(observed_at_ms + 86_400_000),
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: None,
        plan_tier: Some("max".into()),
        last_verified_at_ms: None,
        last_verify_result: None,
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms,
        source: LimitSource::ProviderApi,
        observation_id: ObservationId::generate(observed_at_ms),
    }
}

async fn next_change(receiver: &mut Receiver<AccountLimitChange>) -> AccountLimitChange {
    tokio::time::timeout(WITHIN, receiver.recv())
        .await
        .expect("a change notification within 3 s")
        .expect("the channel stays open")
}

/// Nothing arrives within `period`.
async fn assert_quiet(receiver: &mut Receiver<AccountLimitChange>, period: Duration, what: &str) {
    if let Ok(received) = tokio::time::timeout(period, receiver.recv()).await {
        panic!("{what}: expected no notification, got {received:?}");
    }
}

/// A notifying store announces its own writes at once, naming the
/// organization and account; the in-process broadcast alone does not see a
/// write by another connection. The watcher does, within a second or two.
/// Without it a subscriber would never learn of the proxy's writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_process_writes_are_broadcast_and_a_sqlite_database_starts_no_watcher() {
    let mut log = TestLog::new("account-limit-changes");
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("daemon.sqlite");
    let daemon = open_sqlite(&path).await;
    let other_process = open_sqlite(&path).await;

    // Broadcast only: no watcher.
    let mut broadcast_only = daemon.account_limit_changes().subscribe();
    AccountLimitStore::for_database(&daemon)
        .record_observation(
            DEFAULT_TENANT_ID,
            &observation("claude:work-a", 10.0, NOW),
            None,
            NOW,
        )
        .await
        .expect("record");
    let change = next_change(&mut broadcast_only).await;
    log.record(format!("in-process: {change:?}"));
    assert_eq!(change.origin, ChangeOrigin::InProcess);
    assert_eq!(change.org_id.as_deref(), Some(DEFAULT_TENANT_ID));
    assert_eq!(change.account_id.as_deref(), Some("claude:work-a"));

    // A plain store (no notification) on another connection: the broadcast
    // never hears of it.
    AccountLimitStore::new(other_process.pool())
        .record_observation(
            DEFAULT_TENANT_ID,
            &observation("claude:work-b", 20.0, NOW + 1),
            None,
            NOW + 1,
        )
        .await
        .expect("record from the other connection");
    assert_quiet(
        &mut broadcast_only,
        Duration::from_millis(2_500),
        "broadcast only, cross-connection write",
    )
    .await;

    // RA-M1b S4b: a SQLite database starts no watcher. While a daemon runs it
    // is the only writer of the file, and what it writes (the proxy's limits
    // through the ingest route, a command's observations) it announces
    // itself; another connection's plain write is not announced.
    let mut watched = daemon.watch_account_limit_changes();
    assert!(
        !daemon.account_limit_changes().is_watching(),
        "a SQLite database polls nothing"
    );
    AccountLimitStore::new(other_process.pool())
        .record_observation(
            DEFAULT_TENANT_ID,
            &observation("claude:work-b", 30.0, NOW + 2),
            None,
            NOW + 2,
        )
        .await
        .expect("record from the other connection");
    assert_quiet(
        &mut watched,
        Duration::from_millis(2_500),
        "a SQLite database's other connection",
    )
    .await;

    // The notifying store's own writes still reach every subscriber.
    AccountLimitStore::for_database(&daemon)
        .record_observation(
            DEFAULT_TENANT_ID,
            &observation("claude:work-a", 40.0, NOW + 4),
            None,
            NOW + 4,
        )
        .await
        .expect("record on the daemon's store");
    let change = next_change(&mut watched).await;
    log.record(format!("in-process after watching: {change:?}"));
    assert_eq!(change.origin, ChangeOrigin::InProcess);
}

/// A replayed observation changes nothing and announces nothing; facts
/// that lose the merge are not announced either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn writes_that_change_nothing_are_not_announced() {
    let temp = tempfile::tempdir().expect("tempdir");
    let daemon = open_sqlite(&temp.path().join("daemon.sqlite")).await;
    let store = AccountLimitStore::for_database(&daemon);
    let mut changes = daemon.account_limit_changes().subscribe();

    let first = observation("codex:work-a", 50.0, NOW);
    store
        .record_observation(DEFAULT_TENANT_ID, &first, None, NOW)
        .await
        .expect("record");
    next_change(&mut changes).await;
    store
        .record_observation(DEFAULT_TENANT_ID, &first, None, NOW)
        .await
        .expect("replay");
    assert_eq!(changes.try_recv(), Err(TryRecvError::Empty), "a replay");

    let newer = facts("codex:work-a", NOW + 10);
    assert!(
        store
            .upsert_credential_facts(DEFAULT_TENANT_ID, &newer, NOW)
            .await
            .expect("facts"),
        "first facts stored"
    );
    next_change(&mut changes).await;
    let older = facts("codex:work-a", NOW);
    assert!(
        !store
            .upsert_credential_facts(DEFAULT_TENANT_ID, &older, NOW)
            .await
            .expect("facts"),
        "older facts lose the merge"
    );
    assert_eq!(
        changes.try_recv(),
        Err(TryRecvError::Empty),
        "facts that lost"
    );
}

/// RA-M1b: ten proxies report the same reading of one account's window to the
/// daemon (each with an observation id of its own). The daemon commits it once:
/// one history row, one latest row, and the store's deduplication keeps the
/// other nine out of history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_limit_observations_of_one_account_are_one_write() {
    let temp = tempfile::tempdir().expect("tempdir");
    let daemon = open_sqlite(&temp.path().join("daemon.sqlite")).await;
    let store = AccountLimitStore::for_database(&daemon);
    let mut appended = 0;
    for proxy in 0..10 {
        // Same account, window, values and reset; only the id differs.
        let mut reading = observation("claude:work-a", 42.0, NOW + proxy);
        reading.values.reset_at_ms = Some(NOW + 3_600_000);
        let outcome = store
            .record_observation(DEFAULT_TENANT_ID, &reading, None, NOW + 100 + proxy)
            .await
            .expect("record");
        if matches!(
            outcome,
            ah_local_db::RecordOutcome::Recorded {
                appended_local_seq: Some(_),
                ..
            }
        ) {
            appended += 1;
        }
    }
    assert_eq!(appended, 1, "one reading reached history");
    let history: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM account_limit_observations")
        .fetch_one(daemon.pool())
        .await
        .expect("count history");
    assert_eq!(history, 1, "one history row for ten identical readings");
    let latest = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("latest windows");
    assert_eq!(latest.len(), 1, "one latest row");
}

/// RA-M1b S4b: a write that no watcher discovers any more is announced by the writer.
/// The sync worker's cursor write is one: the worker wakes on its own write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_cursor_write_is_announced() {
    let temp = tempfile::tempdir().expect("tempdir");
    let daemon = open_sqlite(&temp.path().join("daemon.sqlite")).await;
    let mut changes = daemon.account_limit_changes().subscribe();
    AccountLimitStore::for_database(&daemon)
        .write_sync_cursor(
            DEFAULT_TENANT_ID,
            &ah_local_db::SyncCursorRow {
                server_id: "hub-a".to_string(),
                last_acked_local_seq: 3,
                last_pulled_cursor: Some("1:2".to_string()),
                clock_skew_ms: 0,
                last_contact_at_ms: Some(NOW),
            },
            NOW,
        )
        .await
        .expect("write the cursor");
    let change = next_change(&mut changes).await;
    assert_eq!(change.origin, ChangeOrigin::InProcess);
    assert_eq!(change.org_id.as_deref(), Some(DEFAULT_TENANT_ID));
}

/// Subscribing to a SQLite database, however often, starts no watcher: there
/// is nothing to stop, and no connection polls the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subscribing_to_a_sqlite_database_starts_no_watcher() {
    let temp = tempfile::tempdir().expect("tempdir");
    let daemon = open_sqlite(&temp.path().join("daemon.sqlite")).await;
    let changes = daemon.account_limit_changes();
    assert!(!changes.is_watching());
    let first = daemon.watch_account_limit_changes();
    let second = daemon.watch_account_limit_changes();
    assert!(
        !changes.is_watching(),
        "watching a SQLite database starts nothing"
    );
    drop(first);
    drop(second);
    let _again = daemon.watch_account_limit_changes();
    assert!(!changes.is_watching());
}

/// `DATABASE_URL` with its database replaced by `database`.
fn with_database(url: &str, database: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, Some(query)),
        None => (url, None),
    };
    let (server, _) = base.rsplit_once('/').expect("DATABASE_URL names a database");
    match query {
        Some(query) => format!("{server}/{database}?{query}"),
        None => format!("{server}/{database}"),
    }
}

async fn open_postgres(url: &str) -> Database {
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// The PostgreSQL watcher (`POSTGRES_FINGERPRINT`, a digest of every row's
/// `xmin`) sees another pool's window and facts writes, and an `UPDATE` that
/// leaves every `updated_at_ms` as it was, which a fingerprint of row counts
/// and the newest `updated_at_ms` would miss; an idle database announces
/// nothing. A fingerprint query that failed would be logged and ignored, so
/// it would show here as a missing notification.
///
/// The test owns a fresh database: the fingerprint covers whole tables, and
/// other tests writing to the shared one would make "idle" untestable.
/// Run `body` against a fresh database of its own in the PostgreSQL that
/// `DATABASE_URL` names, dropped afterwards whatever `body` did. The
/// fingerprint covers whole tables, so other tests writing to a shared
/// database would make "idle" untestable.
async fn in_fresh_postgres<F, Fut>(label: &str, body: F)
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut log = TestLog::new(label);
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    );
    assert!(
        admin_url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL"
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("al_changes_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    log.record(format!("created {database}"));
    let url = with_database(&admin_url, &database);

    let outcome = tokio::spawn(body(url)).await;

    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_postgres_watcher_sees_other_connections_writes() {
    in_fresh_postgres("account-limit-changes-postgres", |url| async move {
        let daemon = open_postgres(&url).await;
        let other_process = open_postgres(&url).await;
        let mut log = TestLog::new("account-limit-changes-postgres-run");

        let mut watched = daemon.watch_account_limit_changes();
        // Let the watcher take its baseline before writing.
        tokio::time::sleep(Duration::from_millis(300)).await;
        AccountLimitStore::new(other_process.pool())
            .record_observation(
                DEFAULT_TENANT_ID,
                &observation("claude:pg-a", 10.0, NOW),
                None,
                NOW,
            )
            .await
            .expect("record from the other pool");
        let change = next_change(&mut watched).await;
        log.record(format!("watched window: {change:?}"));
        assert_eq!(change.origin, ChangeOrigin::Watcher);

        AccountLimitStore::new(other_process.pool())
            .upsert_credential_facts(DEFAULT_TENANT_ID, &facts("claude:pg-a", NOW + 1), NOW + 1)
            .await
            .expect("facts from the other pool");
        let change = next_change(&mut watched).await;
        log.record(format!("watched facts: {change:?}"));
        assert_eq!(change.origin, ChangeOrigin::Watcher);

        assert_quiet(&mut watched, Duration::from_millis(2_500), "idle").await;

        // Same row count, same newest updated_at_ms: only xmin changes.
        let updated = sqlx::query(
            "UPDATE account_limit_windows SET used_percent = 55.0 WHERE account_id = $1",
        )
        .bind("claude:pg-a")
        .execute(other_process.pool())
        .await
        .expect("update without restamping");
        assert_eq!(updated.rows_affected(), 1);
        let change = next_change(&mut watched).await;
        log.record(format!("watched unstamped update: {change:?}"));
        assert_eq!(change.origin, ChangeOrigin::Watcher);

        assert_quiet(&mut watched, Duration::from_millis(2_500), "idle again").await;
    })
    .await;
}

/// A binding (milestone EWS10, `account_limit_latest_bindings`) written
/// through one hub process is announced by another process's watcher. That
/// is the second replica's case: replica A's proxy ingest records a binding,
/// and replica B's account-limits subscribers must hear of it within a poll,
/// not with the next write to some other account-limits table
/// (issues/2026-11-26-the-account-limits-change-fingerprints-miss-the-latest-bindings-and-on-sqlite-move-with-every-commit.org).
///
/// A writes through a non-notifying store, as another process would: only
/// B's watcher, never B's in-process broadcast, can announce it. Both a new
/// binding and its replacement by a newer one are announced, and a replay of
/// the stored binding (a no-op `upsert`) leaves the database idle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_binding_written_through_one_process_is_announced_by_the_others_watcher() {
    in_fresh_postgres("account-limit-changes-binding", |url| async move {
        let replica_b = open_postgres(&url).await;
        let replica_a = open_postgres(&url).await;
        let mut log = TestLog::new("account-limit-changes-binding-run");

        let mut watched = replica_b.watch_account_limit_changes();
        // Let the watcher take its baseline before writing.
        tokio::time::sleep(Duration::from_millis(300)).await;

        let binding = |at_ms: i64| LatestBindingRow {
            account_id: "claude:pg-binding".into(),
            reason: "policy".into(),
            reset_ordering_decided: false,
            at_ms,
            device_id: "proxy:binding-fixture".into(),
            received_at_ms: 0,
        };
        let store_a = AccountLimitStore::new(replica_a.pool());
        assert!(
            store_a
                .upsert_latest_binding(DEFAULT_TENANT_ID, &binding(NOW), NOW)
                .await
                .expect("a binding from replica A"),
            "the first binding is stored"
        );
        let change = next_change(&mut watched).await;
        log.record(format!("watched new binding: {change:?}"));
        assert_eq!(change.origin, ChangeOrigin::Watcher);

        assert_quiet(&mut watched, Duration::from_millis(2_500), "idle").await;

        assert!(
            store_a
                .upsert_latest_binding(DEFAULT_TENANT_ID, &binding(NOW + 10), NOW + 10)
                .await
                .expect("a newer binding from replica A"),
            "the newer binding replaces the stored one"
        );
        let change = next_change(&mut watched).await;
        log.record(format!("watched replaced binding: {change:?}"));
        assert_eq!(change.origin, ChangeOrigin::Watcher);

        // A replay of the stored binding changes no row version.
        assert!(
            !store_a
                .upsert_latest_binding(DEFAULT_TENANT_ID, &binding(NOW + 10), NOW + 20)
                .await
                .expect("a replayed binding from replica A"),
            "a replay stores nothing"
        );
        assert_quiet(
            &mut watched,
            Duration::from_millis(2_500),
            "idle after a replay",
        )
        .await;
    })
    .await;
}
