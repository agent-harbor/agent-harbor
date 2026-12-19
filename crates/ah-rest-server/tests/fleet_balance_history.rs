// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance history (`specs/Fleet-Balance/Balance-Model.md`, Balance
//! history, its choices of 2026-12-11 and Testing Strategy, "History";
//! FBAL-M4): the waste events, the samples' content, aggregation and
//! storage, the hourly maintenance, and `GET /api/v1/fleet/balance/history`
//! over HTTP from a real server on a loopback port (with the balance's
//! production snapshot seam, `fleet_balance_channel`, as its source, so the
//! route is served; nothing is published on it).
//!
//! The limit readings are recorded through the server's own announcing
//! account limits store, as the proxy's observations reach it, and the
//! events are read back from the history store the route will read. The
//! server state comes from [`MockServerDependencies`], as in
//! `fleet_balance_live.rs`: its database is the real in-memory SQLite the
//! server uses; nothing of its mocks is reached here. The clock is the `now`
//! each scan is given.

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_local_db::{
    AccountLimitStore, BalanceSampleRow, DEFAULT_TENANT_ID, FleetBalanceHistory, WasteRow,
};
use ah_rest_api_contract::fleet_balance::{BalanceState, FleetBalanceSnapshot, OperatorVerdict};
use ah_rest_api_contract::fleet_balance_history::{
    FLEET_BALANCE_HISTORY_PATH, FleetBalanceHistory as HistoryBody, HistorySample, WasteKind,
};
use ah_rest_server::Server;
use ah_rest_server::config::{AcpConfig, DeploymentMode, ServerConfig};
use ah_rest_server::data_auth::UiCredentialKind;
use ah_rest_server::fleet_balance::history::{
    BACKLOG_STARVED, OPERATOR_BOUND, QUOTA_EXPIRED, aggregate, hour_events, into_steps, maintain,
    record_quota_expired, record_snapshot, sample_of, store_due,
};
use ah_rest_server::fleet_balance::signal2::BurnPriors;
use ah_rest_server::fleet_balance::{FleetBalancePublisher, fleet_balance_channel};
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::state::AppState;
use chrono::DurationRound as _;
use chrono::{DateTime, Duration, TimeZone, Utc};
use reqwest::{Client, StatusCode};
use serde_json::Value;

/// The organization a single-user server keeps its one fleet under.
const ORG: &str = DEFAULT_TENANT_ID;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;

/// A fixed "now": 2026-12-11T14:40:00Z.
const NOW_MS: i64 = 1_797_000_000_000;

/// A mock server state, boxed for the stack as `fleet_balance_skeleton.rs`
/// explains.
async fn state() -> AppState {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    Box::pin(async { MockServerDependencies::new(config).await.expect("mock deps").into_state() })
        .await
}

/// A reading of `account`'s `kind` window, `used_percent` used, resetting at
/// `reset_at_ms`, observed at `observed_at_ms`.
fn reading(
    account: &str,
    kind: WindowKind,
    used_percent: f64,
    reset_at_ms: i64,
    observed_at_ms: i64,
) -> WindowObservation {
    WindowObservation {
        values: WindowValues {
            account_id: account.into(),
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
            reset_at_ms: Some(reset_at_ms),
            window_seconds: None,
            observed_at_ms,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".into()),
            device_id: "proxy:fbal-m4-test".into(),
            observation_id: ObservationId::generate(observed_at_ms),
        },
        observed_at_raw_ms: observed_at_ms,
        reset_basis: ResetBasis::Absolute,
    }
}

async fn record(state: &AppState, observation: WindowObservation) {
    AccountLimitStore::for_database(&state.db)
        .record_observation(ORG, &observation, None, observation.values.observed_at_ms)
        .await
        .expect("record a reading");
}

async fn waste(state: &AppState) -> Vec<WasteRow> {
    let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    FleetBalanceHistory::waste(tx.as_mut(), ORG, "0000", "9999")
        .await
        .expect("read waste")
}

/// Balance-Model.md, Testing Strategy, "History": a window rollover with
/// known unused quota records one `quota_expired` event of the expected
/// size. The five-hour window was 40% used at its last reading, an hour
/// before it reset ten minutes ago: 60% of it went unused, which over the
/// default five-hour burn prior (0.10 of the window per session-hour) is 6
/// session-hours. A second scan records nothing more.
#[tokio::test]
async fn test_window_rollover_records_a_quota_expired_event() {
    let state = state().await;
    let reset = NOW_MS - 10 * MINUTE_MS;
    record(
        &state,
        reading(
            "claude:work-a",
            WindowKind::Rolling5h,
            20.0,
            reset,
            reset - 3 * HOUR_MS,
        ),
    )
    .await;
    record(
        &state,
        reading(
            "claude:work-a",
            WindowKind::Rolling5h,
            40.0,
            reset,
            reset - HOUR_MS,
        ),
    )
    .await;

    // The hourly maintenance runs the scan.
    let priors = BurnPriors::default();
    let maintain_at = |ms: i64| {
        let at = DateTime::<Utc>::from_timestamp_millis(ms).expect("time");
        maintain(
            &state.db,
            ORG,
            Duration::minutes(5),
            at,
            Duration::days(400),
            &priors,
        )
    };
    let report = maintain_at(NOW_MS).await.expect("maintain");
    assert_eq!(
        report.quota_expired, 1,
        "one window rolled over with unused quota"
    );
    let events = waste(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.kind, QUOTA_EXPIRED);
    assert_eq!(event.subject, "claude:work-a");
    assert!(
        (event.amount - 6.0).abs() < 1e-9,
        "6 session-hours: {event:?}"
    );
    assert_eq!(event.tag, None);

    let again = maintain_at(NOW_MS + HOUR_MS).await.expect("maintain again");
    assert_eq!(again.quota_expired, 0, "the same rollover is recorded once");
    assert_eq!(waste(&state).await.len(), 1);
}

/// Only a loss is waste: a window still open, one used up but for 2% (at
/// most 5% unspent is spent), and one the provider reported limited record
/// nothing; and a window kind with no burn prior has no size.
#[tokio::test]
async fn test_only_a_lost_window_records_quota_expired() {
    let state = state().await;
    let ended = NOW_MS - 10 * MINUTE_MS;
    // Still open: resets in an hour.
    record(
        &state,
        reading(
            "claude:open",
            WindowKind::Rolling5h,
            10.0,
            NOW_MS + HOUR_MS,
            NOW_MS - HOUR_MS,
        ),
    )
    .await;
    // Spent: 98% used.
    record(
        &state,
        reading(
            "claude:spent",
            WindowKind::Rolling5h,
            98.0,
            ended,
            ended - HOUR_MS,
        ),
    )
    .await;
    // Limited at its last reading.
    let mut limited = reading(
        "claude:limited",
        WindowKind::Rolling5h,
        50.0,
        ended,
        ended - HOUR_MS,
    );
    limited.values.status = WindowStatus::Limited;
    record(&state, limited).await;
    // A daily window: no burn prior.
    record(
        &state,
        reading(
            "claude:daily",
            WindowKind::Daily,
            10.0,
            ended,
            ended - HOUR_MS,
        ),
    )
    .await;

    let recorded = record_quota_expired(&state.db, ORG, &BurnPriors::default(), NOW_MS)
        .await
        .expect("scan");
    assert_eq!(recorded, 0, "{:?}", waste(&state).await);
    assert!(waste(&state).await.is_empty());
}

// ---------------------------------------------------------------------------
// Samples, aggregation and hour events (the choices of 2026-12-11)
// ---------------------------------------------------------------------------

fn t(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 11, 10, 0, 0).single().expect("valid time")
        + Duration::minutes(minutes)
}

/// A sample at `t(minutes)`.
fn sample(minutes: i64, state: BalanceState, compute: f64, backlog: Option<f64>) -> HistorySample {
    HistorySample {
        at: t(minutes),
        compute,
        inference: 10.0,
        backlog,
        operator: None,
        operator_verdict: None,
        throughput: compute.min(10.0),
        state,
        running: Some(4.0),
        ready: None,
        waiting_on_operator: 2.0,
    }
}

fn fixture(name: &str) -> FleetBalanceSnapshot {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/fleet-balance/snapshots")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).expect("read fixture")).expect("snapshot")
}

/// Q7: a sample carries the pool's supplies, state, waiting work, the
/// operator supply and verdict; running and ready are fleet-wide, so the
/// pool `any` carries them and other pools `null`.
#[test]
fn test_a_sample_carries_the_operator_and_fleet_work_on_any_only() {
    let snapshot = fixture("backlog-binding.json");
    let any = sample_of(&snapshot, &snapshot.pools[0]);
    let mac = sample_of(&snapshot, &snapshot.pools[1]);
    assert_eq!(any.state, BalanceState::Backlog);
    assert_eq!(any.operator, Some(14.0));
    assert_eq!(any.operator_verdict, Some(OperatorVerdict::Ok));
    assert_eq!((any.running, any.ready), (Some(8.0), Some(3.0)));
    assert_eq!(any.waiting_on_operator, 6.0, "1 + 2 + 0 + 3 + 0");
    assert_eq!(
        (mac.running, mac.ready),
        (None, None),
        "fleet-wide work is on any only"
    );
    assert_eq!(mac.state, BalanceState::Compute);
}

/// Q1: a step aggregates each number as the mean of the known values (null
/// when none), and the state as the most frequent, ties to the latest.
#[test]
fn test_a_step_aggregates_means_and_the_most_frequent_state() {
    let samples = [
        sample(0, BalanceState::Compute, 2.0, None),
        sample(5, BalanceState::Backlog, 4.0, Some(3.0)),
        sample(10, BalanceState::Compute, 6.0, None),
        sample(15, BalanceState::Backlog, 8.0, Some(5.0)),
    ];
    let step = aggregate(t(0), &samples).expect("an aggregate");
    assert_eq!(step.compute, 5.0);
    assert_eq!(step.backlog, Some(4.0), "the mean of the known values");
    assert_eq!(step.ready, None, "none known");
    assert_eq!(
        step.state,
        BalanceState::Backlog,
        "a tie goes to the latest"
    );
    let steps = into_steps(&samples, Duration::minutes(10));
    assert_eq!(steps.len(), 2);
    assert_eq!(
        (steps[0].at, steps[1].at),
        (t(0), t(10)),
        "steps start on their boundary"
    );
    assert_eq!(steps[0].compute, 3.0);
    assert_eq!(steps[1].state, BalanceState::Backlog);
}

/// Q4: one event per pool and UTC hour while the state is exactly
/// `backlog` or `operator`, at the hour's end, `hours` = samples × the
/// interval; `operator_bound` tagged by presence. A two-resource state is
/// neither.
#[test]
fn test_hour_events_are_one_per_pool_and_hour() {
    let mut away = sample(20, BalanceState::Operator, 5.0, None);
    away.operator_verdict = Some(OperatorVerdict::Away);
    let samples = [
        sample(0, BalanceState::Backlog, 5.0, Some(1.0)),
        sample(5, BalanceState::Backlog, 5.0, Some(1.0)),
        sample(10, BalanceState::BacklogCompute, 5.0, Some(1.0)),
        sample(15, BalanceState::Operator, 5.0, None),
        away,
    ];
    let events = hour_events("any", t(0), &samples, Duration::minutes(5));
    let summary: Vec<(String, f64, Option<String>, String)> = events
        .iter()
        .map(|e| (e.kind.clone(), e.amount, e.tag.clone(), e.at.clone()))
        .collect();
    let end = t(60).to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let hour = |n: f64| n * 5.0 / 60.0;
    assert_eq!(
        summary,
        vec![
            (BACKLOG_STARVED.to_string(), hour(2.0), None, end.clone()),
            (
                OPERATOR_BOUND.to_string(),
                hour(1.0),
                Some("present".to_string()),
                end.clone()
            ),
            (
                OPERATOR_BOUND.to_string(),
                hour(1.0),
                Some("away".to_string()),
                end
            ),
        ]
    );
    assert!(events.iter().all(|e| e.subject == "any"));
}

/// Q6: a sample is not stored while the pool's newest is younger than 95%
/// of an interval.
#[test]
fn test_a_sample_is_stored_at_most_once_per_interval() {
    let interval = Duration::minutes(5);
    assert!(store_due(None, t(0), interval));
    assert!(!store_due(
        Some(t(0)),
        t(0) + Duration::seconds(284),
        interval
    ));
    assert!(
        store_due(Some(t(0)), t(0) + Duration::seconds(285), interval),
        "95% of 5 min"
    );
}

// ---------------------------------------------------------------------------
// Storage and maintenance
// ---------------------------------------------------------------------------

async fn insert(state: &AppState, pool: &str, sample: &HistorySample) {
    let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tenant tx");
    FleetBalanceHistory::insert_sample(
        tx.as_mut(),
        ORG,
        &BalanceSampleRow {
            pool: pool.to_string(),
            at: sample.at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
            document: serde_json::to_string(sample).expect("serialize"),
        },
    )
    .await
    .expect("insert sample");
    tx.commit().await.expect("commit");
}

/// Q6 through the store: a change-triggered sample a minute after the last
/// is not stored; the next interval's is.
#[tokio::test]
async fn test_record_snapshot_stores_one_sample_per_pool_and_interval() {
    let state = state().await;
    let interval = Duration::minutes(5);
    let mut snapshot = fixture("backlog-binding.json");
    snapshot.at = t(0);
    assert_eq!(
        record_snapshot(&state.db, ORG, &snapshot, interval).await.expect("record"),
        2
    );
    snapshot.at = t(1);
    assert_eq!(
        record_snapshot(&state.db, ORG, &snapshot, interval).await.expect("record"),
        0
    );
    snapshot.at = t(5);
    assert_eq!(
        record_snapshot(&state.db, ORG, &snapshot, interval).await.expect("record"),
        2
    );
}

/// Q8 and Q4 through the store: maintenance rolls an hour older than 7 days
/// up (one rollup, its samples removed), keeps recent samples, records the
/// recent hours' events once, and removes rollups and waste past the
/// retention.
#[tokio::test]
async fn test_maintenance_rolls_up_records_hour_events_and_prunes() {
    let state = state().await;
    let now = t(0) + Duration::days(10);
    let interval = Duration::minutes(5);
    let old_hour = t(0);
    for minute in [0, 5, 10] {
        insert(
            &state,
            "any",
            &sample(minute, BalanceState::Compute, 3.0, None),
        )
        .await;
    }
    let recent = now - Duration::hours(2);
    for minute in [0, 5] {
        let mut s = sample(0, BalanceState::Backlog, 1.0, Some(1.0));
        s.at =
            recent.duration_trunc(Duration::hours(1)).expect("trunc") + Duration::minutes(minute);
        insert(&state, "any", &s).await;
    }
    {
        let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tx");
        FleetBalanceHistory::record_waste(
            tx.as_mut(),
            ORG,
            &WasteRow {
                kind: QUOTA_EXPIRED.to_string(),
                dedupe_key: "ancient".to_string(),
                at: (now - Duration::days(401))
                    .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
                subject: "claude:old".to_string(),
                amount: 1.0,
                tag: None,
            },
        )
        .await
        .expect("old waste");
        tx.commit().await.expect("commit");
    }

    let report = maintain(
        &state.db,
        ORG,
        interval,
        now,
        Duration::days(400),
        &BurnPriors::default(),
    )
    .await
    .expect("maintain");
    assert_eq!(report.rolled_up_hours, 1, "{report:?}");
    assert_eq!(report.removed_samples, 3);
    assert_eq!(report.hour_events, 1, "the recent backlog hour");
    assert_eq!(report.pruned, 1, "the 401-day-old event");
    let again = maintain(
        &state.db,
        ORG,
        interval,
        now,
        Duration::days(400),
        &BurnPriors::default(),
    )
    .await
    .expect("maintain again");
    assert_eq!(
        (again.hour_events, again.removed_samples),
        (0, 0),
        "idempotent"
    );

    let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tx");
    let stamp = |at: DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let rollups = FleetBalanceHistory::rollups(tx.as_mut(), ORG, "any", "", &stamp(now))
        .await
        .expect("rollups");
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].samples, 3);
    assert_eq!(rollups[0].hour, stamp(old_hour));
    let raw = FleetBalanceHistory::samples(tx.as_mut(), ORG, "any", "", &stamp(now))
        .await
        .expect("samples");
    assert_eq!(raw.len(), 2, "the recent samples stay raw");
    let waste = FleetBalanceHistory::waste(tx.as_mut(), ORG, "", &stamp(now + Duration::days(1)))
        .await
        .expect("waste");
    assert_eq!(waste.len(), 1);
    assert_eq!(waste[0].kind, BACKLOG_STARVED);
    assert!((waste[0].amount - 10.0 / 60.0).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// The route
// ---------------------------------------------------------------------------

struct TestServer {
    base_url: String,
    ui: String,
    state: AppState,
    _publisher: FleetBalancePublisher,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

const TEST_JWT_SECRET: &str = "fbal-m4-history-test-secret-not-for-production";
const ORG_A: &str = "123e4567-e89b-12d3-a456-426614174000";

#[derive(serde::Serialize)]
struct Claims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn bearer(org: &str, roles: &[&str]) -> String {
    let claims = Claims {
        sub: "fbal-m4-user".to_string(),
        exp: (Utc::now() + Duration::hours(1)).timestamp() as usize,
        org_id: Some(org.to_string()),
        project_id: None,
        roles: roles.iter().map(|r| r.to_string()).collect(),
    };
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT");
    format!("Bearer {token}")
}

impl TestServer {
    async fn start(mode: DeploymentMode) -> Self {
        Box::pin(Self::start_unboxed(mode)).await
    }

    async fn start_unboxed(mode: DeploymentMode) -> Self {
        let mut config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            deployment_mode: mode,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("ACP bind addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        if mode == DeploymentMode::MultiTenant {
            config.jwt_secret = Some(TEST_JWT_SECRET.to_string());
        }
        let mut state = MockServerDependencies::new(config.clone())
            .await
            .expect("mock deps")
            .into_state();
        let (publisher, source) = fleet_balance_channel();
        state.fleet_balance = Some(source);
        let ui = format!(
            "AhUiToken {}",
            state.ui_auth.mint(UiCredentialKind::GuiToken).expect("mint a GUI token")
        );
        let kept = state.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            let _ = bound.serve().await;
        });
        let server = Self {
            base_url,
            ui,
            state: kept,
            _publisher: publisher,
            handle,
        };
        let client = Client::new();
        let url = format!("{}/api/v1/healthz", server.base_url);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Ok(response) = client.get(&url).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(tokio::time::Instant::now() < deadline, "server not healthy");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        server
    }

    async fn get(&self, query: &str, authorization: &str) -> (StatusCode, Value) {
        let mut request = Client::new().get(format!(
            "{}{FLEET_BALANCE_HISTORY_PATH}{query}",
            self.base_url
        ));
        if !authorization.is_empty() {
            request = request.header(reqwest::header::AUTHORIZATION, authorization);
        }
        let response = request.send().await.expect("send");
        let status = response.status();
        let text = response.text().await.expect("body");
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }
}

/// The history schema, compiled.
fn schema() -> jsonschema::Validator {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/Schemas/fleet-balance-history.v1.schema.json");
    let schema: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("read schema"))
        .expect("schema JSON");
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .expect("compile the schema")
}

fn iso(at: DateTime<Utc>) -> String {
    url::form_urlencoded::byte_serialize(at.to_rfc3339().as_bytes()).collect()
}

/// Q1, Q2 and the schema over HTTP: a short step serves the raw samples
/// (`step_seconds` = the interval), a long one their aggregates; `pool`
/// defaults to `any`, another pool with no samples is empty; the waste of the
/// range is served; and every body is valid against the history schema.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_history_route_serves_raw_and_aggregated_steps() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    for (minute, state, compute) in [
        (0, BalanceState::Compute, 2.0),
        (5, BalanceState::Backlog, 4.0),
        (60, BalanceState::Compute, 6.0),
    ] {
        insert(&server.state, "any", &sample(minute, state, compute, None)).await;
    }
    {
        let mut tx = server.state.db.begin_tenant_tx(ORG).await.expect("tx");
        FleetBalanceHistory::record_waste(
            tx.as_mut(),
            ORG,
            &hour_events(
                "any",
                t(0),
                &[sample(5, BalanceState::Backlog, 4.0, None)],
                Duration::minutes(5),
            )[0],
        )
        .await
        .expect("waste");
        tx.commit().await.expect("commit");
    }
    let validator = schema();
    let range = format!("?from={}&to={}", iso(t(0)), iso(t(120)));

    let (status, raw) = server.get(&format!("{range}&step=60s"), &server.ui).await;
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert!(validator.is_valid(&raw), "{raw}");
    let raw: HistoryBody = serde_json::from_value(raw).expect("history");
    assert_eq!(raw.pool, "any");
    assert_eq!(
        raw.step_seconds, 300,
        "a shorter step serves the raw samples"
    );
    assert_eq!(raw.samples.len(), 3);
    assert_eq!(raw.waste.len(), 1);
    assert_eq!(raw.waste[0].kind, WasteKind::BacklogStarved);

    let (status, hourly) = server.get(&format!("{range}&step=1h&pool=any"), &server.ui).await;
    assert_eq!(status, StatusCode::OK, "{hourly}");
    assert!(validator.is_valid(&hourly), "{hourly}");
    let hourly: HistoryBody = serde_json::from_value(hourly).expect("history");
    assert_eq!(hourly.step_seconds, 3600);
    assert_eq!(hourly.samples.len(), 2);
    assert_eq!(hourly.samples[0].compute, 3.0);
    assert_eq!(
        hourly.samples[0].state,
        BalanceState::Backlog,
        "a tie goes to the latest"
    );

    let (status, mac) = server.get(&format!("{range}&pool=macos"), &server.ui).await;
    assert_eq!(status, StatusCode::OK, "{mac}");
    assert!(validator.is_valid(&mac), "{mac}");
    assert_eq!(mac["samples"], serde_json::json!([]));
    assert_eq!(
        mac["waste"],
        serde_json::json!([]),
        "the hour kinds of another pool"
    );
}

/// Q3 and Q9: the defaults (the last 24 hours, pool `any`), the refusals,
/// and the balance's authentication and visibility.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_history_route_defaults_refusals_and_access() {
    let server = TestServer::start(DeploymentMode::SingleUser).await;
    let before = Utc::now();
    let (status, body) = server.get("", &server.ui).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let body: HistoryBody = serde_json::from_value(body).expect("history");
    assert_eq!(body.pool, "any");
    assert_eq!(body.to - body.from, Duration::hours(24));
    assert!(body.to >= before);

    for query in [
        format!("?from={}&to={}", iso(t(60)), iso(t(0))),
        format!("?from={}&to={}", iso(t(0)), iso(t(0))),
        "?step=5x".to_string(),
        "?step=0m".to_string(),
        "?from=yesterday".to_string(),
        "?pool=".to_string(),
        "?pool=any&pool=macos".to_string(),
        format!(
            "?from={}&to={}&step=60s",
            iso(t(0)),
            iso(t(0) + Duration::days(40))
        ),
    ] {
        let (status, body) = server.get(&query, &server.ui).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(
            body["type"],
            "https://docs.agent-harbor.com/errors/fleet-balance/invalid-history-query",
            "{query}"
        );
    }
    let (status, _) = server.get("", "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a data endpoint");

    let hosted = TestServer::start(DeploymentMode::MultiTenant).await;
    let (status, body) = hosted.get("", &bearer(ORG_A, &[])).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        body["type"],
        "https://docs.agent-harbor.com/errors/fleet-balance/forbidden"
    );
    let (status, body) = hosted.get("", &bearer(ORG_A, &["admin"])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// The verifier's F7: the raw retention is 7 days. With `now` at half past
/// an hour, an hour whose samples are just over 7 days old is rolled up, and
/// one just under 7 days old stays raw.
#[tokio::test]
async fn test_samples_stay_raw_for_seven_days() {
    let state = state().await;
    let now = t(30) + Duration::days(30);
    let over = now - Duration::days(7) - Duration::hours(1);
    let under = now - Duration::days(7) + Duration::hours(1);
    for at in [over, under] {
        let mut s = sample(0, BalanceState::Compute, 1.0, None);
        s.at = at;
        insert(&state, "any", &s).await;
    }
    let report = maintain(
        &state.db,
        ORG,
        Duration::minutes(5),
        now,
        Duration::days(400),
        &BurnPriors::default(),
    )
    .await
    .expect("maintain");
    assert_eq!(
        (report.rolled_up_hours, report.removed_samples),
        (1, 1),
        "{report:?}"
    );
    let mut tx = state.db.begin_tenant_tx(ORG).await.expect("tx");
    let raw = FleetBalanceHistory::samples(tx.as_mut(), ORG, "any", "", "~")
        .await
        .expect("samples");
    assert_eq!(raw.len(), 1);
    assert_eq!(
        raw[0].at,
        under.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
    );
}
