// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account limits store (`account_limit_*` tables and
//! `account_credential_facts`; `specs/Account-Limits-Dashboard.md`
//! § Data model, milestone AL1).
//!
//! # Mocks
//!
//! None. Every check runs against the real migration files and the real
//! store, on a SQLite file and, where named `…_on_both_backends`, on
//! PostgreSQL too. PostgreSQL is mandatory for those tests (`DATABASE_URL`,
//! provided by the ephemeral cluster of `scripts/with-ephemeral-postgres.sh`):
//! its absence fails the test rather than skipping half of it. The legacy
//! import reads a real `accounts.toml` file through the real
//! `ah_credentials::storage::load_registry`. Fixture accounts, devices and
//! values are invented. Each run uses fresh organization ids, so tests sharing
//! the cluster's database never see each other's rows.

#[path = "support/test_log.rs"]
mod test_log;

use ah_account_limits::{
    CollectorOutcome, CredentialFacts, FactorFact, LimitProvider, LimitSource, ObservationId,
    ResetBasis, SignedInState, WindowKind, WindowObservation, WindowStatus, WindowValues,
};
use ah_local_db::{
    AccountLimitStore, CollectorStateRow, Database, LatestChange, PoolConfig, PostgresConfig,
    RecordOutcome, SslMode, WindowKey,
};
use sqlx::Row as _;
use test_log::TestLog;

/// The migration under test.
const VERSION: i64 = 20261021000100;

/// Every table the migration creates.
const TABLES: [&str; 6] = [
    "account_limit_windows",
    "account_limit_observations",
    "account_credential_facts",
    "account_limit_collector_state",
    "account_limit_sync_cursors",
    "account_limit_sync_devices",
];

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const NOW: i64 = 1_800_000_000_000;

fn fresh(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn postgres_url() -> String {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    url
}

async fn open_postgres() -> Database {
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
    Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates")
}

async fn open_sqlite(path: &std::path::Path) -> Database {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .expect("open SQLite")
}

/// A window observation with invented identifiers.
fn observation(
    account_id: &str,
    kind: WindowKind,
    status: WindowStatus,
    used_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account_id.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: Some("Current session".into()),
            used_percent,
            used: None,
            limit_value: None,
            unit: None,
            status,
            reset_at_ms,
            window_seconds: Some(18_000),
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "dev-workstation-a".into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

fn window_key(account_id: &str, kind: WindowKind) -> WindowKey<'_> {
    WindowKey {
        account_id,
        window_kind: kind,
        scope: "",
    }
}

// ---------------------------------------------------------------------------
// Migration apply and roll back
// ---------------------------------------------------------------------------

/// Which backend a raw pool talks to, for the catalog queries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    Sqlite,
    Postgres,
}

async fn table_exists(pool: &sqlx::AnyPool, backend: Backend, table: &str) -> bool {
    let sql = match backend {
        Backend::Sqlite => {
            "SELECT COUNT(*) AS n FROM sqlite_master WHERE type = 'table' AND name = $1"
        }
        Backend::Postgres => {
            "SELECT COUNT(*) AS n FROM pg_tables WHERE schemaname = current_schema() \
             AND tablename = $1"
        }
    };
    let row = sqlx::query(sql).bind(table).fetch_one(pool).await.expect("catalog query");
    row.try_get::<i64, _>("n").expect("count") == 1
}

/// Apply every embedded migration below [`VERSION`] (up only), as the
/// previous head would.
async fn apply_previous_head(pool: &sqlx::AnyPool, migrator: &sqlx::migrate::Migrator) {
    for migration in migrator.iter() {
        if migration.migration_type.is_down_migration() || migration.version >= VERSION {
            continue;
        }
        sqlx::raw_sql(migration.sql.as_ref())
            .execute(pool)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "apply {} {}: {error}",
                    migration.version, migration.description
                )
            });
    }
}

async fn apply_ours(pool: &sqlx::AnyPool, migrator: &sqlx::migrate::Migrator, down: bool) {
    let migration = migrator
        .iter()
        .find(|m| m.version == VERSION && m.migration_type.is_down_migration() == down)
        .unwrap_or_else(|| panic!("migration {VERSION} (down: {down}) is embedded"));
    sqlx::raw_sql(migration.sql.as_ref())
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("apply {VERSION} (down: {down}): {error}"));
}

/// Assert the presence or absence of every table, and when present that the
/// CHECKs and unique keys hold.
async fn assert_schema(log: &mut TestLog, pool: &sqlx::AnyPool, backend: Backend, present: bool) {
    for table in TABLES {
        let exists = table_exists(pool, backend, table).await;
        log.record(format!("{backend:?}: {table} exists = {exists}"));
        assert_eq!(exists, present, "{backend:?}: {table} present = {present}");
    }
    if !present {
        return;
    }
    // `(account, kind, observation id)`, bound in placeholder order.
    let insert = "INSERT INTO account_limit_windows (org_id, account_id, agent, limit_provider, \
         window_kind, scope, status, observed_at_ms, source, device_id, observation_id, \
         updated_at_ms) VALUES ('org', $1, 'claude', 'anthropic', $2, '', 'ok', 1, \
         'proxy_header', 'dev-a', $3, 1)";
    let try_insert = |account: &'static str, kind: &'static str, seed: i64| {
        let id = ObservationId::generate(seed);
        async move {
            sqlx::query(insert)
                .bind(account)
                .bind(kind)
                .bind(id.as_str().to_string())
                .execute(pool)
                .await
        }
    };
    try_insert("claude:work-a", "rolling_5h", 1)
        .await
        .expect("a valid window row inserts");
    let duplicate = try_insert("claude:work-a", "rolling_5h", 2).await;
    assert!(duplicate.is_err(), "{backend:?}: the window key is unique");
    let bad_kind = try_insert("claude:work-b", "fortnightly", 3).await;
    assert!(
        bad_kind.is_err(),
        "{backend:?}: window_kind CHECK rejects 'fortnightly'"
    );
    try_insert("claude:work-b", "weekly", 4)
        .await
        .expect("the same row with a valid kind inserts");
    let bad_skew = sqlx::query(
        "INSERT INTO account_limit_observations (org_id, observation_id, account_id, agent, \
         limit_provider, window_kind, scope, status, observed_at_ms, observed_at_raw_ms, \
         reset_basis, source, device_id, local_seq, received_at_ms, future_skew) VALUES ('org', \
         $1, 'claude:work-a', 'claude', 'anthropic', 'weekly', '', 'ok', 1, 1, 'absolute', \
         'proxy_header', 'dev-a', 1, 1, 2)",
    )
    .bind(ObservationId::generate(4).as_str())
    .execute(pool)
    .await;
    assert!(
        bad_skew.is_err(),
        "{backend:?}: future_skew CHECK rejects 2"
    );
    sqlx::query("DELETE FROM account_limit_windows")
        .execute(pool)
        .await
        .expect("clean up the probe row");
}

async fn exercise_migration(log: &mut TestLog, pool: &sqlx::AnyPool, backend: Backend) {
    let migrator = match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    };
    apply_previous_head(pool, migrator).await;
    // Negative control: the previous head lacks every table.
    assert_schema(log, pool, backend, false).await;
    apply_ours(pool, migrator, false).await;
    assert_schema(log, pool, backend, true).await;
    apply_ours(pool, migrator, true).await;
    assert_schema(log, pool, backend, false).await;
    // And forward again: the down migration left nothing that blocks it.
    apply_ours(pool, migrator, false).await;
    assert_schema(log, pool, backend, true).await;
}

#[tokio::test]
async fn test_account_limits_migrations_apply_and_roll_back_on_both_backends() {
    let mut log = TestLog::new("account-limits-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite_url = format!(
        "sqlite:{}?mode=rwc",
        dir.path().join("previous-head.db").display()
    );
    let sqlite = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&sqlite_url)
        .await
        .expect("open a fresh SQLite file");
    exercise_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    // PostgreSQL: a fresh database on the ephemeral cluster, so the previous
    // head can be applied from scratch.
    let admin_url = postgres_url();
    let admin = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .expect("connect as the cluster administrator");
    let database = format!("ah_account_limits_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!("CREATE DATABASE {database}"))
        .execute(&admin)
        .await
        .expect("create a fresh database");
    let database_url = {
        let without_query = admin_url.split('?').next().unwrap_or(&admin_url);
        let (base, _) = without_query.rsplit_once('/').expect("url database");
        format!("{base}/{database}")
    };
    let postgres = sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&database_url)
        .await
        .expect("connect to the fresh database");
    exercise_migration(&mut log, &postgres, Backend::Postgres).await;
    postgres.close().await;
    sqlx::raw_sql(&format!("DROP DATABASE {database}"))
        .execute(&admin)
        .await
        .expect("drop the fresh database");
}

// ---------------------------------------------------------------------------
// Round trip on both backends
// ---------------------------------------------------------------------------

async fn exercise_round_trip(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org");
    let other_org = fresh("org");
    let account = "claude:work-a";

    // Windows and history.
    let mut five_hour = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Warning,
        Some(82.5),
        Some(NOW + HOUR_MS),
        NOW,
    );
    five_hour.values.used = Some(33.0);
    five_hour.values.limit_value = Some(40.0);
    five_hour.values.unit = Some("messages".into());
    let outcome = store.record_observation(&org, &five_hour, None, NOW).await.expect("record");
    assert_eq!(
        outcome,
        RecordOutcome::Recorded {
            latest: LatestChange::Inserted,
            appended_local_seq: Some(1),
        }
    );
    let mut weekly_opus = observation(
        account,
        WindowKind::Weekly,
        WindowStatus::Ok,
        Some(12.0),
        Some(NOW + 72 * HOUR_MS),
        NOW + 1,
    );
    weekly_opus.values.scope = "opus".into();
    weekly_opus.reset_basis = ResetBasis::Relative;
    weekly_opus.observed_at_raw_ms = NOW - 1_500;
    store.record_observation(&org, &weekly_opus, None, NOW).await.expect("record");

    let latest = store.latest_windows(&org, Some(account)).await.expect("latest");
    log.record(format!("latest: {latest:?}"));
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[0].values, five_hour.values, "rolling_5h sorts first");
    assert_eq!(latest[1].values, weekly_opus.values);
    assert!(store.latest_windows(&other_org, None).await.expect("latest").is_empty());

    let history = store
        .history(
            &org,
            WindowKey {
                account_id: account,
                window_kind: WindowKind::Weekly,
                scope: "opus",
            },
            None,
            100,
        )
        .await
        .expect("history");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].observation, weekly_opus);
    assert_eq!(history[0].local_seq, 2);
    assert_eq!(history[0].received_at_ms, NOW);
    assert!(!history[0].future_skew);

    // A replayed observation changes nothing.
    assert_eq!(
        store.record_observation(&org, &five_hour, None, NOW).await.expect("replay"),
        RecordOutcome::AlreadyRecorded
    );
    // A server-ingested observation keeps the sender's sequence number.
    let mut remote = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(10.0),
        Some(NOW + HOUR_MS),
        NOW + 5,
    );
    remote.values.device_id = "dev-executor-b".into();
    let outcome = store
        .record_observation(&org, &remote, Some(41), NOW)
        .await
        .expect("record remote");
    assert_eq!(
        outcome,
        RecordOutcome::Recorded {
            latest: LatestChange::Replaced,
            appended_local_seq: Some(41),
        }
    );
    assert_eq!(
        store.next_local_seq(&org, "dev-executor-b").await.expect("seq"),
        42
    );
    assert_eq!(
        store.next_local_seq(&org, "dev-workstation-a").await.expect("seq"),
        3
    );

    // Credential facts: per device, replaced only by a greater key.
    let facts = CredentialFacts {
        account_id: account.into(),
        device_id: "dev-workstation-a".into(),
        signed_in: SignedInState::SignedIn,
        credential_kind: Some(ah_account_limits::CredentialKindFact::RotatingToken),
        access_expires_at_ms: Some(NOW + 6 * HOUR_MS),
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: None,
        session_expires_at_ms: Some(NOW + 240 * HOUR_MS),
        plan_tier: Some("max".into()),
        last_verified_at_ms: Some(NOW - HOUR_MS),
        last_verify_result: Some(ah_account_limits::VerifyResultFact::Success),
        refresh_urgency: Some(ah_account_limits::RefreshUrgencyFact::None),
        factors: vec![FactorFact {
            kind: "totp".into(),
            label: "phone".into(),
            enrolled_at: NOW - 1_000 * HOUR_MS,
        }],
        observed_at_ms: NOW,
        source: LimitSource::ProviderApi,
        observation_id: ObservationId::generate(NOW),
    };
    assert!(store.upsert_credential_facts(&org, &facts, NOW).await.expect("facts"));
    let mut older = facts.clone();
    older.observed_at_ms = NOW - 1;
    older.plan_tier = Some("pro".into());
    older.observation_id = ObservationId::generate(NOW - 1);
    assert!(!store.upsert_credential_facts(&org, &older, NOW).await.expect("older facts"));
    let mut other_device = facts.clone();
    other_device.device_id = "dev-executor-b".into();
    other_device.signed_in = SignedInState::SignedOut;
    other_device.observation_id = ObservationId::generate(NOW);
    assert!(store.upsert_credential_facts(&org, &other_device, NOW).await.expect("facts"));
    let stored = store.credential_facts(&org, Some(account)).await.expect("read facts");
    assert_eq!(stored, vec![other_device.clone(), facts.clone()]);

    // Collector state.
    let state = CollectorStateRow {
        account_id: account.into(),
        collector: "anthropic.oauth_usage".into(),
        next_due_at_ms: Some(NOW + 30 * MINUTE_MS),
        last_attempt_at_ms: Some(NOW),
        last_success_at_ms: None,
        consecutive_failures: 2,
        backoff_until_ms: Some(NOW + 10 * MINUTE_MS),
        last_outcome: Some(CollectorOutcome::Throttled),
        last_error_code: Some("http_429".into()),
        updated_at_ms: NOW,
    };
    store.upsert_collector_state(&org, &state).await.expect("collector state");
    assert_eq!(
        store
            .collector_state(&org, account, "anthropic.oauth_usage")
            .await
            .expect("read state"),
        Some(state.clone())
    );
    let mut recovered = state.clone();
    recovered.consecutive_failures = 0;
    recovered.last_outcome = Some(CollectorOutcome::Ok);
    recovered.last_error_code = None;
    store.upsert_collector_state(&org, &recovered).await.expect("collector state");
    assert_eq!(
        store.collector_states(&org).await.expect("states"),
        vec![recovered]
    );
}

#[tokio::test]
async fn test_store_round_trips_windows_history_and_facts_on_both_backends() {
    let mut log = TestLog::new("account-limits-round-trip");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_round_trip(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_round_trip(&mut log, &postgres).await;
}

// ---------------------------------------------------------------------------
// Deduplication, merge and future skew (SQLite: the daemon database)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_store_dedups_identical_observations_within_ten_minutes() {
    let mut log = TestLog::new("account-limits-dedup");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org");
    let account = "claude:work-a";
    let key = window_key(account, WindowKind::Rolling5h);
    let reset = NOW + 3 * HOUR_MS;

    // 1 000 identical observations within 10 minutes (one every 599 ms),
    // the reset jittering by up to 30 s as relative resets do.
    let mut last_observed = NOW;
    for index in 0..1_000i64 {
        last_observed = NOW + index * 599;
        let jitter = (index % 7) * 5_000 - 15_000;
        let reading = observation(
            account,
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(41.0),
            Some(reset + jitter),
            last_observed,
        );
        store
            .record_observation(&org, &reading, None, last_observed)
            .await
            .expect("record");
    }
    assert!(
        last_observed - NOW < 10 * MINUTE_MS,
        "fixture stays inside the period"
    );
    let history = store.history(&org, key, None, 5_000).await.expect("history");
    log.record(format!(
        "history after 1000 duplicates: {} rows",
        history.len()
    ));
    assert_eq!(
        history.len(),
        1,
        "duplicates inside 10 minutes append nothing"
    );
    let latest = store.latest_windows(&org, Some(account)).await.expect("latest");
    assert_eq!(latest.len(), 1);
    assert_eq!(
        latest[0].values.observed_at_ms, last_observed,
        "the latest row's observed_at advanced"
    );

    // Vacuity guard: a value change inside the period does append.
    let changed = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(42.0),
        Some(reset),
        last_observed + 1,
    );
    let outcome = store
        .record_observation(&org, &changed, None, last_observed + 1)
        .await
        .expect("record change");
    assert!(matches!(
        outcome,
        RecordOutcome::Recorded {
            latest: LatestChange::Replaced,
            appended_local_seq: Some(_)
        }
    ));
    assert_eq!(
        store.history(&org, key, None, 5_000).await.expect("history").len(),
        2
    );

    // One more duplicate of the new values 10 minutes after the newest
    // history row appends again.
    let later = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(42.0),
        Some(reset),
        last_observed + 1 + 10 * MINUTE_MS,
    );
    let outcome = store
        .record_observation(&org, &later, None, later.values.observed_at_ms)
        .await
        .expect("record later duplicate");
    assert_eq!(
        outcome,
        RecordOutcome::Recorded {
            latest: LatestChange::Refreshed,
            appended_local_seq: Some(3),
        }
    );
    assert_eq!(
        store.history(&org, key, None, 5_000).await.expect("history").len(),
        3
    );
}

#[tokio::test]
async fn test_store_newer_limited_observation_without_reset_replaces_older_ok_row() {
    let mut log = TestLog::new("account-limits-limited-no-reset");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let account = "claude:work-a";
    let ok = observation(
        account,
        WindowKind::Weekly,
        WindowStatus::Ok,
        Some(60.0),
        Some(NOW + 50 * HOUR_MS),
        NOW,
    );
    let mut limited = observation(
        account,
        WindowKind::Weekly,
        WindowStatus::Limited,
        None,
        None,
        NOW + 5 * MINUTE_MS,
    );
    limited.values.source = LimitSource::AgentOutput;

    // Both arrival orders, each into its own organization.
    for (name, order) in [
        ("ok-first", [&ok, &limited]),
        ("limited-first", [&limited, &ok]),
    ] {
        let store = AccountLimitStore::new(db.pool());
        let org = fresh("org");
        for reading in order {
            store
                .record_observation(&org, reading, None, NOW + 10 * MINUTE_MS)
                .await
                .expect("record");
        }
        let latest = store.latest_windows(&org, Some(account)).await.expect("latest");
        log.record(format!("{name}: {latest:?}"));
        assert_eq!(latest.len(), 1);
        assert_eq!(
            latest[0].values, limited.values,
            "{name}: the newer limited reading wins"
        );
        let availability = ah_account_limits::availability(
            &[latest[0].values.clone()],
            SignedInState::SignedIn,
            NOW + 10 * MINUTE_MS,
            None,
        );
        assert_eq!(
            availability.state,
            ah_account_limits::AvailabilityState::Unknown,
            "{name}: the account does not read as available"
        );
    }
}

#[tokio::test]
async fn test_store_latest_row_is_order_independent() {
    let mut log = TestLog::new("account-limits-order-independence");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let account = "codex:team-1";
    let reset = NOW + 2 * HOUR_MS;
    // The current instance from two devices with an equal time, an older
    // reading, and a delayed reading of the previous instance observed later.
    let mut a = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(30.0),
        Some(reset),
        NOW,
    );
    a.values.device_id = "dev-b".into();
    let mut b = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Warning,
        Some(85.0),
        Some(reset),
        NOW,
    );
    b.values.device_id = "dev-a".into();
    let c = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(10.0),
        Some(reset),
        NOW - HOUR_MS,
    );
    let d = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(99.0),
        Some(reset - 5 * HOUR_MS),
        NOW + MINUTE_MS,
    );
    let all = [&a, &b, &c, &d];
    let mut winners = std::collections::BTreeSet::new();
    let store = AccountLimitStore::new(db.pool());
    for order in [[0, 1, 2, 3], [3, 2, 1, 0], [2, 0, 3, 1], [1, 3, 0, 2]] {
        let org = fresh("org");
        for index in order {
            store
                .record_observation(&org, all[index], None, NOW + MINUTE_MS)
                .await
                .expect("record");
        }
        let latest = store.latest_windows(&org, None).await.expect("latest");
        log.record(format!("{order:?}: {:?}", latest[0].values.observation_id));
        winners.insert(latest[0].values.observation_id.clone());
    }
    assert_eq!(winners.len(), 1, "every order picks the same row");
    assert!(
        winners.contains(&b.values.observation_id),
        "equal times fall to the smaller device"
    );
}

#[tokio::test]
async fn test_store_future_skew_rows_stay_in_history_only() {
    let _log = TestLog::new("account-limits-future-skew");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org");
    let account = "claude:work-a";
    let current = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(5.0),
        Some(NOW + HOUR_MS),
        NOW,
    );
    store.record_observation(&org, &current, None, NOW).await.expect("record");
    let future = observation(
        account,
        WindowKind::Rolling5h,
        WindowStatus::Limited,
        Some(100.0),
        Some(NOW + HOUR_MS),
        NOW + 2 * MINUTE_MS,
    );
    let outcome = store.record_observation(&org, &future, None, NOW).await.expect("record future");
    assert!(matches!(
        outcome,
        RecordOutcome::Recorded {
            latest: LatestChange::HeldBack,
            appended_local_seq: Some(_)
        }
    ));
    let latest = store.latest_windows(&org, None).await.expect("latest");
    assert_eq!(
        latest[0].values, current.values,
        "a future row never becomes latest"
    );
    let history = store
        .history(&org, window_key(account, WindowKind::Rolling5h), None, 10)
        .await
        .expect("history");
    assert_eq!(history.len(), 2);
    assert!(
        history[1].future_skew,
        "the future row is flagged in history"
    );
}

// ---------------------------------------------------------------------------
// One-time import of accounts.toml
// ---------------------------------------------------------------------------

/// An invented registry: three Claude/Codex accounts whose snapshots have
/// window lengths 18 000 s, 604 800 s and none, and one account with no
/// snapshot.
const FIXTURE_ACCOUNTS_TOML: &str = r#"
[[accounts]]
name = "work-a"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-10-01T00:00:00Z"
last_used = "2026-10-20T09:00:00Z"
status = "active"

[accounts.telemetry]
consecutive-failures = 0
plan-tier = "max"

[accounts.telemetry.rate-limits]
requests-used = 30
requests-limit = 40
reset-at = "2026-10-20T14:00:00Z"
window-seconds = 18000
observed-at = "2026-10-20T10:00:00Z"
usage-percent = 75

[[accounts]]
name = "work-b"
agent = "Claude"
aliases = []
encrypted = false
created = "2026-10-01T00:00:00Z"
last_used = "2026-10-20T09:00:00Z"
status = "active"

[accounts.telemetry]
consecutive-failures = 0

[accounts.telemetry.rate-limits]
reset-at = "2026-10-24T00:00:00Z"
window-seconds = 604800
observed-at = "2026-10-20T11:00:00Z"
usage-percent = 100

[[accounts]]
name = "team-1"
agent = "Codex"
aliases = []
encrypted = false
created = "2026-10-01T00:00:00Z"
last_used = "2026-10-20T09:00:00Z"
status = "active"

[accounts.telemetry]
consecutive-failures = 0

[accounts.telemetry.rate-limits]
requests-limit = 100
requests-remaining = 70
observed-at = "2026-10-20T12:00:00Z"

[[accounts]]
name = "idle"
agent = "Gemini"
aliases = []
encrypted = false
created = "2026-10-01T00:00:00Z"
last_used = "2026-10-20T09:00:00Z"
status = "active"
"#;

/// What one daemon start does: read the registry, derive the observations,
/// record them.
async fn daemon_start_import(
    store: &AccountLimitStore<'_>,
    org: &str,
    config: &ah_credentials::CredentialsConfig,
) -> ah_local_db::ImportReport {
    let registry = ah_credentials::storage::load_registry(config)
        .await
        .expect("load the fixture registry");
    let import = ah_credentials::account_limits::legacy_import(&registry, "dev-workstation-a");
    store
        .record_import(org, &import.windows, &import.facts, NOW)
        .await
        .expect("record the import")
}

#[tokio::test]
async fn test_legacy_accounts_toml_rate_limits_import_once() {
    let mut log = TestLog::new("account-limits-legacy-import");
    let dir = tempfile::tempdir().expect("tempdir");
    let credentials_dir = dir.path().join("credentials");
    std::fs::create_dir_all(&credentials_dir).expect("credentials dir");
    let accounts_path = credentials_dir.join("accounts.toml");
    std::fs::write(&accounts_path, FIXTURE_ACCOUNTS_TOML).expect("write accounts.toml");
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(credentials_dir.clone()),
        ..Default::default()
    };

    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let store = AccountLimitStore::new(db.pool());
    let org = ah_local_db::DEFAULT_TENANT_ID;

    let first = daemon_start_import(&store, org, &config).await;
    log.record(format!("first start: {first:?}"));
    assert_eq!(first.windows_recorded, 3);
    assert_eq!(first.windows_already_recorded, 0);
    assert_eq!(first.facts_written, 1, "only work-a has a plan tier");

    let latest = store.latest_windows(org, None).await.expect("latest");
    log.record(format!("latest: {latest:?}"));
    let kind_of = |account: &str| {
        latest
            .iter()
            .find(|row| row.values.account_id == account)
            .unwrap_or_else(|| panic!("{account} imported"))
            .values
            .clone()
    };
    let work_a = kind_of("claude:work-a");
    assert_eq!(work_a.window_kind, WindowKind::Rolling5h);
    assert_eq!(work_a.used_percent, Some(75.0));
    assert_eq!(work_a.used, Some(30.0));
    assert_eq!(work_a.limit_value, Some(40.0));
    assert_eq!(work_a.source, LimitSource::LegacyAccountsToml);
    assert_eq!(work_a.device_id, "dev-workstation-a");
    let work_b = kind_of("claude:work-b");
    assert_eq!(work_b.window_kind, WindowKind::Weekly);
    assert_eq!(work_b.status, WindowStatus::Limited);
    let team_1 = kind_of("codex:team-1");
    assert_eq!(team_1.window_kind, WindowKind::Other);
    assert_eq!(team_1.used_percent, Some(30.0));
    assert_eq!(team_1.limit_provider, LimitProvider::OpenAiChatgpt);
    assert!(latest.iter().all(|row| row.values.account_id != "gemini:idle"));

    let facts = store.credential_facts(org, None).await.expect("facts");
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].account_id, "claude:work-a");
    assert_eq!(facts[0].plan_tier.as_deref(), Some("max"));
    assert_eq!(facts[0].source, LimitSource::LegacyAccountsToml);

    // A second daemon start imports nothing.
    let second = daemon_start_import(&store, org, &config).await;
    log.record(format!("second start: {second:?}"));
    assert_eq!(second.windows_recorded, 0);
    assert_eq!(second.windows_already_recorded, 3);
    assert_eq!(second.facts_written, 0);
    assert_eq!(
        store.latest_windows(org, None).await.expect("latest"),
        latest
    );
    for account in ["claude:work-a", "claude:work-b", "codex:team-1"] {
        let kind = kind_of(account).window_kind;
        let history =
            store.history(org, window_key(account, kind), None, 10).await.expect("history");
        assert_eq!(
            history.len(),
            1,
            "{account}: one history row after two starts"
        );
    }

    // accounts.toml is untouched.
    assert_eq!(
        std::fs::read_to_string(&accounts_path).expect("read accounts.toml"),
        FIXTURE_ACCOUNTS_TOML
    );
}
