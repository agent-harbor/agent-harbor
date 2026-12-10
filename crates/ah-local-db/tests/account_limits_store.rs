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

/// The AL6 migration that widens `account_credential_facts.source` with
/// `credential_metadata`.
const METADATA_SOURCE_VERSION: i64 = 20261021000200;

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

/// Apply every embedded migration below `below` (up only), as the head
/// before `below` would.
async fn apply_below(pool: &sqlx::AnyPool, migrator: &sqlx::migrate::Migrator, below: i64) {
    for migration in migrator.iter() {
        if migration.migration_type.is_down_migration() || migration.version >= below {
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

async fn apply_version(
    pool: &sqlx::AnyPool,
    migrator: &sqlx::migrate::Migrator,
    version: i64,
    down: bool,
) {
    let migration = migrator
        .iter()
        .find(|m| m.version == version && m.migration_type.is_down_migration() == down)
        .unwrap_or_else(|| panic!("migration {version} (down: {down}) is embedded"));
    sqlx::raw_sql(migration.sql.as_ref())
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("apply {version} (down: {down}): {error}"));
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
    apply_below(pool, migrator, VERSION).await;
    // Negative control: the previous head lacks every table.
    assert_schema(log, pool, backend, false).await;
    apply_version(pool, migrator, VERSION, false).await;
    assert_schema(log, pool, backend, true).await;
    apply_version(pool, migrator, VERSION, true).await;
    assert_schema(log, pool, backend, false).await;
    // And forward again: the down migration left nothing that blocks it.
    apply_version(pool, migrator, VERSION, false).await;
    assert_schema(log, pool, backend, true).await;
}

#[tokio::test]
async fn test_account_limits_migrations_apply_and_roll_back_on_both_backends() {
    let mut log = TestLog::new("account-limits-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("previous-head.db")).await;
    exercise_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    // PostgreSQL: a fresh database on the ephemeral cluster, so the previous
    // head can be applied from scratch.
    let postgres = FreshPostgres::create().await;
    exercise_migration(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}

/// A fresh SQLite file with no migration applied.
async fn fresh_sqlite_pool(path: &std::path::Path) -> sqlx::AnyPool {
    sqlx::any::AnyPoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite:{}?mode=rwc", path.display()))
        .await
        .expect("open a fresh SQLite file")
}

/// A fresh database of its own on the ephemeral PostgreSQL cluster.
struct FreshPostgres {
    admin: sqlx::AnyPool,
    database: String,
    pool: sqlx::AnyPool,
}

impl FreshPostgres {
    async fn create() -> Self {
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
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&database_url)
            .await
            .expect("connect to the fresh database");
        Self {
            admin,
            database,
            pool,
        }
    }

    async fn drop_database(self) {
        self.pool.close().await;
        sqlx::raw_sql(&format!("DROP DATABASE {}", self.database))
            .execute(&self.admin)
            .await
            .expect("drop the fresh database");
    }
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
        refused_requests: Vec::new(),
        last_variant: None,
        exercise: Default::default(),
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
        vec![recovered.clone()]
    );

    // Milestone AL19: what a run refused round-trips, most frequent first,
    // and an empty list is stored as none.
    let refused = |host: &str, path: &str, count: u64| ah_account_limits::RefusedRequest {
        host: host.into(),
        path: path.into(),
        count,
    };
    let mut screen = recovered.clone();
    screen.collector = "agent_screen".into();
    screen.refused_requests = vec![
        refused("statsig.example", "CONNECT", 1),
        refused("api.anthropic.com", "/v1/messages", 3),
    ];
    store.upsert_collector_state(&org, &screen).await.expect("agent screen state");
    let stored = store
        .collector_state(&org, account, "agent_screen")
        .await
        .expect("read state")
        .expect("a row");
    assert_eq!(
        stored.refused_requests,
        vec![
            refused("api.anthropic.com", "/v1/messages", 3),
            refused("statsig.example", "CONNECT", 1),
        ]
    );
    screen.refused_requests.clear();
    store.upsert_collector_state(&org, &screen).await.expect("agent screen state");
    assert_eq!(
        store
            .collector_state(&org, account, "agent_screen")
            .await
            .expect("read state")
            .expect("a row")
            .refused_requests,
        Vec::new()
    );

    // Milestone AL24: the last variant round-trips, `unknown` included; a
    // value outside the registry's variant grammar is refused, so the column
    // holds identifiers only.
    let mut variant = recovered.clone();
    for id in ["v1", "unknown", "claude_dom_meters_v1"] {
        variant.last_variant = Some(id.into());
        store.upsert_collector_state(&org, &variant).await.expect("variant state");
        assert_eq!(
            store
                .collector_state(&org, account, "anthropic.oauth_usage")
                .await
                .expect("read state")
                .expect("a row")
                .last_variant
                .as_deref(),
            Some(id)
        );
    }
    for refused_id in ["V1", "five_hour: 42%", "", "abcdefghijklmnopqrstuvwxy"] {
        variant.last_variant = Some(refused_id.into());
        assert!(
            store.upsert_collector_state(&org, &variant).await.is_err(),
            "{refused_id:?} is not a variant id"
        );
    }
    assert_eq!(
        store
            .collector_state(&org, account, "anthropic.oauth_usage")
            .await
            .expect("read state")
            .expect("a row")
            .last_variant
            .as_deref(),
        Some("claude_dom_meters_v1"),
        "a refused write changes nothing"
    );

    // Milestone AL23: the fallback exercise's columns round-trip.
    let mut exercised = recovered.clone();
    exercised.collector = "browser_page".into();
    exercised.exercise = ah_local_db::CollectorExerciseState {
        last_outcome: Some(ah_account_limits::exercise::ExerciseOutcome::Disagree),
        last_at_ms: Some(NOW + MINUTE_MS),
        consecutive_disagreements: 3,
        last_primary: Some("anthropic.oauth_usage".into()),
    };
    store.upsert_collector_state(&org, &exercised).await.expect("exercised state");
    let stored = store
        .collector_state(&org, account, "browser_page")
        .await
        .expect("read state")
        .expect("a row");
    assert_eq!(stored.exercise, exercised.exercise);
    assert_eq!(
        stored.exercise.disagrees_with(),
        Some("anthropic.oauth_usage")
    );
    exercised.exercise.consecutive_disagreements = 2;
    assert_eq!(exercised.exercise.disagrees_with(), None);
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

/// The banked-reset row of a Codex account (milestone AL27): a `credits`
/// window scoped `reset_credits` whose count is `limit_value`.
fn banked_resets(count: f64, observed_at_ms: i64) -> WindowObservation {
    let mut reading = observation(
        "codex:work-b",
        WindowKind::Credits,
        WindowStatus::Ok,
        None,
        None,
        observed_at_ms,
    );
    reading.values.agent = "codex".into();
    reading.values.limit_provider = LimitProvider::OpenAiChatgpt;
    reading.values.scope = ah_account_limits::RESET_CREDITS_SCOPE.into();
    reading.values.label = None;
    reading.values.limit_value = Some(count);
    reading.values.unit = Some(ah_account_limits::RESET_CREDITS_UNIT.into());
    reading.values.window_seconds = None;
    reading.values.source = LimitSource::ProxyBody;
    reading.values.source_detail = Some("/backend-api/wham/usage".into());
    reading
}

async fn exercise_banked_resets(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al27");
    let key = WindowKey {
        account_id: "codex:work-b",
        window_kind: WindowKind::Credits,
        scope: ah_account_limits::RESET_CREDITS_SCOPE,
    };
    // The row needs no migration: the existing `window_kind` CHECK takes it.
    for (count, at) in [
        (3.0, NOW),
        (3.0, NOW + MINUTE_MS),
        (2.0, NOW + 2 * MINUTE_MS),
    ] {
        store
            .record_observation(&org, &banked_resets(count, at), None, at)
            .await
            .expect("the banked-reset row is stored");
    }
    let latest = store.latest_windows(&org, Some("codex:work-b")).await.expect("latest");
    assert_eq!(latest.len(), 1, "{latest:#?}");
    assert_eq!(latest[0].values.limit_value, Some(2.0));
    assert_eq!(latest[0].values.unit.as_deref(), Some("resets"));
    let history = store.history(&org, key, None, 100).await.expect("history");
    let counts: Vec<Option<f64>> =
        history.iter().map(|row| row.observation.values.limit_value).collect();
    log.record(format!("banked-reset history: {counts:?}"));
    // The repeated 3 is deduplicated; the change to 2, two minutes later, is
    // a history row of its own, so the sync worker pushes it.
    assert_eq!(history.len(), 2, "{counts:?}");
    assert!(
        counts.contains(&Some(3.0)) && counts.contains(&Some(2.0)),
        "{counts:?}"
    );

    // AL27 review: a credits balance that falls with every response (Codex's
    // `x-codex-credits-balance`, a pay-as-you-go balance) is not a new value
    // each time. 200 readings in under ten minutes, each lower, take the
    // latest row at once and append one history row, not 200.
    let balance_key = WindowKey {
        account_id: "codex:work-b",
        window_kind: WindowKind::Credits,
        scope: "",
    };
    let mut last = 0.0;
    for index in 0..200i64 {
        let at = NOW + index * 2_000;
        last = 50.0 - index as f64 * 0.01;
        let mut reading = banked_resets(last, at);
        reading.values.scope = String::new();
        reading.values.unit = Some("credits".into());
        reading.values.source = LimitSource::ProxyHeader;
        reading.values.source_detail = Some("codex-credits".into());
        store
            .record_observation(&org, &reading, None, at)
            .await
            .expect("the balance is stored");
    }
    let latest = store.latest_windows(&org, Some("codex:work-b")).await.expect("latest");
    let balance = latest
        .iter()
        .find(|row| row.values.window_kind == WindowKind::Credits && row.values.scope.is_empty())
        .expect("the balance row");
    assert_eq!(
        balance.values.limit_value,
        Some(last),
        "the latest row is current"
    );
    let history = store.history(&org, balance_key, None, 1_000).await.expect("history");
    log.record(format!(
        "credits balance history after 200 falling readings: {} rows",
        history.len()
    ));
    assert_eq!(history.len(), 1, "a falling balance does not flood history");
}

/// A 5-hour-limit marker of a Claude account (milestone AL48): an `other`
/// window scoped `five_hour_limit/api` whose `label` is the verdict.
fn five_hour_marker(verdict: &str, observed_at_ms: i64) -> WindowObservation {
    let mut reading = observation(
        "claude:work-a",
        WindowKind::Other,
        WindowStatus::Ok,
        None,
        None,
        observed_at_ms,
    );
    reading.values.scope = ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE.into();
    reading.values.label = Some(verdict.into());
    reading.values.used_percent = None;
    reading.values.window_seconds = None;
    reading.values.source = LimitSource::ProviderApi;
    reading.values.source_detail = Some("/api/oauth/usage".into());
    reading
}

async fn exercise_five_hour_markers(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al48");
    let key = WindowKey {
        account_id: "claude:work-a",
        window_kind: WindowKind::Other,
        scope: ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE,
    };
    // A 5-hour reading, then the usage API's verdicts: present twice, then
    // absent (the account was verified). No migration: the existing
    // `window_kind` CHECK takes the row.
    let five_hour = observation(
        "claude:work-a",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(40.0),
        Some(NOW + HOUR_MS),
        NOW,
    );
    store
        .record_observation(&org, &five_hour, None, NOW)
        .await
        .expect("the 5-hour window is stored");
    for (verdict, at) in [
        ("present", NOW),
        ("present", NOW + MINUTE_MS),
        ("absent", NOW + 2 * MINUTE_MS),
    ] {
        store
            .record_observation(&org, &five_hour_marker(verdict, at), None, at)
            .await
            .expect("the marker is stored");
    }
    // A later partial reading with no 5-hour window (a weekly window alone)
    // leaves both the marker and the 5-hour row as they are.
    let weekly = observation(
        "claude:work-a",
        WindowKind::Weekly,
        WindowStatus::Ok,
        Some(10.0),
        Some(NOW + 3 * 24 * HOUR_MS),
        NOW + 3 * MINUTE_MS,
    );
    store
        .record_observation(&org, &weekly, None, NOW + 3 * MINUTE_MS)
        .await
        .expect("the weekly window is stored");
    let latest = store.latest_windows(&org, Some("claude:work-a")).await.expect("latest");
    let marker = latest
        .iter()
        .find(|row| row.values.scope == ah_account_limits::FIVE_HOUR_LIMIT_API_SCOPE)
        .expect("the marker row");
    assert_eq!(marker.values.label.as_deref(), Some("absent"));
    assert_eq!(marker.values.observed_at_ms, NOW + 2 * MINUTE_MS);
    let five = latest
        .iter()
        .find(|row| row.values.window_kind == WindowKind::Rolling5h)
        .expect("the 5-hour row is kept in the store");
    assert_eq!(five.values.used_percent, Some(40.0));
    assert_eq!(latest.len(), 3, "{latest:#?}");
    let history = store.history(&org, key, None, 100).await.expect("history");
    let verdicts: Vec<Option<String>> =
        history.iter().map(|row| row.observation.values.label.clone()).collect();
    log.record(format!("5-hour-limit marker history: {verdicts:?}"));
    // The repeated `present` is deduplicated; the flip to `absent`, within
    // the ten-minute period, is a history row of its own, so the sync worker
    // pushes it at once.
    assert_eq!(history.len(), 2, "{verdicts:?}");
    assert!(verdicts.contains(&Some("absent".into())), "{verdicts:?}");
}

/// AL48: the 5-hour-limit marker row is stored by the existing schema on
/// both backends; the newest verdict is the latest row; a flip is a history
/// row even within the deduplication period (`same_window_values` compares a
/// marker's `label`); and a reading without a 5-hour window changes neither
/// the marker nor the stored 5-hour row.
#[tokio::test]
async fn test_al48_a_five_hour_limit_marker_flip_reaches_history_on_both_backends() {
    let mut log = TestLog::new("account-limits-five-hour-markers");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_five_hour_markers(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_five_hour_markers(&mut log, &postgres).await;
}

/// The spend circuit-breaker's primary window
/// (`AccountLimitStore::subscription_window_used_percent`) of one account
/// of a fresh organization of `db` that holds a 95 % account-wide
/// `rolling_5h` row and a 20 % weekly row observed at `NOW`, then, in order,
/// `after`'s readings (each with its observation time), read five minutes
/// after `NOW`.
async fn primary_window_after(
    log: &mut TestLog,
    db: &Database,
    case: &str,
    after: Vec<WindowObservation>,
) -> Option<f64> {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al48-spend");
    let five_hour = observation(
        "claude:work-a",
        WindowKind::Rolling5h,
        WindowStatus::Warning,
        Some(95.0),
        Some(NOW + 2 * HOUR_MS),
        NOW,
    );
    let mut weekly = observation(
        "claude:work-a",
        WindowKind::Weekly,
        WindowStatus::Ok,
        Some(20.0),
        Some(NOW + 3 * 24 * HOUR_MS),
        NOW,
    );
    weekly.values.window_seconds = Some(7 * 24 * 3600);
    for reading in std::iter::once(five_hour).chain(std::iter::once(weekly)).chain(after) {
        let at = reading.values.observed_at_ms;
        store
            .record_observation(&org, &reading, None, at)
            .await
            .expect("the reading is stored");
    }
    let read = store
        .subscription_window_used_percent(&org, "claude:work-a", NOW + 5 * MINUTE_MS)
        .await
        .expect("the primary window reads");
    log.record(format!("{case}: primary window {read:?}"));
    read
}

/// The AL48 primary-window checks of
/// `test_account_limits_subscription_window_skips_a_superseded_five_hour_row_on_both_backends`,
/// against `db`.
async fn exercise_subscription_window_five_hour(log: &mut TestLog, db: &Database) {
    // Controls: the 5-hour limit is present, so the 5-hour row binds.
    let present = primary_window_after(
        log,
        db,
        "marker present",
        vec![five_hour_marker("present", NOW + MINUTE_MS)],
    )
    .await;
    assert_eq!(
        present,
        Some(95.0),
        "5-hour marker present: the primary window must read 95 %"
    );
    let unmarked = primary_window_after(log, db, "no marker", Vec::new()).await;
    assert_eq!(
        unmarked,
        Some(95.0),
        "no 5-hour marker: the primary window must read 95 %"
    );

    // The case under test: the limit is absent, so the row is superseded.
    let absent = primary_window_after(
        log,
        db,
        "marker absent",
        vec![five_hour_marker("absent", NOW + MINUTE_MS)],
    )
    .await;
    assert_eq!(
        absent,
        Some(20.0),
        "5-hour marker absent: the primary window must read 20 %"
    );

    // A usage-API 5-hour reading after the absent verdict flips the state
    // back to present, and the 5-hour row binds again.
    let mut reappeared = observation(
        "claude:work-a",
        WindowKind::Rolling5h,
        WindowStatus::Warning,
        Some(96.0),
        Some(NOW + 2 * HOUR_MS),
        NOW + 2 * MINUTE_MS,
    );
    reappeared.values.source = LimitSource::ProviderApi;
    reappeared.values.source_detail = Some("/api/oauth/usage".into());
    let flipped = primary_window_after(
        log,
        db,
        "marker absent, then a usage-API 5-hour reading",
        vec![five_hour_marker("absent", NOW + MINUTE_MS), reappeared],
    )
    .await;
    assert_eq!(
        flipped,
        Some(96.0),
        "a 5-hour reading after the absent verdict: the primary window must read 96 %"
    );
}

/// AL48 (`specs/Account-Limits-Dashboard.md` § "Accounts with no 5-hour
/// limit"; `specs/Spend-Circuit-Breakers.md` § "Precision and Accounting
/// Rules", item 3): the spend breaker's primary window reads an account's
/// account-wide `rolling_5h` row only while its 5-hour limit is not
/// `absent`. The row of an account whose limit is absent stays in the store
/// (the headers keep recording it) but is superseded: a 95 % reading there
/// must not refuse an account whose only binding window, the weekly one, is
/// at 20 %. The state is the one every surface derives
/// (`ah_account_limits::five_hour_limit_state`): the controls, a `present`
/// marker and no marker at all, read the 5-hour row; a non-header 5-hour
/// reading observed after an `absent` marker flips the state back and is
/// read again. Regression test for the issue recorded 2026-12-05, "The spend
/// breaker's primary window reads the superseded five-hour row of an account
/// with no five-hour limit". Both backends: the store code is shared, and the
/// marker and window rows go through each backend's own SQL.
#[tokio::test]
async fn test_account_limits_subscription_window_skips_a_superseded_five_hour_row_on_both_backends()
{
    let mut log = TestLog::new("account-limits-subscription-window-five-hour-marker");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_subscription_window_five_hour(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_subscription_window_five_hour(&mut log, &postgres).await;
}

/// AL27: the banked-reset row is stored by the existing schema on both
/// backends, and a changed count is a new history row even within the
/// ten-minute deduplication period (`same_window_values` compares
/// `limit_value`), so it reaches the history and the synchronization.
#[tokio::test]
async fn test_al27_a_changed_banked_reset_count_reaches_history_on_both_backends() {
    let mut log = TestLog::new("account-limits-banked-resets");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_banked_resets(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_banked_resets(&mut log, &postgres).await;
}

/// AL27 review: the banked-reset row through the synchronization as it
/// stands (AL15-AL17), with no code of its own. A device's two history rows
/// (3, then 2) are its pending upload; the server stores the batch; the
/// server's latest row is what a pull serves; and a second device merging
/// that pull holds the row with its count, unit, scope and next
/// availability. The organizations stand in for the three databases.
async fn exercise_banked_reset_sync(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let (device_org, server_org, peer_org) = (
        fresh("org-al27-dev"),
        fresh("org-al27-srv"),
        fresh("org-al27-peer"),
    );
    let device = "a27000000000000000000000000000d1";
    let next_available = NOW + 3 * HOUR_MS;
    for (count, at) in [(3.0, NOW), (2.0, NOW + MINUTE_MS)] {
        let mut reading = banked_resets(count, at);
        reading.values.device_id = device.to_string();
        reading.values.reset_at_ms = Some(next_available);
        reading.values.label = Some("five_hour".into());
        store
            .record_observation(&device_org, &reading, None, at)
            .await
            .expect("the device records the row");
    }
    let pending = store
        .pending_uploads(&device_org, device, 0, 100)
        .await
        .expect("the pending upload");
    let pushed: Vec<Option<f64>> =
        pending.iter().map(|row| row.observation.values.limit_value).collect();
    log.record(format!("banked-reset upload: {pushed:?}"));
    assert_eq!(pushed, [Some(3.0), Some(2.0)], "both counts are pushed");
    assert!(pending.iter().all(|row| row.observation.values.scope == "reset_credits"));

    let batch: Vec<(WindowObservation, Option<i64>)> = pending
        .iter()
        .map(|row| (row.observation.clone(), Some(row.local_seq)))
        .collect();
    store
        .record_batch(&server_org, &batch, None, NOW + 2 * MINUTE_MS)
        .await
        .expect("the server stores the batch");
    let pulled = store.pulled_windows(&server_org, None).await.expect("the pull");
    assert_eq!(pulled.len(), 1, "{pulled:#?}");
    let served = &pulled[0].row.values;
    assert_eq!(
        (
            served.window_kind,
            served.scope.as_str(),
            served.limit_value
        ),
        (WindowKind::Credits, "reset_credits", Some(2.0))
    );

    store
        .record_pulled_window(&peer_org, served, pulled[0].local_seq, NOW + 3 * MINUTE_MS)
        .await
        .expect("the peer merges the pull");
    let peer = store.latest_windows(&peer_org, Some("codex:work-b")).await.expect("latest");
    assert_eq!(peer.len(), 1, "{peer:#?}");
    let row = &peer[0].values;
    assert_eq!(row.limit_value, Some(2.0));
    assert_eq!(row.unit.as_deref(), Some("resets"));
    assert_eq!(row.reset_at_ms, Some(next_available));
    assert_eq!(row.label.as_deref(), Some("five_hour"));
    assert_eq!(row.device_id, device, "the observing device is kept");
}

/// AL27 review, older clients and servers: the banked-reset row is carried
/// by the existing push, ingest and pull on both backends, unchanged.
#[tokio::test]
async fn test_al27_the_banked_reset_row_synchronizes_on_both_backends() {
    let mut log = TestLog::new("account-limits-banked-reset-sync");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_banked_reset_sync(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_banked_reset_sync(&mut log, &postgres).await;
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

// ---------------------------------------------------------------------------
// AL6: credential facts from local metadata
// ---------------------------------------------------------------------------

/// Insert one facts row with `source`, as raw SQL so the CHECK is what is
/// tested.
async fn insert_facts_with_source(
    pool: &sqlx::AnyPool,
    account_id: &str,
    source: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO account_credential_facts (org_id, account_id, device_id, signed_in, \
         access_expires_at_ms, factors_json, observed_at_ms, source, observation_id, \
         updated_at_ms) VALUES ('org', $1, 'dev-a', 'signed_in', 42, '[]', 1, $2, $3, 1)",
    )
    .bind(account_id)
    .bind(source)
    .bind(ObservationId::generate(1).as_str().to_string())
    .execute(pool)
    .await
    .map(|_| ())
}

/// Every column of the AL1 `account_credential_facts` table, in its order.
const AL1_FACTS_COLUMNS: [&str; 18] = [
    "org_id",
    "account_id",
    "device_id",
    "signed_in",
    "credential_kind",
    "access_expires_at_ms",
    "refresh_expires_at_ms",
    "issued_token_expires_at_ms",
    "session_expires_at_ms",
    "plan_tier",
    "last_verified_at_ms",
    "last_verify_result",
    "refresh_urgency",
    "factors_json",
    "observed_at_ms",
    "source",
    "observation_id",
    "updated_at_ms",
];

/// Every facts row as one line of every column's text (NULL spelled out),
/// in primary-key order; the same SQL on both backends.
async fn full_facts_dump(pool: &sqlx::AnyPool) -> Vec<String> {
    let line = AL1_FACTS_COLUMNS
        .iter()
        .map(|column| format!("COALESCE(CAST({column} AS TEXT), 'NULL')"))
        .collect::<Vec<_>>()
        .join(" || '|' || ");
    sqlx::query(&format!(
        "SELECT {line} AS line FROM account_credential_facts \
         ORDER BY org_id, account_id, device_id"
    ))
    .fetch_all(pool)
    .await
    .expect("dump facts")
    .iter()
    .map(|row| row.try_get::<String, _>("line").expect("line"))
    .collect()
}

async fn exercise_metadata_source_migration(
    log: &mut TestLog,
    pool: &sqlx::AnyPool,
    backend: Backend,
) {
    let migrator = match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    };
    apply_below(pool, migrator, METADATA_SOURCE_VERSION).await;
    // Negative control: the AL1 table refuses the new source.
    assert!(
        insert_facts_with_source(pool, "claude:refused", "credential_metadata")
            .await
            .is_err(),
        "{backend:?}: AL1 refuses credential_metadata"
    );
    insert_facts_with_source(pool, "claude:legacy", "legacy_accounts_toml")
        .await
        .expect("an AL1 row");
    // A row with every column set, so the SQLite rebuild is shown to copy
    // each one (a dropped or reordered column changes the dump).
    sqlx::query(
        "INSERT INTO account_credential_facts (org_id, account_id, device_id, signed_in, \
         credential_kind, access_expires_at_ms, refresh_expires_at_ms, \
         issued_token_expires_at_ms, session_expires_at_ms, plan_tier, last_verified_at_ms, \
         last_verify_result, refresh_urgency, factors_json, observed_at_ms, source, \
         observation_id, updated_at_ms) VALUES ('org', 'codex:full', 'dev-b', 'invalid', \
         'rotating-token', 101, 102, 103, 104, 'plus', 105, 'invalid', \
         'reactive-invalidation', '[{\"kind\":\"totp\",\"label\":\"phone\",\"enrolled_at\":7}]', \
         106, 'provider_api', $1, 107)",
    )
    .bind(ObservationId::generate(2).as_str().to_string())
    .execute(pool)
    .await
    .expect("a full AL1 row");
    let full_rows_before = full_facts_dump(pool).await;
    assert_eq!(full_rows_before.len(), 2, "{backend:?}: both AL1 rows");
    assert!(
        full_rows_before[1].contains("|101|102|103|104|plus|105|invalid|reactive-invalidation|"),
        "{backend:?}: the dump carries every column: {}",
        full_rows_before[1]
    );

    apply_version(pool, migrator, METADATA_SOURCE_VERSION, false).await;
    let kept = full_facts_dump(pool).await;
    log.record(format!("{backend:?} after up: {kept:?}"));
    assert_eq!(
        kept, full_rows_before,
        "{backend:?}: existing rows are kept unchanged, every column"
    );
    insert_facts_with_source(pool, "claude:derived", "credential_metadata")
        .await
        .expect("credential_metadata is accepted");
    assert!(
        insert_facts_with_source(pool, "claude:bogus", "guessed").await.is_err(),
        "{backend:?}: other spellings are still refused"
    );
    let duplicate = insert_facts_with_source(pool, "claude:derived", "provider_api").await;
    assert!(duplicate.is_err(), "{backend:?}: the primary key survives");

    apply_version(pool, migrator, METADATA_SOURCE_VERSION, true).await;
    let after_down = full_facts_dump(pool).await;
    log.record(format!("{backend:?} after down: {after_down:?}"));
    assert_eq!(
        after_down, full_rows_before,
        "{backend:?}: the down migration drops derived rows only, keeping every column"
    );
    assert!(
        insert_facts_with_source(pool, "claude:refused", "credential_metadata")
            .await
            .is_err(),
        "{backend:?}: refused again after the down migration"
    );
    apply_version(pool, migrator, METADATA_SOURCE_VERSION, false).await;
    insert_facts_with_source(pool, "claude:derived", "credential_metadata")
        .await
        .expect("accepted again after re-applying");
}

#[tokio::test]
async fn test_credential_metadata_source_migration_on_both_backends() {
    let mut log = TestLog::new("account-limits-metadata-source-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("al1-head.db")).await;
    exercise_metadata_source_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    let postgres = FreshPostgres::create().await;
    exercise_metadata_source_migration(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}

/// The stem every marker secret below carries.
const AL6_MARKER: &str = "AL6MARKER";
/// A TOTP seed (RFC 6238 Appendix B, Base32) is itself a secret here.
const AL6_TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const AL6_FACTOR_PASSPHRASE: &str = "AL6MARKER-fleet-passphrase";
const AL6_AT_REST_PASSPHRASE: &str = "AL6MARKER-at-rest-passphrase";

fn al6_jwt(claims: serde_json::Value) -> String {
    use base64::Engine as _;
    let encode = |value: &serde_json::Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
    };
    format!(
        "{}.{}.AL6MARKER-signature",
        encode(&serde_json::json!({"alg": "RS256", "kid": "AL6MARKER-kid"})),
        encode(&claims)
    )
}

/// Every column of every row of every account limits table, as text.
async fn dump_account_limit_tables(pool: &sqlx::AnyPool) -> String {
    let mut dump = String::new();
    for table in TABLES {
        let columns: Vec<String> =
            sqlx::query(&format!("SELECT name FROM pragma_table_info('{table}')"))
                .fetch_all(pool)
                .await
                .expect("table columns")
                .iter()
                .map(|row| row.try_get::<String, _>("name").expect("column name"))
                .collect();
        assert!(!columns.is_empty(), "{table} has columns");
        let line = columns
            .iter()
            .map(|column| format!("COALESCE(CAST({column} AS TEXT), 'NULL')"))
            .collect::<Vec<_>>()
            .join(" || '|' || ");
        for row in sqlx::query(&format!("SELECT {line} AS line FROM {table}"))
            .fetch_all(pool)
            .await
            .expect("dump table")
        {
            dump.push_str(table);
            dump.push(':');
            dump.push_str(&row.try_get::<String, _>("line").expect("line"));
            dump.push('\n');
        }
    }
    dump
}

/// AL6: facts derived from credentials seeded with marker secrets, stored
/// through the real store, leave no marker (nor a fragment of one) in any
/// account limits table or in the database files.
#[tokio::test]
async fn test_credential_facts_never_store_secret_bytes() {
    use ah_credentials::{Account, AgentSoftware, VerifyResult, kind::CredentialKind};
    use chrono::{Duration, TimeZone as _, Utc};
    use serde_json::json;

    let mut log = TestLog::new("account-limits-facts-no-secret");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(dir.path().join("credentials")),
        ..Default::default()
    };
    let now = Utc.timestamp_opt(Utc::now().timestamp(), 0).single().expect("now");
    let claude_expiry = now + Duration::hours(7);
    let codex_expiry = now + Duration::minutes(50);
    let setup_expiry = now + Duration::days(300);

    let account = |name: &str, agent| Account::new(name.to_string(), agent);
    let mut claude = account("marker-claude", AgentSoftware::Claude);
    claude.telemetry.plan_tier = Some("max".into());
    claude.telemetry.last_verify_result = Some(VerifyResult::Success);
    let codex = account("marker-codex", AgentSoftware::Codex);
    let gemini = account("marker-gemini", AgentSoftware::Gemini);
    let setup = account("marker-setup", AgentSoftware::Claude);
    let mut key = account("marker-key", AgentSoftware::Codex);
    key.credential_kind = Some(CredentialKind::StaticKey);
    let mut browser = account("marker-browser", AgentSoftware::Claude);
    browser.credential_kind = Some(CredentialKind::BrowserSession);
    let mut sealed = account("marker-sealed", AgentSoftware::Claude);
    sealed.encrypted = true;
    // AL14: OpenCode's GitHub Copilot login (a `gho_` GitHub token) and an
    // OpenCode OpenRouter key (`sk-or-`), the credentials the Copilot and
    // OpenRouter collectors present.
    let copilot = account("marker-copilot", AgentSoftware::Opencode);
    let openrouter = account("marker-openrouter", AgentSoftware::Opencode);

    let codex_access = al6_jwt(json!({
        "exp": codex_expiry.timestamp(),
        "sub": "AL6MARKER-subject",
        "email": "al6marker@example.invalid"
    }));
    let codex_id = al6_jwt(json!({
        "https://api.openai.com/auth": {"chatgpt_plan_type": "plus", "user_id": "AL6MARKER-user"}
    }));
    let payloads = [
        (
            &claude,
            json!({"claudeAiOauth": {
                "accessToken": "sk-ant-oat01-AL6MARKER-claude-access",
                "refreshToken": "sk-ant-ort01-AL6MARKER-claude-refresh",
                "expiresAt": claude_expiry.timestamp_millis(),
                "subscriptionType": "max"
            }}),
        ),
        (
            &codex,
            json!({"tokens": {
                "access_token": codex_access,
                "id_token": codex_id,
                "refresh_token": "AL6MARKER-codex-refresh",
                "account_id": "AL6MARKER-account"
            }}),
        ),
        (
            &gemini,
            json!({"oauth_creds.json": {
                "access_token": "ya29.AL6MARKER-gemini-access",
                "refresh_token": "1//AL6MARKER-gemini-refresh",
                "expiry_date": (now + Duration::minutes(30)).timestamp_millis()
            }}),
        ),
        (
            &setup,
            json!({
                "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-AL6MARKER-setup",
                "token_kind": "setup-token",
                "expires_at": setup_expiry.to_rfc3339()
            }),
        ),
        (&key, json!({"OPENAI_API_KEY": "sk-AL6MARKER-static-key"})),
        (
            &browser,
            json!({"cookies": [{
                "name": "AL6MARKER-cookie-name",
                "value": "AL6MARKER-cookie-value",
                "expires": (now + Duration::days(2)).timestamp()
            }]}),
        ),
        (
            &sealed,
            json!({"claudeAiOauth": {
                "accessToken": "sk-ant-oat01-AL6MARKER-sealed",
                "expiresAt": claude_expiry.timestamp_millis()
            }}),
        ),
        (
            &copilot,
            json!({"github-copilot": {
                "type": "oauth",
                "refresh": "gho_AL6MARKER-copilot-token",
                "access": "gho_AL6MARKER-copilot-token",
                "expires": 0
            }}),
        ),
        (
            &openrouter,
            json!({"openrouter": {"type": "api", "key": "sk-or-v1-AL6MARKER-openrouter-key"}}),
        ),
    ];
    let mut registry = ah_credentials::types::AccountRegistry::new();
    for (account, _) in &payloads {
        registry.add_account((*account).clone());
    }
    ah_credentials::storage::save_registry(&config, &registry)
        .await
        .expect("registry");
    for (account, payload) in &payloads {
        let passphrase = account.encrypted.then_some(AL6_AT_REST_PASSPHRASE);
        ah_credentials::storage::write_account_credentials(
            &config, account, payload, passphrase, None,
        )
        .await
        .expect("credential");
    }
    ah_credentials::two_factor::VaultTwoFactorStore::new(config.clone(), AL6_FACTOR_PASSPHRASE)
        .enroll_totp("marker-claude", "phone", AL6_TOTP_SEED)
        .await
        .expect("enroll a factor");

    let database_path = dir.path().join("daemon.sqlite");
    let db = open_sqlite(&database_path).await;
    let store = AccountLimitStore::new(db.pool());
    let org = ah_local_db::DEFAULT_TENANT_ID;
    let facts =
        // Derived after the registry was written, as at a daemon start, so the
        // facts are newer than the legacy import's (stamped with `last_used`).
        ah_credentials::account_limits::derive_registry_credential_facts(
            &config,
            "dev-al6",
            now + Duration::seconds(2),
        )
            .await
            .expect("derive");
    assert_eq!(facts.len(), payloads.len());
    for facts in &facts {
        assert!(store.upsert_credential_facts(org, facts, NOW).await.expect("store"));
    }
    // The legacy import of the same registry goes through the same tables.
    let import = ah_credentials::account_limits::legacy_import(&registry, "dev-al6");
    store
        .record_import(org, &import.windows, &import.facts, NOW)
        .await
        .expect("import");

    let dump = dump_account_limit_tables(db.pool()).await;
    log.record(format!("dump:\n{dump}"));
    // Vacuity guard: the dump holds the derived rows and their expiries.
    assert!(!dump.is_empty());
    for expected in [
        "claude:marker-claude".to_string(),
        "codex:marker-codex".to_string(),
        "opencode:marker-copilot".to_string(),
        "opencode:marker-openrouter".to_string(),
        "credential_metadata".to_string(),
        claude_expiry.timestamp_millis().to_string(),
        (codex_expiry.timestamp() * 1000).to_string(),
        setup_expiry.timestamp_millis().to_string(),
        "\"label\":\"phone\"".to_string(),
        "plus".to_string(),
    ] {
        assert!(dump.contains(&expected), "the dump holds {expected}");
    }
    for secret in [
        AL6_MARKER,
        "al6marker",
        AL6_TOTP_SEED,
        "ya29.",
        "sk-ant-",
        "gho_",
        "sk-or-",
        "eyJ",
    ] {
        assert!(
            !dump.contains(secret),
            "a stored column holds secret material ({} bytes of dump)",
            dump.len()
        );
    }

    // The database files themselves, after a checkpoint.
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(db.pool())
        .await
        .expect("checkpoint");
    db.pool().close().await;
    for entry in std::fs::read_dir(dir.path()).expect("database dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("daemon.sqlite") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).expect("database file");
        for secret in [AL6_MARKER.as_bytes(), AL6_TOTP_SEED.as_bytes()] {
            assert!(
                !bytes.windows(secret.len()).any(|window| window == secret),
                "{name} holds secret material"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Ingest batches (milestone AL15)
// ---------------------------------------------------------------------------

/// How many history rows `device_id` has in `org`.
async fn history_rows(db: &Database, org: &str, device_id: &str) -> i64 {
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        "SELECT COUNT(*) AS n FROM account_limit_observations WHERE org_id = ? AND device_id = ?",
    )
    .await
    .expect("portable");
    sqlx::query(&sql)
        .bind(org)
        .bind(device_id)
        .fetch_one(db.pool())
        .await
        .expect("count")
        .try_get::<i64, _>("n")
        .expect("n")
}

/// A batch is one transaction: a batch whose last observation the database
/// refuses (a negative `used_percent` breaks its CHECK) stores none of its
/// observations and no device progress. A good batch stores every
/// observation with the sender's `local_seq` and the device's progress, whose
/// `last_ingested_local_seq` never moves back; a replay is
/// `AlreadyRecorded` throughout.
async fn exercise_batch_atomicity(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al15");
    let device = fresh("proxy");
    let reading = |account: &str, used: f64, at: i64| {
        let mut reading = observation(
            account,
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(used),
            Some(NOW + 3 * HOUR_MS),
            at,
        );
        reading.values.device_id = device.clone();
        reading
    };
    let progress = |seq: i64, skew: i64| ah_local_db::DeviceIngestProgress {
        device_id: device.clone(),
        last_ingested_local_seq: seq,
        clock_skew_ms: skew,
        last_seen_at_ms: Some(NOW),
    };

    let mut refused = reading("claude:work-b", 5.0, NOW + 2);
    refused.values.used_percent = Some(-1.0);
    let failing = vec![
        (reading("claude:work-a", 10.0, NOW + 1), Some(1)),
        (refused, Some(2)),
    ];
    assert!(
        store
            .record_batch(&org, &failing, Some(&progress(2, 4_000)), NOW)
            .await
            .is_err(),
        "the database refuses the second observation"
    );
    assert_eq!(
        history_rows(db, &org, &device).await,
        0,
        "the first rolled back with it"
    );
    assert_eq!(
        store.device_ingest_progress(&org, &device).await.expect("progress"),
        None,
        "no progress is written for a refused batch"
    );
    assert!(store.latest_windows(&org, None).await.expect("windows").is_empty());
    log.record("a refused batch stored nothing");

    let good = vec![
        (reading("claude:work-a", 10.0, NOW + 1), Some(1)),
        (reading("claude:work-b", 20.0, NOW + 2), Some(2)),
    ];
    let outcomes = store
        .record_batch(&org, &good, Some(&progress(2, 4_000)), NOW)
        .await
        .expect("store");
    assert!(outcomes.iter().all(|outcome| matches!(
        outcome,
        RecordOutcome::Recorded {
            appended_local_seq: Some(_),
            ..
        }
    )));
    assert_eq!(history_rows(db, &org, &device).await, 2);
    let stored = store.device_ingest_progress(&org, &device).await.expect("read").expect("some");
    assert_eq!(
        (stored.last_ingested_local_seq, stored.clock_skew_ms),
        (2, 4_000)
    );

    let replay = store
        .record_batch(&org, &good, Some(&progress(1, 3_000)), NOW)
        .await
        .expect("replay");
    assert!(replay.iter().all(|outcome| *outcome == RecordOutcome::AlreadyRecorded));
    assert_eq!(history_rows(db, &org, &device).await, 2);
    let stored = store.device_ingest_progress(&org, &device).await.expect("read").expect("some");
    assert_eq!(
        (stored.last_ingested_local_seq, stored.clock_skew_ms),
        (2, 3_000),
        "the sequence never moves back; the skew is replaced"
    );
    log.record("a good batch and its replay");
}

#[tokio::test]
async fn test_store_batch_is_one_transaction_on_both_backends() {
    let mut log = TestLog::new("account-limits-batch");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_batch_atomicity(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_batch_atomicity(&mut log, &postgres).await;
}

async fn latest_work_a(store: &AccountLimitStore<'_>, org: &str) -> WindowValues {
    store.latest_windows(org, Some("claude:work-a")).await.expect("latest")[0]
        .values
        .clone()
}

/// Milestone AL16, on one backend: a device's own observations take the
/// acknowledged skew (observation time and relative reset; an absolute reset
/// stays), are re-merged against a pulled row of another device, later own
/// observations are corrected when recorded, a pulled row without a history
/// row takes the latest row only, and a device id binds to one client.
async fn exercise_device_sync(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al16");
    let own = "a16000000000000000000000000000d1";
    const SKEW: i64 = -10 * MINUTE_MS;
    let mine = |used: f64, raw: i64, reset: i64, basis: ResetBasis| {
        let mut reading = observation(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(used),
            Some(reset),
            raw,
        );
        reading.values.device_id = own.to_string();
        reading.reset_basis = basis;
        reading
    };
    // Recorded on a clock ten minutes fast, before any acknowledgement.
    let relative = mine(
        30.0,
        NOW + 10 * MINUTE_MS,
        NOW + 3 * HOUR_MS,
        ResetBasis::Relative,
    );
    store
        .record_observation(&org, &relative, None, NOW + 10 * MINUTE_MS)
        .await
        .expect("record");
    // Another device's reading the server holds, observed (on the server's
    // clock) five minutes before ours really was.
    let mut pulled = observation(
        "claude:work-a",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(55.0),
        Some(NOW + 3 * HOUR_MS),
        NOW - 5 * MINUTE_MS,
    )
    .values;
    pulled.device_id = "a16000000000000000000000000000e2".to_string();
    store.record_pulled_window(&org, &pulled, Some(7), NOW).await.expect("pull");
    assert_eq!(
        latest_work_a(&store, &org).await.device_id,
        own,
        "uncorrected, our reading looks ten minutes newer and wins"
    );

    // The server acknowledges our first batch with a -10 min skew.
    store
        .write_sync_cursor(
            &org,
            &ah_local_db::SyncCursorRow {
                server_id: "hub".to_string(),
                last_acked_local_seq: 1,
                last_pulled_cursor: None,
                clock_skew_ms: SKEW,
                last_contact_at_ms: Some(NOW),
            },
            NOW,
        )
        .await
        .expect("cursor");
    store
        .apply_acknowledged_skew(&org, own, 1, SKEW, NOW + 10 * MINUTE_MS)
        .await
        .expect("apply the skew");
    let history = store
        .history(
            &org,
            window_key("claude:work-a", WindowKind::Rolling5h),
            None,
            10,
        )
        .await
        .expect("history");
    let corrected = history
        .iter()
        .find(|row| row.observation.values.device_id == own)
        .expect("our row");
    assert_eq!(
        corrected.observation.values.observed_at_ms, NOW,
        "on the server's clock"
    );
    assert_eq!(
        corrected.observation.values.reset_at_ms,
        Some(NOW + 3 * HOUR_MS + SKEW),
        "the relative reset moved with it"
    );
    assert_eq!(
        corrected.observation.observed_at_raw_ms,
        NOW + 10 * MINUTE_MS,
        "raw kept"
    );
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        relative.values.observation_id,
        "corrected, ours is still newer than the pulled reading"
    );
    // Applying the same skew again changes nothing.
    store
        .apply_acknowledged_skew(&org, own, 1, SKEW, NOW + 10 * MINUTE_MS)
        .await
        .expect("again");
    let again = store
        .history(
            &org,
            window_key("claude:work-a", WindowKind::Rolling5h),
            None,
            10,
        )
        .await
        .expect("history");
    assert_eq!(again, history, "idempotent");

    // A later own observation is corrected when it is recorded; an absolute
    // reset is the provider's clock and stays.
    let absolute = mine(
        31.0,
        NOW + 12 * MINUTE_MS,
        NOW + 4 * HOUR_MS,
        ResetBasis::Absolute,
    );
    store
        .record_observation(&org, &absolute, None, NOW + 12 * MINUTE_MS)
        .await
        .expect("record");
    let now_latest = latest_work_a(&store, &org).await;
    assert_eq!(now_latest.observation_id, absolute.values.observation_id);
    assert_eq!(now_latest.observed_at_ms, NOW + 2 * MINUTE_MS);
    assert_eq!(now_latest.reset_at_ms, Some(NOW + 4 * HOUR_MS));

    // A newer pulled row without a history row takes the latest row only.
    // (This device's clock reads ten minutes fast: its "now" is corrected
    // by the skew before the future test.)
    let mut refreshed = pulled.clone();
    refreshed.observed_at_ms = NOW + 3 * MINUTE_MS;
    refreshed.observation_id = ObservationId::generate(NOW + 3 * MINUTE_MS);
    let outcome = store
        .record_pulled_window(&org, &refreshed, None, NOW + 13 * MINUTE_MS)
        .await
        .expect("pull");
    assert!(matches!(
        outcome,
        ah_local_db::RecordOutcome::Recorded {
            appended_local_seq: None,
            ..
        }
    ));
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        refreshed.observation_id
    );
    assert_eq!(
        store
            .record_pulled_window(&org, &refreshed, None, NOW + 13 * MINUTE_MS)
            .await
            .expect("again"),
        ah_local_db::RecordOutcome::AlreadyRecorded
    );
    // A re-merge keeps the other device's row without a history row.
    store
        .apply_acknowledged_skew(&org, own, 1, SKEW - 1_000, NOW + 13 * MINUTE_MS)
        .await
        .expect("re-merge");
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        refreshed.observation_id
    );
    assert_eq!(store.own_clock_skew_ms(&org).await.expect("skew"), SKEW);

    // Pending uploads after the acknowledged sequence.
    let pending = store.pending_uploads(&org, own, 1, 500).await.expect("pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].observation.values.observation_id,
        absolute.values.observation_id
    );

    // Device binding.
    let bound = store.bind_device_client(&org, own, "workstation-a", NOW).await.expect("bind");
    assert_eq!(bound, ah_local_db::DeviceClientBinding::Bound);
    assert_eq!(
        store.bind_device_client(&org, own, "workstation-a", NOW).await.expect("bind"),
        ah_local_db::DeviceClientBinding::Bound
    );
    assert_eq!(
        store.bind_device_client(&org, own, "workstation-b", NOW).await.expect("bind"),
        ah_local_db::DeviceClientBinding::BoundElsewhere("workstation-a".to_string())
    );
    // AL16 review: a client binds one device id (migration 20261025000400).
    let second = "a16000000000000000000000000000d9";
    assert_eq!(
        store
            .bind_device_client(&org, second, "workstation-a", NOW)
            .await
            .expect("bind"),
        ah_local_db::DeviceClientBinding::ClientBoundToAnotherDevice(own.to_string())
    );
    assert_eq!(
        store.device_ingest_progress(&org, second).await.expect("read"),
        None,
        "nothing is bound for the refused id"
    );
    assert_eq!(
        store
            .bind_device_client(&org, second, "workstation-b", NOW)
            .await
            .expect("bind"),
        ah_local_db::DeviceClientBinding::Bound,
        "another client binds its own device"
    );
    // The rule is per organization.
    let other_org = fresh("org-al16-other");
    assert_eq!(
        store
            .bind_device_client(&other_org, second, "workstation-a", NOW)
            .await
            .expect("bind"),
        ah_local_db::DeviceClientBinding::Bound
    );
    let progress = store.device_ingest_progress(&org, own).await.expect("read").expect("row");
    assert_eq!(progress.last_seen_at_ms, None, "the binding is not a batch");
    log.record("device-side skew, pulled rows and the device binding");
}

#[tokio::test]
async fn test_device_sync_skew_pull_and_binding_on_both_backends() {
    let mut log = TestLog::new("account-limits-device-sync");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_device_sync(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_device_sync(&mut log, &postgres).await;
}

/// Milestone AL16 review: the server's check of a batch whose numbers a lost
/// database reuses, and the device's renumbering, on one backend.
async fn exercise_local_seq_conflict(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al16-seq");
    let device = "a16000000000000000000000000000f3";
    let reading = |used: f64, observed: i64| {
        let mut reading = observation(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(used),
            Some(NOW + 3 * HOUR_MS),
            observed,
        );
        reading.values.device_id = device.to_string();
        reading
    };
    // The server: the device's first life, numbers 1 and 2.
    let first = [reading(10.0, NOW - 3_000), reading(20.0, NOW - 2_000)];
    let batch: Vec<_> = first.iter().cloned().zip([Some(1), Some(2)]).collect();
    let progress = ah_local_db::DeviceIngestProgress {
        device_id: device.to_string(),
        last_ingested_local_seq: 2,
        clock_skew_ms: 0,
        last_seen_at_ms: Some(NOW),
    };
    store
        .record_batch(&org, &batch, Some(&progress), NOW)
        .await
        .expect("store the batch");
    let ids = |observations: &[WindowObservation]| -> Vec<String> {
        observations
            .iter()
            .map(|observation| observation.values.observation_id.as_str().to_string())
            .collect()
    };
    let first_ids = ids(&first);
    // A replay is no conflict, nor a number the server has not used.
    assert_eq!(
        store
            .local_seq_conflict(&org, device, &[(1, &first_ids[0]), (2, &first_ids[1])])
            .await
            .expect("check"),
        None
    );
    assert_eq!(
        store.local_seq_conflict(&org, device, &[(3, "unused")]).await.expect("check"),
        None
    );
    // A new observation under number 2: the server's highest is 2.
    let reborn = reading(30.0, NOW - 1_000);
    let reborn_id = reborn.values.observation_id.as_str().to_string();
    assert_eq!(
        store
            .local_seq_conflict(&org, device, &[(2, &reborn_id), (3, "another")])
            .await
            .expect("check"),
        Some(2)
    );
    // Another device's numbers are its own.
    assert_eq!(
        store
            .local_seq_conflict(&org, "a16000000000000000000000000000f4", &[(1, &reborn_id)])
            .await
            .expect("check"),
        None
    );

    // The device: its new database numbered 1 and 2, the first acknowledged
    // by nobody; the server says it holds up to 5.
    let device_org = fresh("org-al16-seq-device");
    let second = [reading(40.0, NOW - 500), reading(50.0, NOW - 400)];
    for observation in &second {
        store
            .record_observation(&device_org, observation, None, NOW)
            .await
            .expect("record");
    }
    let numbers = |rows: Vec<ah_local_db::LimitObservationRow>| -> Vec<(i64, String)> {
        let mut numbers: Vec<_> = rows
            .into_iter()
            .map(|row| {
                (
                    row.local_seq,
                    row.observation.values.observation_id.as_str().to_string(),
                )
            })
            .collect();
        numbers.sort();
        numbers
    };
    let own = || async {
        numbers(
            store
                .history(
                    &device_org,
                    window_key("claude:work-a", WindowKind::Rolling5h),
                    None,
                    100,
                )
                .await
                .expect("history"),
        )
    };
    let second_ids = ids(&second);
    assert_eq!(
        own().await,
        vec![(1, second_ids[0].clone()), (2, second_ids[1].clone())]
    );
    let moved = store
        .renumber_own_observations(&device_org, device, 0, 5)
        .await
        .expect("renumber");
    assert_eq!(moved, 2);
    let renumbered = own().await;
    assert!(
        renumbered.iter().all(|(seq, _)| *seq > 5),
        "above the server's: {renumbered:?}"
    );
    assert_eq!(
        renumbered.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>(),
        second_ids,
        "in order"
    );
    // The next observation is numbered after them; acknowledged rows stay.
    let third = reading(60.0, NOW - 300);
    store.record_observation(&device_org, &third, None, NOW).await.expect("record");
    let after = own().await;
    assert_eq!(after.len(), 3);
    assert!(after[2].0 > renumbered[1].0);
    let acknowledged = after[2].0;
    assert_eq!(
        store
            .renumber_own_observations(&device_org, device, acknowledged, 100)
            .await
            .expect("renumber nothing"),
        0,
        "nothing above the acknowledged number"
    );
    assert_eq!(own().await, after);
    log.record("local_seq conflicts and the device's renumbering");
}

/// Milestone AL16 review: a repeated reading of this device that only
/// refreshed its latest row is what the sync worker sends as `refreshed`, and
/// a re-merge after an acknowledgement keeps it rather than falling back to
/// the older reading it repeats, unless it lies in the future of the
/// corrected clock.
async fn exercise_own_refreshed_rows(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al16-refreshed");
    let own = "a16000000000000000000000000000e5";
    let reading = |observed: i64| {
        let mut reading = observation(
            "claude:work-a",
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(42.0),
            Some(NOW + 3 * HOUR_MS),
            observed,
        );
        reading.values.device_id = own.to_string();
        reading
    };
    let first = reading(NOW - 5 * MINUTE_MS);
    store.record_observation(&org, &first, None, NOW).await.expect("record");
    assert!(
        store.own_refreshed_windows(&org, own).await.expect("read").is_empty(),
        "an appended reading is pushed as history"
    );
    let repeated = reading(NOW - 3 * MINUTE_MS);
    store.record_observation(&org, &repeated, None, NOW).await.expect("record");
    let refreshed = store.own_refreshed_windows(&org, own).await.expect("read");
    assert_eq!(refreshed.len(), 1);
    assert_eq!(
        refreshed[0].row.values.observation_id,
        repeated.values.observation_id
    );
    assert_eq!(
        refreshed[0].local_seq,
        Some(1),
        "the number of the reading it repeats"
    );
    assert!(
        store
            .own_refreshed_windows(&org, "a16000000000000000000000000000e6")
            .await
            .expect("read")
            .is_empty(),
        "only this device's rows"
    );

    // The first reading's batch is acknowledged: the re-merge keeps the
    // repeated reading.
    store
        .apply_acknowledged_skew(&org, own, 1, 0, NOW)
        .await
        .expect("apply the skew");
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        repeated.values.observation_id
    );
    // One in the future of the corrected clock gives way.
    let ahead = reading(NOW + 2 * MINUTE_MS);
    store
        .record_observation(&org, &ahead, None, NOW + 2 * MINUTE_MS)
        .await
        .expect("record");
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        ahead.values.observation_id
    );
    store
        .apply_acknowledged_skew(&org, own, 1, 0, NOW)
        .await
        .expect("apply the skew");
    assert_eq!(
        latest_work_a(&store, &org).await.observation_id,
        first.values.observation_id,
        "a future refreshed row is no candidate; history's newest is"
    );
    log.record("own refreshed rows and the re-merge");
}

#[tokio::test]
async fn test_own_refreshed_rows_on_both_backends() {
    let mut log = TestLog::new("account-limits-own-refreshed");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_own_refreshed_rows(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_own_refreshed_rows(&mut log, &postgres).await;
}

#[tokio::test]
async fn test_local_seq_conflict_and_renumbering_on_both_backends() {
    let mut log = TestLog::new("account-limits-local-seq-conflict");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_local_seq_conflict(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_local_seq_conflict(&mut log, &postgres).await;
}

/// Milestone AL13: the browser collector's shared throttle accessor works on
/// a daemon database where the chat-history store was never opened. Since
/// FSA12 the migrations create the cursor table
/// (`20261117000100_chat_history_sync_state_tenancy`), empty; the test then
/// drops it, as on a pool the migrations never ran on. The read finds no
/// table and no window; an extension creates the table and the row; a later
/// `EncryptedChatHistoryStore` open succeeds over it, and the backfill's own
/// read (`get_backfill_sweep_state`) returns the extended window with the
/// sweep columns untouched. A shorter extension never shortens a window, and
/// a later one moves it.
#[tokio::test]
async fn test_browser_profile_throttle_works_before_chat_history_is_opened() {
    use ah_local_db::chat_history::{BrowserProfileThrottle, EncryptedChatHistoryStore};
    use chrono::{TimeZone as _, Utc};

    let mut log = TestLog::new("account-limits-profile-throttle");
    let dir = tempfile::tempdir().expect("tempdir");
    let db = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let table_count = || async {
        sqlx::query(
            "SELECT COUNT(*) AS n FROM sqlite_master \
             WHERE type = 'table' AND name = 'chat_backfill_cursors'",
        )
        .fetch_one(db.pool())
        .await
        .expect("sqlite_master")
        .try_get::<i64, _>("n")
        .expect("count")
    };
    let row_count = || async {
        sqlx::query("SELECT COUNT(*) AS n FROM chat_backfill_cursors")
            .fetch_one(db.pool())
            .await
            .expect("count cursors")
            .try_get::<i64, _>("n")
            .expect("count")
    };
    assert_eq!(
        table_count().await,
        1,
        "a fresh daemon database has the cursor table from its migrations"
    );
    assert_eq!(row_count().await, 0, "and no cursor row");

    // A store opened over a pool the migrations never ran on has no cursor
    // table (the accessor still creates it there); drop the migrated one so
    // the absent-table path stays covered.
    sqlx::query("DROP TABLE chat_backfill_cursors")
        .execute(db.pool())
        .await
        .expect("drop the migrated cursor table");
    assert_eq!(table_count().await, 0, "the cursor table is absent");

    let throttle = BrowserProfileThrottle::new(db.pool());
    assert_eq!(
        throttle.throttled_until("cursor", "work-a-profile").await.expect("read"),
        None,
        "no table: no throttle"
    );
    assert_eq!(table_count().await, 0, "a read creates nothing");

    let until = Utc.with_ymd_and_hms(2026, 10, 24, 9, 30, 0).single().expect("time");
    let stored = throttle.extend("cursor", "work-a-profile", until).await.expect("extend");
    assert_eq!(stored, until);
    assert_eq!(table_count().await, 1, "the extension created the table");
    assert_eq!(row_count().await, 1, "and the row");
    assert_eq!(
        throttle.throttled_until("cursor", "work-a-profile").await.expect("read"),
        Some(until)
    );
    // A shorter window never shortens the stored one.
    let earlier = until - chrono::Duration::minutes(10);
    assert_eq!(
        throttle.extend("cursor", "work-a-profile", earlier).await.expect("extend"),
        until
    );
    log.record("the extension created the table and the row");

    // The chat-history store opens over the table the accessor made.
    let store = EncryptedChatHistoryStore::open_with_master_key(
        db.pool().clone(),
        ah_local_db::chat_history::SymmetricKey::generate(),
    )
    .await
    .expect("the chat-history store opens over the accessor's table");
    let state = store.get_backfill_sweep_state("cursor", "work-a-profile").await.expect("state");
    assert_eq!(
        state.throttled_until.as_deref(),
        Some("2026-10-24T09:30:00Z")
    );
    assert_eq!(state.last_outcome, None);
    assert_eq!(state.deferred_count, 0);

    // A later window moves it, and the sweep columns a backfill wrote stay.
    store
        .record_backfill_sweep_outcome(
            "cursor",
            "work-a-profile",
            &ah_local_db::chat_history::BackfillSweepState {
                throttled_until: Some("2026-10-24T09:30:00Z".to_string()),
                last_outcome: Some("throttled".to_string()),
                deferred_count: 7,
            },
        )
        .await
        .expect("a sweep outcome");
    let later = until + chrono::Duration::hours(1);
    assert_eq!(
        throttle.extend("cursor", "work-a-profile", later).await.expect("extend"),
        later
    );
    let state = store.get_backfill_sweep_state("cursor", "work-a-profile").await.expect("state");
    assert_eq!(
        state.throttled_until.as_deref(),
        Some("2026-10-24T10:30:00Z")
    );
    assert_eq!(state.last_outcome.as_deref(), Some("throttled"));
    assert_eq!(state.deferred_count, 7);
    log.record("the store reads the window and keeps its sweep columns");
}

// ---------------------------------------------------------------------------
// History retention tiers (milestone AL18)
// ---------------------------------------------------------------------------

const DAY_MS: i64 = 24 * HOUR_MS;

/// `(observed_at_ms, observation_id, local_seq)` of every history row of one
/// window of `org`, oldest first.
async fn window_history(
    db: &Database,
    org: &str,
    account_id: &str,
    kind: WindowKind,
) -> Vec<(i64, String, i64)> {
    let sql = ah_local_db::dialect::portable(
        db.pool(),
        "SELECT observed_at_ms, observation_id, local_seq FROM account_limit_observations \
         WHERE org_id = ? AND account_id = ? AND window_kind = ? AND scope = '' \
         ORDER BY observed_at_ms, observation_id",
    )
    .await
    .expect("portable");
    sqlx::query(&sql)
        .bind(org)
        .bind(account_id)
        .bind(kind.as_str())
        .fetch_all(db.pool())
        .await
        .expect("read the history")
        .iter()
        .map(|row| {
            (
                row.try_get::<i64, _>("observed_at_ms").expect("observed_at_ms"),
                row.try_get::<String, _>("observation_id").expect("observation_id"),
                row.try_get::<i64, _>("local_seq").expect("local_seq"),
            )
        })
        .collect()
}

/// The rows the spec's tiers keep of one window's observation times at `now`,
/// computed independently of the store's SQL: every row younger than 48 h,
/// the last of each UTC hour younger than 30 d, the last of each UTC day
/// younger than 180 d, and the window's newest row (it set the latest row,
/// and here it is also its device's highest `local_seq`).
fn tier_survivors(times: &[i64], now: i64) -> std::collections::BTreeSet<i64> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut last_of_hour: BTreeMap<i64, i64> = BTreeMap::new();
    let mut last_of_day: BTreeMap<i64, i64> = BTreeMap::new();
    for &t in times {
        let hour = last_of_hour.entry(t.div_euclid(HOUR_MS)).or_insert(t);
        *hour = (*hour).max(t);
        let day = last_of_day.entry(t.div_euclid(DAY_MS)).or_insert(t);
        *day = (*day).max(t);
    }
    let newest = times.iter().copied().max();
    let mut kept = BTreeSet::new();
    for &t in times {
        let age = now - t;
        let keep = age < 48 * HOUR_MS
            || (age < 30 * DAY_MS && last_of_hour[&t.div_euclid(HOUR_MS)] == t)
            || (age < 180 * DAY_MS && last_of_day[&t.div_euclid(DAY_MS)] == t)
            || Some(t) == newest;
        if keep {
            kept.insert(t);
        }
    }
    kept
}

/// Record `readings` of `org` through the real store, in batches of 500
/// (each one transaction), numbered by the store.
async fn record_all(store: &AccountLimitStore<'_>, org: &str, readings: Vec<WindowObservation>) {
    let readings: Vec<(WindowObservation, Option<i64>)> =
        readings.into_iter().map(|reading| (reading, None)).collect();
    for chunk in readings.chunks(500) {
        store.record_batch(org, chunk, None, NOW).await.expect("record a batch");
    }
}

/// Milestone AL18, on one backend: a generated 200-day history of one window
/// at one row per 10 minutes keeps exactly the tiered rows; a second window of
/// the same account, whose rows share a day with the first's, keeps the last
/// row of that day of its own (the tiers are per window); a second pass
/// deletes nothing.
async fn exercise_tiered_prune(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al18-tiers");
    let account = "claude:work-a";
    let step = 10 * MINUTE_MS;
    let rows_per_day = DAY_MS / step;

    // The second window first, so the weekly window's newest row is the
    // device's highest `local_seq`. Its two rows 100 days ago share a UTC day
    // with weekly rows observed later that day; its third row is recent and
    // takes the latest row.
    let day = (NOW - 100 * DAY_MS).div_euclid(DAY_MS) * DAY_MS;
    let five_hour_times = [
        day + 3 * HOUR_MS + 5 * MINUTE_MS,
        day + 4 * HOUR_MS + 5 * MINUTE_MS,
        NOW - HOUR_MS,
    ];
    let five_hour: Vec<WindowObservation> = five_hour_times
        .iter()
        .enumerate()
        .map(|(i, &at)| {
            observation(
                account,
                WindowKind::Rolling5h,
                WindowStatus::Ok,
                Some(10.0 + i as f64),
                None,
                at,
            )
        })
        .collect();
    record_all(&store, &org, five_hour).await;

    let weekly_times: Vec<i64> =
        (0..200 * rows_per_day).map(|i| NOW - 200 * DAY_MS + (i + 1) * step).collect();
    // All but the newest row are written in bulk, numbered after the 5-hour
    // rows, as the store would number them (28,800 rows through the store
    // take minutes on a loaded PostgreSQL). The newest goes through the store,
    // so it sets the window's latest row and takes the next number.
    let (newest, bulk) = weekly_times.split_last().expect("rows");
    bulk_insert_history(db, &org, account, WindowKind::Weekly, bulk, 4).await;
    let newest = observation(
        account,
        WindowKind::Weekly,
        WindowStatus::Ok,
        Some(99.0),
        None,
        *newest,
    );
    record_all(&store, &org, vec![newest]).await;
    let before = window_history(db, &org, account, WindowKind::Weekly).await;
    assert_eq!(
        before.len(),
        weekly_times.len(),
        "every generated row is in history"
    );
    log.record(format!("generated {} weekly rows", before.len()));

    let report = store.prune_history_of(&org, NOW, None).await.expect("prune");
    let after: Vec<i64> = window_history(db, &org, account, WindowKind::Weekly)
        .await
        .iter()
        .map(|row| row.0)
        .collect();
    let expected = tier_survivors(&weekly_times, NOW);
    let kept: std::collections::BTreeSet<i64> = after.iter().copied().collect();
    let ages = |set: Vec<&i64>| -> Vec<String> {
        set.into_iter()
            .take(10)
            .map(|t| format!("{}min", (NOW - t) / MINUTE_MS))
            .collect()
    };
    assert!(
        kept == expected,
        "the weekly window keeps exactly the tiered rows ({:?}); kept but not expected (age): {:?}; \
         expected but pruned (age): {:?}",
        db.backend(),
        ages(kept.difference(&expected).collect()),
        ages(expected.difference(&kept).collect()),
    );
    assert_eq!(after.len(), expected.len(), "no row is kept twice");
    // The shape of the tiers, so the generator itself is checked: 48 h at six
    // rows an hour, the 28 days after it at one row an hour, and the 150 days
    // after those at one a day (a bucket straddling a boundary is counted
    // once).
    let full = after.iter().filter(|&&t| NOW - t < 48 * HOUR_MS).count();
    let hourly = after
        .iter()
        .filter(|&&t| (48 * HOUR_MS..30 * DAY_MS).contains(&(NOW - t)))
        .count();
    let daily = after
        .iter()
        .filter(|&&t| (30 * DAY_MS..180 * DAY_MS).contains(&(NOW - t)))
        .count();
    assert_eq!(full, 288, "every row of the last 48 h");
    assert!(
        (671..=673).contains(&hourly),
        "one row per hour to 30 d: {hourly}"
    );
    assert!(
        (149..=151).contains(&daily),
        "one row per day to 180 d: {daily}"
    );
    assert!(
        after.iter().all(|&t| NOW - t < 180 * DAY_MS),
        "nothing older than 180 d"
    );
    for pair in after.windows(2) {
        let (older, newer) = (pair[0], pair[1]);
        if NOW - newer >= 30 * DAY_MS {
            assert_ne!(
                older.div_euclid(DAY_MS),
                newer.div_euclid(DAY_MS),
                "one row per day"
            );
        } else if NOW - newer >= 48 * HOUR_MS {
            assert_ne!(
                older.div_euclid(HOUR_MS),
                newer.div_euclid(HOUR_MS),
                "one row per hour"
            );
        }
    }

    let five_hour_after: Vec<i64> = window_history(db, &org, account, WindowKind::Rolling5h)
        .await
        .iter()
        .map(|row| row.0)
        .collect();
    assert_eq!(
        five_hour_after,
        [five_hour_times[1], five_hour_times[2]],
        "the 5-hour window keeps the last row of its own day, beside the weekly window's"
    );
    assert_eq!(
        report.deleted as usize,
        weekly_times.len() + five_hour_times.len() - after.len() - five_hour_after.len(),
        "the report counts the deleted rows"
    );
    let latest = store.latest_windows(&org, Some(account)).await.expect("latest");
    assert_eq!(latest.len(), 2, "pruning leaves every latest row");
    assert_eq!(
        store.next_local_seq(&org, "dev-workstation-a").await.expect("next"),
        i64::try_from(weekly_times.len() + five_hour_times.len()).expect("fits") + 1,
        "the device's numbering continues after its highest number"
    );
    let again = store.prune_history_of(&org, NOW, None).await.expect("prune again");
    assert_eq!(again.deleted, 0, "a second pass deletes nothing");
    log.record(format!(
        "kept {} weekly rows ({full} full, {hourly} hourly, {daily} daily)",
        after.len()
    ));
}

/// Milestone AL18: `prune_history` keeps exactly the tiered rows, on SQLite
/// and PostgreSQL.
#[tokio::test]
async fn test_prune_history_keeps_tiered_rows() {
    let mut log = TestLog::new("account-limits-prune-tiers");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_tiered_prune(&mut log, &sqlite).await;
    log.record("sqlite passed");
    let postgres = open_postgres().await;
    exercise_tiered_prune(&mut log, &postgres).await;
    log.record("postgres passed");
}

/// Milestone AL18, on one backend: pruning never drops a row the
/// synchronization or merge rules still need, whatever its age.
///
/// * This device's own rows no server has acknowledged: all of them while
///   it synchronizes without a cursor, then those after the lowest
///   acknowledgement of its cursors.
/// * The row a window's latest row was set from.
/// * A device's highest `local_seq`, so its numbering never repeats.
async fn exercise_prune_holds(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al18-holds");
    let own = "dev-own-a";
    let other = "dev-other-b";
    let quiet = "dev-quiet-c";
    let at_device = |mut reading: WindowObservation, device: &str| {
        reading.values.device_id = device.into();
        reading
    };
    let weekly = |used: f64, at: i64| {
        observation(
            "claude:work-a",
            WindowKind::Weekly,
            WindowStatus::Ok,
            Some(used),
            None,
            at,
        )
    };
    // Six own rows of one day 100 days ago (seq 1..6; only the sixth is the
    // last of its day), an own row 190 days old no server has acknowledged
    // (seq 7: past the daily tier, so no hold keeps it), and a recent own
    // row (seq 8) that takes the latest row.
    let day = (NOW - 100 * DAY_MS).div_euclid(DAY_MS) * DAY_MS;
    let mut own_rows: Vec<WindowObservation> = (0..6)
        .map(|i| {
            at_device(
                weekly(f64::from(i), day + HOUR_MS + i64::from(i) * 10 * MINUTE_MS),
                own,
            )
        })
        .collect();
    let own_ancient = at_device(weekly(40.0, NOW - 190 * DAY_MS), own);
    let own_ancient_id = own_ancient.values.observation_id.as_str().to_string();
    own_rows.push(own_ancient);
    own_rows.push(at_device(weekly(50.0, NOW - HOUR_MS), own));
    record_all(&store, &org, own_rows).await;
    // Another device: the only row of a credits window (no share), 200 days
    // old (it is that window's latest row), then an older-than-180-days row
    // of a 5-hour window and that window's recent row (its highest number),
    // both with a share: the NULL share bound first on the batch's
    // connection is what issue
    // 2026-10-26-a-null-used-percent-before-a-number-is-refused-on-postgresql
    // was about.
    let credits_only = observation(
        "claude:work-b",
        WindowKind::Credits,
        WindowStatus::Ok,
        None,
        None,
        NOW - 200 * DAY_MS,
    );
    let stale = observation(
        "claude:work-b",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(5.0),
        None,
        NOW - 199 * DAY_MS,
    );
    let recent = observation(
        "claude:work-b",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(6.0),
        None,
        NOW - 2 * HOUR_MS,
    );
    record_all(
        &store,
        &org,
        vec![
            at_device(credits_only, other),
            at_device(stale, other),
            at_device(recent, other),
        ],
    )
    .await;
    // A device whose only row is 200 days old in a window another device's
    // newer row leads: its highest (and only) number.
    let quiet_row = at_device(weekly(7.0, NOW - 200 * DAY_MS), quiet);
    let quiet_id = quiet_row.values.observation_id.as_str().to_string();
    record_all(&store, &org, vec![quiet_row]).await;

    let cursor = |server: &str, acked: i64| ah_local_db::SyncCursorRow {
        server_id: server.into(),
        last_acked_local_seq: acked,
        last_pulled_cursor: None,
        clock_skew_ms: 0,
        last_contact_at_ms: Some(NOW),
    };
    // An enrollment's gateway has acknowledged everything but the newest
    // row, but the configured `sync-server` has no cursor yet: it is owed
    // every own row (the AL18 review: the lowest existing cursor alone
    // would have let rows 1-5 go).
    store
        .write_sync_cursor(&org, &cursor("executor:enroll-a", 7), NOW)
        .await
        .expect("write the gateway's cursor");
    let syncing = ah_local_db::UnsyncedHold {
        own_device_id: own,
        sync_server_id: Some("server-a"),
    };
    let deleted = store.prune_history_of(&org, NOW, Some(syncing)).await.expect("prune");
    let weekly_rows = window_history(db, &org, "claude:work-a", WindowKind::Weekly).await;
    let own_old: Vec<i64> = weekly_rows
        .iter()
        .filter(|row| row.0 >= day && row.0 < day + DAY_MS)
        .map(|row| row.2)
        .collect();
    assert_eq!(
        own_old,
        [1, 2, 3, 4, 5, 6],
        "no own row is pruned before the sync-server's first acknowledgement"
    );
    assert!(
        weekly_rows.iter().all(|row| row.1 != own_ancient_id),
        "an unacknowledged own row past the daily tier is not held"
    );
    log.record(format!(
        "syncing without a cursor: deleted {}",
        deleted.deleted
    ));

    // Two servers besides the gateway: the lowest acknowledgement decides.
    for (server, acked) in [("server-a", 5), ("server-b", 3)] {
        store
            .write_sync_cursor(&org, &cursor(server, acked), NOW)
            .await
            .expect("write a cursor");
    }
    let hold = ah_local_db::UnsyncedHold {
        own_device_id: own,
        sync_server_id: Some("server-a"),
    };
    store.prune_history_of(&org, NOW, Some(hold)).await.expect("prune");
    let weekly_rows = window_history(db, &org, "claude:work-a", WindowKind::Weekly).await;
    let own_old: Vec<i64> = weekly_rows
        .iter()
        .filter(|row| row.0 >= day && row.0 < day + DAY_MS)
        .map(|row| row.2)
        .collect();
    assert_eq!(
        own_old,
        [4, 5, 6],
        "rows after the lowest acknowledgement (3) are held"
    );
    // With no `sync-server` configured (an executor that only reports to its
    // enrollments), the cursors still rule.
    let enrolled_only = ah_local_db::UnsyncedHold {
        own_device_id: own,
        sync_server_id: None,
    };
    store.prune_history_of(&org, NOW, Some(enrolled_only)).await.expect("prune");
    let weekly_rows = window_history(db, &org, "claude:work-a", WindowKind::Weekly).await;
    assert_eq!(
        weekly_rows
            .iter()
            .filter(|row| row.0 >= day && row.0 < day + DAY_MS)
            .map(|row| row.2)
            .collect::<Vec<_>>(),
        [4, 5, 6],
        "the cursors hold without a sync-server too"
    );

    store
        .write_sync_cursor(
            &org,
            &ah_local_db::SyncCursorRow {
                server_id: "server-b".into(),
                last_acked_local_seq: 7,
                last_pulled_cursor: None,
                clock_skew_ms: 0,
                last_contact_at_ms: Some(NOW),
            },
            NOW,
        )
        .await
        .expect("advance a cursor");
    store.prune_history_of(&org, NOW, Some(hold)).await.expect("prune");
    let weekly_rows = window_history(db, &org, "claude:work-a", WindowKind::Weekly).await;
    let own_old: Vec<i64> = weekly_rows
        .iter()
        .filter(|row| row.0 >= day && row.0 < day + DAY_MS)
        .map(|row| row.2)
        .collect();
    assert_eq!(
        own_old,
        [6],
        "acknowledged rows are pruned to the tier (the last of the day)"
    );

    // The other devices' rows, which no hold covers.
    let credits_rows = window_history(db, &org, "claude:work-b", WindowKind::Credits).await;
    assert_eq!(
        credits_rows.len(),
        1,
        "the row a latest row was set from is kept at 200 days"
    );
    let latest = store.latest_windows(&org, Some("claude:work-b")).await.expect("latest");
    assert!(
        latest.iter().any(|row| row.values.observation_id.as_str() == credits_rows[0].1),
        "and it is still the window's latest row"
    );
    let five_hour = window_history(db, &org, "claude:work-b", WindowKind::Rolling5h).await;
    assert_eq!(
        five_hour.iter().map(|row| row.0).collect::<Vec<_>>(),
        [NOW - 2 * HOUR_MS],
        "an older-than-180-days row nothing needs is pruned"
    );
    assert!(
        weekly_rows.iter().any(|row| row.1 == quiet_id),
        "a device's highest number is kept at 200 days"
    );
    assert_eq!(
        store.next_local_seq(&org, quiet).await.expect("next"),
        2,
        "so the device's next number is not handed out again"
    );
    log.record("holds kept");
}

/// Milestone AL18: pruning keeps unacknowledged own rows, the rows latest rows
/// were set from and each device's highest number, on SQLite and PostgreSQL.
#[tokio::test]
async fn test_prune_history_never_drops_unacknowledged_or_merge_rows_on_both_backends() {
    let mut log = TestLog::new("account-limits-prune-holds");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_prune_holds(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_prune_holds(&mut log, &postgres).await;
}

/// Insert history rows of one window of `org` at `times` directly, in one
/// transaction, numbered from `first_seq` on the fixture device, each with a
/// share that differs from its neighbours' (so the store would have kept
/// every one): the generator of the AL18 retention test, whose subject is the
/// pruning, not the recording. The statements hold only numbers and fixed
/// identifiers, so they are built as text.
async fn bulk_insert_history(
    db: &Database,
    org: &str,
    account_id: &str,
    kind: WindowKind,
    times: &[i64],
    first_seq: i64,
) {
    let mut tx = db.pool().begin().await.expect("begin");
    for (chunk_index, chunk) in times.chunks(200).enumerate() {
        let values: Vec<String> = chunk
            .iter()
            .enumerate()
            .map(|(i, &at)| {
                let index = chunk_index * 200 + i;
                let seq = first_seq + i64::try_from(index).expect("fits");
                format!(
                    "('{org}', '{account_id}', 'claude', '{provider}', '{kind}', '', \
                     'Current session', {used}.0, NULL, NULL, NULL, 'ok', NULL, 18000, {at}, \
                     '{source}', 'anthropic-ratelimit-unified', 'dev-workstation-a', '{id}', \
                     {at}, 'absolute', {seq}, {NOW}, 0)",
                    provider = LimitProvider::Anthropic.as_str(),
                    kind = kind.as_str(),
                    used = index % 97,
                    source = LimitSource::ProxyHeader.as_str(),
                    id = ObservationId::generate(at).as_str(),
                )
            })
            .collect();
        let sql = format!(
            "INSERT INTO account_limit_observations (org_id, account_id, agent, \
               limit_provider, window_kind, scope, label, used_percent, used, limit_value, \
               unit, status, reset_at_ms, window_seconds, observed_at_ms, source, \
               source_detail, device_id, observation_id, observed_at_raw_ms, reset_basis, \
               local_seq, received_at_ms, future_skew) VALUES {}",
            values.join(", ")
        );
        sqlx::query(&sql).execute(&mut *tx).await.expect("insert generated history");
    }
    tx.commit().await.expect("commit");
}

/// One window observation of `kind` at `at` whose share, count and limit are
/// all `numbers` (`None`: a reading with none of them, such as a credits
/// balance before its first count).
fn numbered_observation(kind: WindowKind, numbers: Option<f64>, at: i64) -> WindowObservation {
    let mut reading = observation("claude:work-a", kind, WindowStatus::Ok, numbers, None, at);
    reading.values.used = numbers;
    reading.values.limit_value = numbers.map(|value| value * 10.0);
    reading.values.unit = numbers.map(|_| "credits".to_string());
    reading
}

/// The AL18 review, issue
/// `issues/2026-10-26-a-null-used-percent-before-a-number-is-refused-on-postgresql.org`:
/// on one connection, an observation whose share, count and limit are NULL,
/// then observations with numbers (a history insert, a latest-row insert and
/// a latest-row replacement each binding the three columns after a NULL bind
/// of the same statement) are all stored, on SQLite and on PostgreSQL. The
/// pool has one connection, so every statement is prepared on the connection
/// that saw the NULLs first; before the fix sqlx bound those NULLs as
/// `float4` and PostgreSQL refused the later numbers (`22P03`).
#[tokio::test]
async fn test_a_null_number_before_a_number_is_stored_on_both_backends() {
    let mut log = TestLog::new("account-limits-null-number-first");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 1,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let postgres = Database::open_postgres(&postgres_url(), &config)
        .await
        .expect("postgres opens and migrates");
    for db in [&sqlite, &postgres] {
        let store = AccountLimitStore::new(db.pool());
        let org = fresh("org-al18-null-first");
        // A NULL-number reading first, alone: it prepares the history insert
        // and the latest-row insert with NULL binds.
        let first = numbered_observation(WindowKind::Credits, None, NOW - 3 * MINUTE_MS);
        store
            .record_batch(&org, &[(first, None)], None, NOW)
            .await
            .unwrap_or_else(|error| panic!("{:?}: the NULL reading: {error}", db.backend()));
        // Then, in one batch: the same window with numbers (a history insert
        // and a latest-row replacement), and another window's first reading
        // with numbers (a latest-row insert).
        let replace = numbered_observation(WindowKind::Credits, Some(4.5), NOW - 2 * MINUTE_MS);
        let insert = numbered_observation(WindowKind::Weekly, Some(12.25), NOW - MINUTE_MS);
        store
            .record_batch(&org, &[(replace, None), (insert, None)], None, NOW)
            .await
            .unwrap_or_else(|error| {
                panic!("{:?}: the readings with numbers: {error}", db.backend())
            });
        let latest = store.latest_windows(&org, Some("claude:work-a")).await.expect("latest");
        let numbers = |kind: WindowKind| {
            latest.iter().find(|row| row.values.window_kind == kind).map(|row| {
                (
                    row.values.used_percent,
                    row.values.used,
                    row.values.limit_value,
                )
            })
        };
        assert_eq!(
            numbers(WindowKind::Credits),
            Some((Some(4.5), Some(4.5), Some(45.0))),
            "{:?}: the replaced latest row holds the numbers exactly",
            db.backend()
        );
        assert_eq!(
            numbers(WindowKind::Weekly),
            Some((Some(12.25), Some(12.25), Some(122.5))),
            "{:?}: the inserted latest row holds the numbers exactly",
            db.backend()
        );
        // And a NULL again after the numbers, on the same statements.
        let again = numbered_observation(WindowKind::Weekly, None, NOW);
        store
            .record_batch(&org, &[(again, None)], None, NOW)
            .await
            .unwrap_or_else(|error| panic!("{:?}: a NULL after numbers: {error}", db.backend()));
        log.record(format!("{:?}: stored", db.backend()));
    }
}

/// The AL18 review: paging a window's history backwards through
/// `(observed_at_ms, observation_id)` serves every row exactly once when
/// rows share a millisecond across a page boundary, on SQLite and
/// PostgreSQL. A bound of the millisecond alone (the route's `until_ms`
/// without `before_observation_id`) excludes that whole millisecond, as
/// before.
#[tokio::test]
async fn test_history_pages_never_skip_rows_sharing_a_millisecond_on_both_backends() {
    let mut log = TestLog::new("account-limits-history-paging-ties");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    let postgres = open_postgres().await;
    for db in [&sqlite, &postgres] {
        let store = AccountLimitStore::new(db.pool());
        let org = fresh("org-al18-paging");
        let account = "claude:work-a";
        let tie = NOW - 3 * HOUR_MS;
        // Four rows in one millisecond between an older and a newer row.
        let times = [tie - MINUTE_MS, tie, tie, tie, tie, tie + MINUTE_MS];
        bulk_insert_history(db, &org, account, WindowKind::Weekly, &times, 1).await;
        let all = window_history(db, &org, account, WindowKind::Weekly).await;
        let all_ids: Vec<String> = all.iter().map(|row| row.1.clone()).collect();

        let mut served: Vec<String> = Vec::new();
        let mut until: Option<(i64, String)> = None;
        for _ in 0..times.len() {
            let page = store
                .history_page(
                    &org,
                    window_key(account, WindowKind::Weekly),
                    None,
                    until.as_ref().map(|(at, id)| ah_local_db::HistoryUntil {
                        observed_at_ms: *at,
                        before_observation_id: Some(id.as_str()),
                    }),
                    2,
                )
                .await
                .expect("a page");
            let ids: Vec<String> = page
                .rows
                .iter()
                .map(|row| row.observation.values.observation_id.as_str().to_string())
                .collect();
            served.splice(0..0, ids);
            let Some(first) = page.rows.first() else {
                break;
            };
            until = Some((
                first.observation.values.observed_at_ms,
                first.observation.values.observation_id.as_str().to_string(),
            ));
            if !page.truncated {
                break;
            }
        }
        assert_eq!(
            served,
            all_ids,
            "{:?}: every row once, oldest first, across pages of two",
            db.backend()
        );

        let millisecond_only = store
            .history_page(
                &org,
                window_key(account, WindowKind::Weekly),
                None,
                Some(ah_local_db::HistoryUntil {
                    observed_at_ms: tie,
                    before_observation_id: None,
                }),
                10,
            )
            .await
            .expect("a page");
        assert_eq!(
            millisecond_only
                .rows
                .iter()
                .map(|row| row.observation.values.observed_at_ms)
                .collect::<Vec<_>>(),
            [tie - MINUTE_MS],
            "{:?}: a bound without an id excludes its millisecond",
            db.backend()
        );
        log.record(format!("{:?}: {} rows paged", db.backend(), served.len()));
    }
}

/// The AL29 migration that widens both tables' `limit_provider` with
/// `minimax` (specs/Account-Limits-Dashboard.md, milestone AL29).
const MINIMAX_VERSION: i64 = 20261030000100;

/// Insert one window row and one observation row of `provider` for
/// `account`, returning whether each was accepted.
async fn insert_provider_rows(
    pool: &sqlx::AnyPool,
    account: &'static str,
    provider: &'static str,
    seed: i64,
) -> (bool, bool) {
    let window = sqlx::query(
        "INSERT INTO account_limit_windows (org_id, account_id, agent, limit_provider, \
         window_kind, scope, status, observed_at_ms, source, device_id, observation_id, \
         updated_at_ms) VALUES ('org', $1, 'opencode', $2, 'rolling_5h', '', 'unknown', 1, \
         'provider_api', 'dev-a', $3, 1)",
    )
    .bind(account)
    .bind(provider)
    .bind(ObservationId::generate(seed).as_str().to_string())
    .execute(pool)
    .await;
    let observation = sqlx::query(
        "INSERT INTO account_limit_observations (org_id, observation_id, account_id, agent, \
         limit_provider, window_kind, scope, status, observed_at_ms, observed_at_raw_ms, \
         reset_basis, source, device_id, local_seq, received_at_ms) VALUES ('org', $1, $2, \
         'opencode', $3, 'rolling_5h', '', 'unknown', 1, 1, 'absolute', 'provider_api', 'dev-a', \
         $4, 1)",
    )
    .bind(ObservationId::generate(seed + 1).as_str().to_string())
    .bind(account)
    .bind(provider)
    .bind(seed)
    .execute(pool)
    .await;
    (window.is_ok(), observation.is_ok())
}

/// How many rows of `provider` each table holds.
async fn provider_rows(pool: &sqlx::AnyPool, provider: &str) -> (i64, i64) {
    let mut counts = [0i64; 2];
    for (index, table) in ["account_limit_windows", "account_limit_observations"].iter().enumerate()
    {
        let row = sqlx::query(&format!(
            "SELECT COUNT(*) AS n FROM {table} WHERE limit_provider = $1"
        ))
        .bind(provider)
        .fetch_one(pool)
        .await
        .expect("count rows");
        counts[index] = row.try_get::<i64, _>("n").expect("a count");
    }
    (counts[0], counts[1])
}

async fn exercise_minimax_migration(log: &mut TestLog, pool: &sqlx::AnyPool, backend: Backend) {
    let migrator = match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    };
    apply_below(pool, migrator, MINIMAX_VERSION).await;
    // Negative control: the previous head refuses the spelling; an existing
    // provider's rows are the ones the rebuild must keep.
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m", "minimax", 10).await,
        (false, false),
        "{backend:?}: the AL1 CHECK refuses minimax"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-k", "moonshot", 20).await,
        (true, true),
        "{backend:?}"
    );

    apply_version(pool, migrator, MINIMAX_VERSION, false).await;
    assert_eq!(
        provider_rows(pool, "moonshot").await,
        (1, 1),
        "{backend:?}: every existing row is copied"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m", "minimax", 30).await,
        (true, true),
        "{backend:?}: AL29 accepts minimax"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-x", "not-a-provider", 40).await,
        (false, false),
        "{backend:?}: the widened CHECK still refuses an unknown provider"
    );
    log.record(format!("{backend:?}: minimax accepted after AL29"));

    // Down: MiniMax rows are removed, the others kept, and the AL1 list is back.
    apply_version(pool, migrator, MINIMAX_VERSION, true).await;
    assert_eq!(provider_rows(pool, "minimax").await, (0, 0), "{backend:?}");
    assert_eq!(provider_rows(pool, "moonshot").await, (1, 1), "{backend:?}");
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m", "minimax", 50).await,
        (false, false),
        "{backend:?}: rolled back"
    );
    // And forward again: the down migration left nothing that blocks it.
    apply_version(pool, migrator, MINIMAX_VERSION, false).await;
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m", "minimax", 60).await,
        (true, true),
        "{backend:?}: re-applied"
    );
}

/// AL29: the `limit_provider` CHECK of both tables takes `minimax` after the
/// migration, keeps every existing row through SQLite's table rebuild,
/// still refuses an unknown provider, and rolls back cleanly, on both
/// backends.
#[tokio::test]
async fn test_al29_minimax_migration_widens_the_provider_check_on_both_backends() {
    let mut log = TestLog::new("account-limits-minimax-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("previous-head.db")).await;
    exercise_minimax_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    let postgres = FreshPostgres::create().await;
    exercise_minimax_migration(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}

/// The AL32 migration that widens both tables' `limit_provider` with
/// `kimi-code`, the Kimi Code membership (specs/Account-Limits-Dashboard.md,
/// milestone AL32).
const KIMI_CODE_VERSION: i64 = 20261030000200;

async fn exercise_kimi_code_migration(log: &mut TestLog, pool: &sqlx::AnyPool, backend: Backend) {
    let migrator = match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    };
    apply_below(pool, migrator, KIMI_CODE_VERSION).await;
    // Negative control: the AL29 head refuses the spelling. The two
    // providers whose rows the rebuild must keep are the ones this milestone
    // sits between: MiniMax, added by AL29, and the Kimi API Platform, which
    // `kimi-code` must never be confused with.
    assert_eq!(
        insert_provider_rows(pool, "opencode:kimi", "kimi-code", 110).await,
        (false, false),
        "{backend:?}: the AL29 CHECK refuses kimi-code"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m", "minimax", 120).await,
        (true, true),
        "{backend:?}"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-k", "moonshot", 130).await,
        (true, true),
        "{backend:?}"
    );

    apply_version(pool, migrator, KIMI_CODE_VERSION, false).await;
    for provider in ["minimax", "moonshot"] {
        assert_eq!(
            provider_rows(pool, provider).await,
            (1, 1),
            "{backend:?}: every existing {provider} row is copied"
        );
    }
    assert_eq!(
        insert_provider_rows(pool, "opencode:kimi", "kimi-code", 140).await,
        (true, true),
        "{backend:?}: AL32 accepts kimi-code"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-x", "kimi", 150).await,
        (false, false),
        "{backend:?}: the widened CHECK refuses `kimi`, which is not a stored spelling"
    );
    log.record(format!("{backend:?}: kimi-code accepted after AL32"));

    // Down: Kimi Code rows are removed, the others kept, and the AL29 list
    // is back — including `minimax`, which this rollback must not drop.
    apply_version(pool, migrator, KIMI_CODE_VERSION, true).await;
    assert_eq!(
        provider_rows(pool, "kimi-code").await,
        (0, 0),
        "{backend:?}"
    );
    assert_eq!(provider_rows(pool, "moonshot").await, (1, 1), "{backend:?}");
    assert_eq!(provider_rows(pool, "minimax").await, (1, 1), "{backend:?}");
    assert_eq!(
        insert_provider_rows(pool, "opencode:work-m2", "minimax", 160).await,
        (true, true),
        "{backend:?}: the rollback kept AL29's own widening"
    );
    assert_eq!(
        insert_provider_rows(pool, "opencode:kimi", "kimi-code", 170).await,
        (false, false),
        "{backend:?}: rolled back"
    );
    // And forward again: the down migration left nothing that blocks it.
    apply_version(pool, migrator, KIMI_CODE_VERSION, false).await;
    assert_eq!(
        insert_provider_rows(pool, "opencode:kimi", "kimi-code", 180).await,
        (true, true),
        "{backend:?}: re-applied"
    );
}

/// AL32: the `limit_provider` CHECK of both tables takes `kimi-code` after
/// the migration, keeps every existing row (MiniMax's and the Kimi API
/// Platform's) through SQLite's table rebuild, still refuses a spelling that
/// is not a stored one, and rolls back to the AL29 list — not past it — on
/// both backends.
#[tokio::test]
async fn test_al32_kimi_code_migration_widens_the_provider_check_on_both_backends() {
    let mut log = TestLog::new("account-limits-kimi-code-migration");
    sqlx::any::install_default_drivers();

    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("previous-head.db")).await;
    exercise_kimi_code_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;

    let postgres = FreshPostgres::create().await;
    exercise_kimi_code_migration(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}

// ---------------------------------------------------------------------------
// Hub view (milestone AL39)
// ---------------------------------------------------------------------------

/// A roster account with invented names.
fn roster_account(
    account_id: &str,
    created_at_ms: Option<i64>,
) -> ah_local_db::DeviceRosterAccount {
    let (agent, name) = account_id.split_once(':').expect("<agent>:<name>");
    ah_local_db::DeviceRosterAccount {
        account_id: account_id.to_string(),
        agent: agent.to_string(),
        name: name.to_string(),
        created_at_ms,
    }
}

/// Credential facts of `account_id` on `device`, observed at `observed_at_ms`.
fn pushed_facts(
    account_id: &str,
    device: &str,
    observed_at_ms: i64,
    expiry: i64,
    seed: &str,
) -> CredentialFacts {
    CredentialFacts {
        account_id: account_id.to_string(),
        device_id: device.to_string(),
        signed_in: SignedInState::SignedIn,
        credential_kind: Some(ah_account_limits::CredentialKindFact::LongLivedIssuedToken),
        access_expires_at_ms: None,
        refresh_expires_at_ms: None,
        issued_token_expires_at_ms: Some(expiry),
        session_expires_at_ms: None,
        plan_tier: Some("max".to_string()),
        last_verified_at_ms: None,
        last_verify_result: None,
        refresh_urgency: None,
        factors: Vec::new(),
        observed_at_ms,
        source: LimitSource::CredentialMetadata,
        observation_id: ObservationId::derived(observed_at_ms, seed.as_bytes()),
    }
}

/// A device status whose lists are `collectors` and `refreshing` (JSON).
fn pushed_status(device: &str, collectors: &str, refreshing: &str) -> ah_local_db::DeviceStatusRow {
    ah_local_db::DeviceStatusRow {
        device_id: device.to_string(),
        collectors_json: collectors.to_string(),
        refreshing_json: refreshing.to_string(),
        last_refresh_json: "[]".to_string(),
        received_at_ms: 0,
    }
}

/// Store `members` of `device` alone (no window), at `now`.
async fn push_members(
    store: &AccountLimitStore<'_>,
    org: &str,
    device: &str,
    facts: &[CredentialFacts],
    roster: Option<&[ah_local_db::DeviceRosterAccount]>,
    status: Option<&ah_local_db::DeviceStatusRow>,
    now: i64,
) -> ah_local_db::Result<Vec<RecordOutcome>> {
    store
        .record_batch_with(
            org,
            &[],
            None,
            ah_local_db::BatchMembers {
                facts,
                roster,
                device_status: status,
                bindings: &[],
                device_id: device,
            },
            now,
        )
        .await
}

async fn exercise_hub_view_members(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-al39");
    let (device_a, device_b) = (fresh("dev-a"), fresh("dev-b"));

    // No roster yet: the hub lists every account it holds rows for.
    assert_eq!(store.roster_union(&org).await.expect("rosters"), None);
    let mut row = observation(
        "claude:rows-only",
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(5.0),
        Some(NOW + HOUR_MS),
        NOW,
    );
    row.values.device_id = device_a.clone();
    store.record_observation(&org, &row, Some(1), NOW).await.expect("a row");
    assert_eq!(store.roster_union(&org).await.expect("rosters"), None);

    // Two rosters: the union, each account once, with the earliest creation.
    let roster_a = [
        roster_account("claude:work-a", Some(NOW - 10 * HOUR_MS)),
        roster_account("claude:fresh-b", Some(NOW - HOUR_MS)),
    ];
    let roster_b = [
        roster_account("claude:work-a", Some(NOW - 20 * HOUR_MS)),
        roster_account("codex:only-b", None),
    ];
    push_members(&store, &org, &device_a, &[], Some(&roster_a), None, NOW)
        .await
        .expect("A");
    push_members(&store, &org, &device_b, &[], Some(&roster_b), None, NOW)
        .await
        .expect("B");
    let union = store.roster_union(&org).await.expect("rosters").expect("a union");
    log.record(format!("union: {union:?}"));
    assert_eq!(
        union,
        vec![
            roster_account("claude:fresh-b", Some(NOW - HOUR_MS)),
            roster_account("claude:work-a", Some(NOW - 20 * HOUR_MS)),
            roster_account("codex:only-b", None),
        ],
        "the union of the rosters, ordered, the earliest creation time"
    );

    // A new roster replaces the device's previous one whole.
    let roster_a2 = [roster_account("claude:solo-c", Some(NOW))];
    push_members(
        &store,
        &org,
        &device_a,
        &[],
        Some(&roster_a2),
        None,
        NOW + 1,
    )
    .await
    .expect("A2");
    assert_eq!(
        store.device_roster(&org, &device_a).await.expect("A's roster"),
        Some(roster_a2.to_vec())
    );
    let union = store.roster_union(&org).await.expect("rosters").expect("a union");
    assert_eq!(
        union.iter().map(|account| account.account_id.as_str()).collect::<Vec<_>>(),
        ["claude:solo-c", "claude:work-a", "codex:only-b"],
        "fresh-b left with A's previous roster"
    );
    assert_eq!(
        union[1].created_at_ms,
        Some(NOW - 20 * HOUR_MS),
        "work-a keeps B's creation time"
    );
    // An empty roster is a device with no accounts, still a roster.
    push_members(&store, &org, &device_a, &[], Some(&[]), None, NOW + 2)
        .await
        .expect("empty");
    assert_eq!(
        store.device_roster(&org, &device_a).await.expect("A"),
        Some(Vec::new())
    );
    assert_eq!(
        store.roster_union(&org).await.expect("rosters").expect("a union").len(),
        2
    );
    // Another organization sees none of it.
    assert_eq!(
        store.roster_union(&fresh("org-other")).await.expect("other"),
        None
    );

    // Facts: stored under their device; a replay is stored once, and older
    // facts never replace newer ones.
    let expiry = NOW + 355 * 24 * HOUR_MS;
    let newer = pushed_facts("claude:work-a", &device_a, NOW + 10, expiry, "facts-newer");
    push_members(
        &store,
        &org,
        &device_a,
        std::slice::from_ref(&newer),
        None,
        None,
        NOW,
    )
    .await
    .expect("facts");
    push_members(
        &store,
        &org,
        &device_a,
        std::slice::from_ref(&newer),
        None,
        None,
        NOW + 5,
    )
    .await
    .expect("a replay");
    let older = pushed_facts(
        "claude:work-a",
        &device_a,
        NOW,
        expiry - HOUR_MS,
        "facts-older",
    );
    push_members(&store, &org, &device_a, &[older], None, None, NOW + 6)
        .await
        .expect("older");
    let stored = store.credential_facts(&org, Some("claude:work-a")).await.expect("facts");
    log.record(format!("facts: {stored:?}"));
    assert_eq!(stored, vec![newer.clone()], "one row, the newer facts");
    let newest = pushed_facts(
        "claude:work-a",
        &device_a,
        NOW + 20,
        expiry + HOUR_MS,
        "facts-newest",
    );
    push_members(
        &store,
        &org,
        &device_a,
        std::slice::from_ref(&newest),
        None,
        None,
        NOW + 7,
    )
    .await
    .expect("newest");
    // Each device's facts are its own.
    let b_facts = pushed_facts("claude:work-a", &device_b, NOW + 1, expiry, "facts-b");
    push_members(
        &store,
        &org,
        &device_b,
        std::slice::from_ref(&b_facts),
        None,
        None,
        NOW + 7,
    )
    .await
    .expect("B's facts");
    let mut stored = store.credential_facts(&org, Some("claude:work-a")).await.expect("facts");
    stored.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    let mut expected = vec![newest, b_facts];
    expected.sort_by(|a, b| a.device_id.cmp(&b.device_id));
    assert_eq!(stored, expected);

    // Device status: replaced whole; an in-flight refresh older than two
    // minutes is not served, the rest is.
    let collectors_1 = r#"[{"account_id":"claude:work-a","collector":"anthropic.oauth_usage"}]"#;
    let refreshing = r#"[{"account_id":"claude:work-a","started_at_ms":1,"trigger":"stale"}]"#;
    push_members(
        &store,
        &org,
        &device_a,
        &[],
        None,
        Some(&pushed_status(&device_a, collectors_1, refreshing)),
        NOW,
    )
    .await
    .expect("status 1");
    let collectors_2 = r#"[{"account_id":"claude:work-a","collector":"browser_page"}]"#;
    push_members(
        &store,
        &org,
        &device_a,
        &[],
        None,
        Some(&pushed_status(&device_a, collectors_2, refreshing)),
        NOW + 1_000,
    )
    .await
    .expect("status 2");
    let statuses = store.device_statuses(&org, NOW + 2_000).await.expect("statuses");
    log.record(format!("statuses: {statuses:?}"));
    assert_eq!(statuses.len(), 1, "the latest status of the device only");
    assert_eq!(statuses[0].device_id, device_a);
    assert_eq!(statuses[0].collectors_json, collectors_2, "replaced whole");
    assert_eq!(statuses[0].refreshing_json, refreshing, "restated just now");
    assert_eq!(statuses[0].received_at_ms, NOW + 1_000);
    let at_the_bound = store
        .device_statuses(&org, NOW + 1_000 + ah_local_db::REFRESHING_RESTATE_MS)
        .await
        .expect("statuses");
    assert_eq!(
        at_the_bound[0].refreshing_json, refreshing,
        "two minutes is still served"
    );
    let later = store
        .device_statuses(&org, NOW + 1_000 + ah_local_db::REFRESHING_RESTATE_MS + 1)
        .await
        .expect("statuses");
    assert_eq!(
        later[0].refreshing_json, "[]",
        "not restated for two minutes"
    );
    assert_eq!(
        later[0].collectors_json, collectors_2,
        "the collectors stay"
    );

    // A status whose column is not a list is refused, and nothing of its
    // batch is stored (the roster beside it neither).
    let refused = push_members(
        &store,
        &org,
        &device_b,
        &[],
        Some(&[roster_account("claude:never", None)]),
        Some(&pushed_status(&device_b, "{}", "[]")),
        NOW + 3_000,
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(
        store.device_roster(&org, &device_b).await.expect("B"),
        Some(roster_b.to_vec()),
        "B's roster is unchanged"
    );
    assert_eq!(
        store.device_statuses(&org, NOW).await.expect("statuses").len(),
        1
    );
}

#[tokio::test]
async fn test_al39_rosters_device_status_and_pushed_facts_on_both_backends() {
    let mut log = TestLog::new("account-limits-al39-hub-view");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_hub_view_members(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_hub_view_members(&mut log, &postgres).await;
}

/// AL39: a reader that never migrates (the CLI's offline reading of a daemon
/// database) may open a database an older daemon last migrated, which has no
/// hub-view tables. It reads no roster and no device status there, rather
/// than failing the whole list on a missing table.
#[tokio::test]
async fn test_al39_a_database_before_the_hub_view_tables_has_no_roster_or_status() {
    sqlx::any::install_default_drivers();
    let dir = tempfile::tempdir().expect("tempdir");
    let pool = fresh_sqlite_pool(&dir.path().join("older.sqlite")).await;
    apply_below(
        &pool,
        &ah_local_db::migrations::SQLITE_MIGRATOR,
        20261031000100,
    )
    .await;
    let store = AccountLimitStore::new(&pool);
    assert_eq!(
        store.roster_union("org-al39-older").await.expect("no table, no roster"),
        None
    );
    assert!(
        store
            .device_statuses("org-al39-older", NOW)
            .await
            .expect("no table, no status")
            .is_empty()
    );
}

// ---------------------------------------------------------------------------
// Counting the setup-token probe's calls
// ---------------------------------------------------------------------------

/// The counting queries the spec documents (`specs/Account-Limits-Dashboard.md`
/// § "Counting probe calls"), one per dialect. A probe stamps every window it
/// reads with the one `observed_at_raw_ms` of the call, so a call is a
/// distinct `(device_id, observed_at_raw_ms)`.
const PROBE_CALLS_SQLITE: &str = "SELECT account_id, date(observed_at_ms / 1000, 'unixepoch') AS day, \
COUNT(DISTINCT device_id || ':' || observed_at_raw_ms) AS probe_calls \
FROM account_limit_observations WHERE source_detail = 'setup-token-probe' \
GROUP BY account_id, day ORDER BY account_id, day";
const PROBE_CALLS_POSTGRES: &str = "SELECT account_id, to_char(to_timestamp(observed_at_ms / 1000) AT TIME ZONE 'UTC', 'YYYY-MM-DD') AS day, \
COUNT(DISTINCT device_id || ':' || observed_at_raw_ms) AS probe_calls \
FROM account_limit_observations WHERE source_detail = 'setup-token-probe' \
GROUP BY account_id, day ORDER BY account_id, day";

/// A reading of `kind` made by the probe (`proxy_header`, tagged
/// `setup-token-probe`), with the values of [`observation`].
fn probe_reading(
    account_id: &str,
    kind: WindowKind,
    used_percent: f64,
    reset_at_ms: i64,
    observed_at_ms: i64,
) -> WindowObservation {
    let mut reading = observation(
        account_id,
        kind,
        WindowStatus::Ok,
        Some(used_percent),
        Some(reset_at_ms),
        observed_at_ms,
    );
    reading.values.source_detail = Some(ah_account_limits::SETUP_TOKEN_PROBE_SOURCE_DETAIL.into());
    reading
}

async fn probe_calls(db: &Database, org_account_prefix: &str) -> Vec<(String, String, i64)> {
    let sql = match db.backend() {
        ah_local_db::DatabaseBackend::Sqlite => PROBE_CALLS_SQLITE,
        ah_local_db::DatabaseBackend::Postgres => PROBE_CALLS_POSTGRES,
    };
    sqlx::query(sql)
        .fetch_all(db.pool())
        .await
        .expect("the documented counting query runs")
        .iter()
        .map(|row| {
            (
                row.try_get::<String, _>("account_id").expect("account"),
                row.try_get::<String, _>("day").expect("day"),
                row.try_get::<i64, _>("probe_calls").expect("count"),
            )
        })
        .filter(|(account, _, _)| account.starts_with(org_account_prefix))
        .collect()
}

async fn exercise_probe_counting(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org");
    // Accounts unique to this run: the PostgreSQL cluster is shared.
    let prefix = fresh("claude:probe-count");
    let probed = format!("{prefix}-probed");
    let proxied = format!("{prefix}-proxied");
    let reset = NOW + 3 * HOUR_MS;
    let weekly_reset = NOW + 4 * 24 * HOUR_MS;

    // The proxy sees the probed account's traffic, then a probe reads the
    // very same values 5 minutes later: inside the deduplication period, yet
    // a probe call must reach history or it cannot be counted.
    let proxy_reading = observation(
        &probed,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(41.0),
        Some(reset),
        NOW,
    );
    store.record_observation(&org, &proxy_reading, None, NOW).await.expect("proxy");
    for (call, at) in [NOW + 5 * MINUTE_MS, NOW + 20 * MINUTE_MS].into_iter().enumerate() {
        // Each call reads two windows, stamped with the call's one time.
        for (kind, used, window_reset) in [
            (WindowKind::Rolling5h, 41.0, reset),
            (WindowKind::Weekly, 10.0, weekly_reset),
        ] {
            let reading = probe_reading(&probed, kind, used, window_reset, at);
            let outcome = store.record_observation(&org, &reading, None, at).await.expect("probe");
            assert!(
                matches!(
                    outcome,
                    RecordOutcome::Recorded {
                        appended_local_seq: Some(_),
                        ..
                    }
                ),
                "probe call {call} ({kind:?}) reaches history: {outcome:?}"
            );
        }
    }
    // The other direction: the proxy reads the very values the last probe
    // recorded, a minute later. It is not a duplicate either, so the history
    // says who read what; and it is never counted as a probe call.
    let after_probe = observation(
        &probed,
        WindowKind::Rolling5h,
        WindowStatus::Ok,
        Some(41.0),
        Some(reset),
        NOW + 21 * MINUTE_MS,
    );
    let outcome = store
        .record_observation(&org, &after_probe, None, NOW + 21 * MINUTE_MS)
        .await
        .expect("proxy after probe");
    assert!(
        matches!(
            outcome,
            RecordOutcome::Recorded {
                appended_local_seq: Some(_),
                ..
            }
        ),
        "a proxy reading after a probe reaches history: {outcome:?}"
    );

    // The proxy's own traffic on another account, many readings: never counted.
    for index in 0..5i64 {
        let at = NOW + index * 11 * MINUTE_MS;
        let reading = observation(
            &proxied,
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            Some(index as f64),
            Some(reset),
            at,
        );
        store.record_observation(&org, &reading, None, at).await.expect("proxy traffic");
    }

    let counted = probe_calls(db, &prefix).await;
    log.record(format!("probe calls per account per day: {counted:?}"));
    assert_eq!(
        counted.len(),
        1,
        "only the probed account has probe rows: {counted:?}"
    );
    assert_eq!(counted[0].0, probed);
    assert_eq!(counted[0].1, "2027-01-15", "the UTC day of NOW");
    assert_eq!(counted[0].2, 2, "two probe calls, each of two windows");

    // The proxy rows are still there, under their own tag.
    let proxy_rows: i64 = sqlx::query(&format!(
        "SELECT COUNT(*) AS n FROM account_limit_observations \
         WHERE account_id = '{proxied}' AND source_detail = 'anthropic-ratelimit-unified'"
    ))
    .fetch_one(db.pool())
    .await
    .expect("proxy rows")
    .try_get("n")
    .expect("n");
    assert_eq!(proxy_rows, 5);
}

#[tokio::test]
async fn test_probe_calls_are_countable_per_account_per_day_on_both_backends() {
    let mut log = TestLog::new("account-limits-probe-count");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_probe_counting(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_probe_counting(&mut log, &postgres).await;
}

/// The queries the operator reads are the ones tested: both spellings appear
/// verbatim (whitespace-normalised) in the spec.
#[test]
fn test_the_spec_documents_the_tested_counting_queries() {
    let spec = include_str!("../../../specs/Account-Limits-Dashboard.md");
    let normalise = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let spec = normalise(spec);
    for query in [PROBE_CALLS_SQLITE, PROBE_CALLS_POSTGRES] {
        // The spec spells the query without the trailing ORDER BY terms'
        // line breaks only; compare the normalised text.
        assert!(
            spec.contains(&normalise(query)),
            "the spec does not contain the tested query: {query}"
        );
    }
}

// ---------------------------------------------------------------------------
// The latest binding per account (milestone EWS10)
// ---------------------------------------------------------------------------

/// The migration that adds `account_limit_latest_bindings` (milestone EWS10).
const LATEST_BINDINGS_VERSION: i64 = 20261124000100;

fn binding(
    account_id: &str,
    reason: &str,
    decided: bool,
    at_ms: i64,
) -> ah_local_db::LatestBindingRow {
    ah_local_db::LatestBindingRow {
        account_id: account_id.to_string(),
        reason: reason.to_string(),
        reset_ordering_decided: decided,
        at_ms,
        device_id: "proxy:ews10-token-fixture".to_string(),
        received_at_ms: 0,
    }
}

/// The stored rows of `org`, as `(account, reason, decided, at_ms)`.
async fn stored_bindings(
    store: &AccountLimitStore<'_>,
    org: &str,
) -> Vec<(String, String, bool, i64)> {
    store
        .latest_bindings(org, None)
        .await
        .expect("read the bindings")
        .into_iter()
        .map(|row| {
            (
                row.account_id,
                row.reason,
                row.reset_ordering_decided,
                row.at_ms,
            )
        })
        .collect()
}

async fn exercise_latest_bindings(log: &mut TestLog, db: &Database) {
    let store = AccountLimitStore::new(db.pool());
    let org = fresh("org-ews10");
    let (a, b) = ("claude:account-A", "codex:account-B");

    // First record: inserted.
    assert!(
        store
            .upsert_latest_binding(&org, &binding(a, "policy", true, NOW), NOW)
            .await
            .expect("A1")
    );
    // Newer: replaces the row whole.
    assert!(
        store
            .upsert_latest_binding(&org, &binding(a, "load_fallback", false, NOW + 10), NOW + 1)
            .await
            .expect("A2")
    );
    // Older: no-op.
    assert!(
        !store
            .upsert_latest_binding(&org, &binding(a, "only_account", true, NOW + 5), NOW + 2)
            .await
            .expect("A older")
    );
    // Equal `at_ms`, different content: no-op (the first stored stays).
    assert!(
        !store
            .upsert_latest_binding(&org, &binding(a, "policy", true, NOW + 10), NOW + 3)
            .await
            .expect("A equal")
    );
    // An exact replay: no-op.
    assert!(
        !store
            .upsert_latest_binding(&org, &binding(a, "load_fallback", false, NOW + 10), NOW + 4)
            .await
            .expect("A replay")
    );
    // Through a batch, in the batch's transaction: B inserted, A older ignored.
    let members = [
        binding(b, "policy", true, NOW + 20),
        binding(a, "policy", true, NOW + 1),
    ];
    store
        .record_batch_with(
            &org,
            &[],
            None,
            ah_local_db::BatchMembers {
                bindings: &members,
                device_id: "proxy:ews10-token-fixture",
                ..Default::default()
            },
            NOW + 5,
        )
        .await
        .expect("a batch of bindings");
    let rows = stored_bindings(&store, &org).await;
    log.record(format!("bindings: {rows:?}"));
    assert_eq!(
        rows,
        vec![
            (a.to_string(), "load_fallback".to_string(), false, NOW + 10),
            (b.to_string(), "policy".to_string(), true, NOW + 20),
        ],
        "one row per account, the newest at_ms"
    );
    // One account's read, and the device and receipt time stored.
    let only_b = store.latest_bindings(&org, Some(b)).await.expect("B");
    assert_eq!(only_b.len(), 1);
    assert_eq!(only_b[0].device_id, "proxy:ews10-token-fixture");
    assert_eq!(only_b[0].received_at_ms, NOW + 5);
    // Another organization sees none of it.
    assert!(
        store
            .latest_bindings(&fresh("org-other"), None)
            .await
            .expect("other")
            .is_empty()
    );
    // A reason outside the column's bounds is refused before it is written.
    assert!(
        store
            .upsert_latest_binding(&org, &binding(a, "", true, NOW + 99), NOW)
            .await
            .is_err()
    );
    assert!(
        store
            .upsert_latest_binding(&org, &binding(a, &"x".repeat(65), true, NOW + 99), NOW)
            .await
            .is_err()
    );
    // No history row was written by any of it.
    assert_eq!(history_rows(db, &org, "proxy:ews10-token-fixture").await, 0);
}

/// EWS10: the binding table keeps one row per account; a newer `at_ms`
/// replaces it, an older or equal one (a replay) changes nothing, alone or in
/// a batch, and an organization sees only its own rows.
#[tokio::test]
async fn test_ews10_latest_bindings_keep_the_newest_on_both_backends() {
    let mut log = TestLog::new("account-limits-ews10-latest-bindings");
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = open_sqlite(&dir.path().join("daemon.sqlite")).await;
    exercise_latest_bindings(&mut log, &sqlite).await;
    let postgres = open_postgres().await;
    exercise_latest_bindings(&mut log, &postgres).await;
}

async fn exercise_latest_bindings_migration(
    log: &mut TestLog,
    pool: &sqlx::AnyPool,
    backend: Backend,
) {
    let migrator = match backend {
        Backend::Sqlite => &ah_local_db::migrations::SQLITE_MIGRATOR,
        Backend::Postgres => &ah_local_db::migrations::POSTGRES_MIGRATOR,
    };
    let table = "account_limit_latest_bindings";
    apply_below(pool, migrator, LATEST_BINDINGS_VERSION).await;
    assert!(!table_exists(pool, backend, table).await, "absent before");
    // A reader on the older schema reads no binding rather than failing.
    assert!(
        AccountLimitStore::new(pool)
            .latest_bindings("org", None)
            .await
            .expect("no table")
            .is_empty()
    );
    apply_version(pool, migrator, LATEST_BINDINGS_VERSION, false).await;
    assert!(table_exists(pool, backend, table).await, "present after up");
    apply_version(pool, migrator, LATEST_BINDINGS_VERSION, true).await;
    assert!(
        !table_exists(pool, backend, table).await,
        "absent after down"
    );
    apply_version(pool, migrator, LATEST_BINDINGS_VERSION, false).await;
    assert!(
        table_exists(pool, backend, table).await,
        "present after up again"
    );
    log.record(format!(
        "{backend:?}: the binding migration applies and rolls back"
    ));
}

/// EWS10: the binding migration applies, rolls back and applies again on
/// both backends; before it, the store reads no binding.
#[tokio::test]
async fn test_ews10_latest_bindings_migration_applies_and_rolls_back_on_both_backends() {
    let mut log = TestLog::new("account-limits-ews10-binding-migration");
    sqlx::any::install_default_drivers();
    let dir = tempfile::tempdir().expect("tempdir");
    let sqlite = fresh_sqlite_pool(&dir.path().join("previous-head.db")).await;
    exercise_latest_bindings_migration(&mut log, &sqlite, Backend::Sqlite).await;
    sqlite.close().await;
    let postgres = FreshPostgres::create().await;
    exercise_latest_bindings_migration(&mut log, &postgres.pool, Backend::Postgres).await;
    postgres.drop_database().await;
}
