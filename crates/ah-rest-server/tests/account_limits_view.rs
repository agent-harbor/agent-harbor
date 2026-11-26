// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hub Hot-Path Performance R4 item 1: `GET /api/v1/account-limits` is
//! answered from an in-memory view of the stored account limits
//! (`ah_rest_server::account_limits::view`), kept current by the writes.
//!
//! - a read issues no statement on the account limits tables while the view
//!   is warm;
//! - a write this process makes is seen by the next read;
//! - a binding-only change is seen through its change notice;
//! - commits seen only through the database's fingerprint (another process)
//!   rebuild the view at most once per `EXTERNAL_REBUILD_INTERVAL`, and their
//!   write shows within it.
//!
//! @tag account-limits
//! @tag hub-hot-path-performance
//! @tag integration
//! @spec specs/REST-Service/API.md#hot-path-performance-architecture

#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_server::account_limits::view::{AccountLimitsView, EXTERNAL_REBUILD_INTERVAL};
use ah_rest_server::data_auth::{UiAuth, UiCredentialKind};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::{Server, ServerConfig};
use serde_json::Value;
use sqlx::ConnectOptions as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

const ACCOUNT: &str = "claude:work-a";
const DEVICE: &str = "dev-r4-view-fixture";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------------------
// The statement log (as tests/roster_running_list.rs)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<String>>>);

impl Statements {
    fn len(&self) -> usize {
        self.0.lock().expect("statements").len()
    }

    fn since(&self, mark: usize) -> Vec<String> {
        self.0.lock().expect("statements")[mark..].to_vec()
    }
}

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push(' ');
            self.0.push_str(value);
        }
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut text = StatementText(String::new());
        event.record(&mut text);
        let normalized = text.0.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        self.0.lock().expect("statements").push(normalized);
    }
}

/// Whether `statement` touches a table the account limits are read from.
fn reads_account_limits(statement: &str) -> bool {
    statement.contains("account_limit") || statement.contains("account_credential")
}

/// Turn the statement log on for both of `db`'s pools.
async fn log_statements(db: &Database, statements: &Statements) {
    for pool in [db.pool(), db.read_pool()] {
        let with_log = (*pool.connect_options())
            .clone()
            .log_statements(log::LevelFilter::Trace)
            .log_slow_statements(log::LevelFilter::Trace, Duration::from_secs(3600));
        pool.set_connect_options(with_log);
        let mut opened = Vec::new();
        for _ in 0..pool.size() {
            opened.push(pool.acquire().await.expect("acquire"));
        }
        for connection in opened {
            connection.close().await.expect("close");
        }
    }
    sqlx::query("SELECT 1 AS statement_log_probe")
        .execute(db.pool())
        .await
        .expect("probe");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !statements.since(0).iter().any(|text| text.contains("statement_log_probe")) {
        assert!(Instant::now() < deadline, "the statement log is on");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

struct RunningServer {
    base: String,
    ui_auth: Arc<UiAuth>,
    /// The server's own handle: its writes announce themselves.
    server_db: Arc<Database>,
    /// A second handle on the same file: "another process".
    other_db: Database,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl RunningServer {
    fn view(&self) -> Arc<AccountLimitsView> {
        self.server_db.extension::<AccountLimitsView>()
    }

    /// `GET /api/v1/account-limits`.
    async fn list(&self) -> Value {
        let token = self.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint");
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/account-limits", self.base))
            .header("authorization", format!("AhUiToken {token}"))
            .send()
            .await
            .expect("list");
        let status = response.status();
        let body = response.text().await.expect("body");
        assert!(status.is_success(), "GET /account-limits: {status} {body}");
        serde_json::from_str(&body).expect("JSON")
    }
}

/// A server with no credential registry (it lists the accounts its rows
/// name), seeded with one account's `rolling_5h` window.
async fn start_server() -> RunningServer {
    let temp = tempfile::tempdir().expect("tempdir");
    let database_path = temp.path().join("daemon.sqlite");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: database_path.to_string_lossy().to_string(),
        ..ServerConfig::default()
    };
    let deps = Box::pin(DefaultServerDependencies::new_read_only(config.clone()))
        .await
        .expect("dependencies");
    let (state, _aborts) = deps.into_state_with_abort_handles();
    let other_db = Database::open_sqlite_path(&database_path, &PoolConfig::default())
        .await
        .expect("open the second handle");
    let server_db = Arc::clone(&state.db);
    record(
        &AccountLimitStore::for_database(&server_db),
        WindowKind::Rolling5h,
        20.0,
        now_ms() - 60_000,
    )
    .await;
    let ui_auth = Arc::clone(&state.ui_auth);
    let server = Box::pin(Server::with_state(config, state)).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(response) = reqwest::get(format!("{base}/api/v1/healthz")).await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(Instant::now() < deadline, "the server became healthy");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RunningServer {
        base,
        ui_auth,
        server_db,
        other_db,
        handle,
        _temp: temp,
    }
}

/// Record one observation of `ACCOUNT`'s account-wide `kind` window.
async fn record(store: &AccountLimitStore<'_>, kind: WindowKind, used_percent: f64, at_ms: i64) {
    let observation = WindowObservation {
        values: WindowValues {
            account_id: ACCOUNT.into(),
            agent: "claude".into(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: kind,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(at_ms + 3 * 3_600_000),
            window_seconds: None,
            observed_at_ms: at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: None,
            device_id: DEVICE.into(),
            observation_id: ObservationId::generate(at_ms),
        },
        observed_at_raw_ms: at_ms,
        reset_basis: ResetBasis::Absolute,
    };
    store
        .record_observation(DEFAULT_TENANT_ID, &observation, None, now_ms())
        .await
        .expect("record an observation");
}

/// The used percent `list` shows for `ACCOUNT`'s `rolling_5h` window.
fn five_hour_used(list: &Value) -> Option<f64> {
    list["accounts"]
        .as_array()?
        .iter()
        .find(|account| account["account_id"] == ACCOUNT)?["windows"]
        .as_array()?
        .iter()
        .find(|window| window["window_kind"] == "rolling_5h" && window["scope"] == "")?
        ["used_percent"]
        .as_f64()
}

fn account(list: &Value) -> &Value {
    list["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|account| account["account_id"] == ACCOUNT)
        .expect("the account is listed")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// After the first read built the view, reads issue no statement on the
/// account limits tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_read_issues_no_statement() {
    // The global dispatcher: the server's tasks log on other threads. Each
    // test is its own process under the runner, so it is this test's only
    // subscriber.
    let statements = Statements::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(
            statements.clone().with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_target("sqlx::query", tracing::Level::TRACE),
            ),
        ),
    )
    .expect("the only subscriber");
    let server = start_server().await;
    log_statements(&server.server_db, &statements).await;
    assert_eq!(
        five_hour_used(&server.list().await),
        Some(20.0),
        "the first read"
    );
    let built = server.view().full_rebuilds();
    let mark = statements.len();
    for _ in 0..20 {
        assert_eq!(five_hour_used(&server.list().await), Some(20.0));
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let read = statements
        .since(mark)
        .into_iter()
        .filter(|statement| reads_account_limits(statement))
        .collect::<Vec<_>>();
    assert!(read.is_empty(), "warm reads issued: {read:#?}");
    assert_eq!(
        server.view().full_rebuilds(),
        built,
        "no rebuild without a write"
    );
}

/// A write this process makes (it announces itself) is seen by the next
/// read, without re-reading every account's history.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_in_process_write_is_seen_by_the_next_read() {
    let server = start_server().await;
    assert_eq!(five_hour_used(&server.list().await), Some(20.0));
    let full = server.view().full_rebuilds();
    record(
        &AccountLimitStore::for_database(&server.server_db),
        WindowKind::Rolling5h,
        55.0,
        now_ms(),
    )
    .await;
    assert_eq!(
        five_hour_used(&server.list().await),
        Some(55.0),
        "the next read"
    );
    assert_eq!(
        server.view().full_rebuilds(),
        full,
        "no full rebuild for it"
    );
    assert!(
        server.view().targeted_rebuilds() >= 1,
        "one targeted rebuild"
    );
}

/// A binding (milestone EWS10) is a write of its own table only, seen
/// through its change notice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_binding_only_change_is_seen_through_its_notice() {
    let server = start_server().await;
    let first = server.list().await;
    assert!(
        account(&first).get("latest_binding").is_none(),
        "no binding yet"
    );
    let at_ms = now_ms();
    let written = AccountLimitStore::for_database(&server.server_db)
        .upsert_latest_binding(
            DEFAULT_TENANT_ID,
            &ah_local_db::LatestBindingRow {
                account_id: ACCOUNT.into(),
                reason: "policy".into(),
                reset_ordering_decided: true,
                at_ms,
                device_id: "proxy:fixture".into(),
                received_at_ms: at_ms,
            },
            at_ms,
        )
        .await
        .expect("bind");
    assert!(written, "the binding is stored");
    let list = server.list().await;
    let binding = &account(&list)["latest_binding"];
    assert_eq!(binding["reason"], "policy", "{list:#}");
    assert_eq!(binding["at_ms"], at_ms);
}

/// Commits seen only through the database's fingerprint (another process's
/// writes) rebuild the view at most once per `EXTERNAL_REBUILD_INTERVAL`,
/// reads do not wait for those rebuilds, and the write shows within it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn out_of_process_commits_rebuild_at_most_once_per_interval() {
    let server = start_server().await;
    assert_eq!(five_hour_used(&server.list().await), Some(20.0));
    let other = AccountLimitStore::new(server.other_db.pool());
    let started = Instant::now();
    let full_before = server.view().full_rebuilds();
    let mut seen_at = None;
    let mut value = 30.0;
    // Another process writes every 500 ms for two intervals while the
    // reads poll every 100 ms.
    while started.elapsed() < EXTERNAL_REBUILD_INTERVAL * 2 {
        if started.elapsed().as_millis() % 500 < 100 {
            record(&other, WindowKind::Rolling5h, value, now_ms()).await;
            value += 0.5;
        }
        let read_started = Instant::now();
        let used = five_hour_used(&server.list().await);
        assert!(
            read_started.elapsed() < Duration::from_secs(2),
            "a read waited for a background rebuild"
        );
        if seen_at.is_none() && used.is_some_and(|used| used >= 30.0) {
            seen_at = Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let rebuilds = server.view().full_rebuilds() - full_before;
    // Two intervals: at most one rebuild per interval, plus the one the
    // first notice after the initial build may start at once.
    assert!(
        rebuilds <= 3,
        "{rebuilds} full rebuilds in {:?}",
        started.elapsed()
    );
    let seen_at = seen_at.expect("the other process's write was seen");
    assert!(
        seen_at <= EXTERNAL_REBUILD_INTERVAL + Duration::from_secs(3),
        "seen after {seen_at:?}"
    );
}
