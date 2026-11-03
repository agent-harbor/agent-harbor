// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every failure of the hub has its reason (milestone AL40 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Failure modes" and "The `view`
//! object").
//!
//! The reader reads a real `ah-rest-server` hub (`RestHarness`, bound to a
//! loopback port, with a real database and API-key authentication) through
//! its production transport (`RestHubTransport` over `ah_rest_client`), and
//! falls back to the device daemon's own local copy
//! (`ah_rest_server::account_limits::relay::DaemonLocalCopy`) over a real
//! SQLite database. Readings are recorded through the real store.
//!
//! # Mocks
//!
//! One stand-in: a loopback listener that accepts a connection and never
//! answers, for the hub that does not answer within `hub-timeout`. A real
//! server cannot be made to accept and then stay silent deterministically
//! (external determinism). Everything else is real: an unused port for the
//! unreachable hub, a real hub restarted without the reader's key for the
//! revoked key, and the real hub under a path it does not serve for the
//! server without the routes. Every account, device and key is an invented
//! fixture.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_account_limits::{
    LimitProvider, LimitSource, ObservationId, ResetBasis, WindowKind, WindowObservation,
    WindowStatus, WindowValues,
};
use ah_account_limits_hub::{
    HubChoice, HubResolution, HubTarget, HubViewReader, ReadError, ReadMode, ReaderSettings,
    RestHubTransport, Viewed,
};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, PoolConfig};
use ah_rest_api_contract::{
    AccountLimitHistoryQuery, AccountLimitsList, AccountLimitsQuery, AccountLimitsSyncStatus,
    AccountLimitsView, view_origin, view_reason, view_scope,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::ServerConfig;
use ah_rest_server::account_limits::manual::ManualRefresh;
use ah_rest_server::account_limits::relay::DaemonLocalCopy;
use ah_rest_server::account_limits::sync::SyncStatusHandle;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;

const HUB_KEY: &str = "al40-invented-hub-key-7c1e";
const HUB_ACCOUNT: &str = "claude:al40-hub-only";
const LOCAL_ACCOUNT: &str = "claude:al40-local-only";
const LOCAL_DEVICE: &str = "a40d0000000000000000000000000001";
const HUB_DEVICE: &str = "a40e0000000000000000000000000002";
const HUB_TIMEOUT: Duration = Duration::from_millis(1500);

/// The reasons a view may carry: a fixed vocabulary, never response text.
const REASONS: [&str; 7] = [
    view_reason::UNREACHABLE,
    view_reason::TIMEOUT,
    view_reason::REFUSED,
    view_reason::UNAVAILABLE,
    view_reason::UNSUPPORTED,
    view_reason::FORCED_LOCAL,
    view_reason::NOT_CONFIGURED,
];

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A per-test log of what was observed; its path is in every failure.
struct Log {
    path: std::path::PathBuf,
    lines: Vec<String>,
}

impl Log {
    fn new(name: &str) -> Self {
        Self {
            path: std::env::temp_dir().join(format!("ah-al40-{name}-{}.log", std::process::id())),
            lines: Vec::new(),
        }
    }
    fn note(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
    fn at(&self) -> String {
        format!("(log: {})", self.path.display())
    }
}

fn reading(device: &str, account: &str, used_percent: f64, seed: &str) -> WindowObservation {
    let observed = now_ms() - 60_000;
    WindowObservation {
        values: WindowValues {
            account_id: account.to_string(),
            agent: "claude".to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: WindowKind::Rolling5h,
            scope: String::new(),
            label: None,
            used_percent: Some(used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(observed + 3_600_000),
            window_seconds: None,
            observed_at_ms: observed,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: device.to_string(),
            observation_id: ObservationId::derived(observed, seed.as_bytes()),
        },
        observed_at_raw_ms: observed,
        reset_basis: ResetBasis::Absolute,
    }
}

async fn record(db: &Database, observation: &WindowObservation) {
    AccountLimitStore::new(db.pool())
        .record_observation(DEFAULT_TENANT_ID, observation, None, now_ms())
        .await
        .expect("record an observation");
}

fn hub_config(keys: &[(&str, &str)]) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        named_api_keys: Some(
            ah_rest_server::auth::NamedApiKeys::new(
                keys.iter().map(|(name, key)| (name.to_string(), key.to_string())),
            )
            .expect("named keys"),
        ),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
}

/// The device side: a real daemon database holding this device's reading,
/// and a sync status that merged with the hub a minute ago.
struct Device {
    local: Arc<DaemonLocalCopy>,
    _dir: tempfile::TempDir,
}

async fn device() -> Device {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Arc::new(
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the device database"),
    );
    record(&db, &reading(LOCAL_DEVICE, LOCAL_ACCOUNT, 12.0, "local")).await;
    let sync = SyncStatusHandle::default();
    sync.publish(
        AccountLimitsSyncStatus {
            state: "connected".to_string(),
            server: Some("hub-a".to_string()),
            last_sync_at_ms: Some(now_ms() - 60_000),
            unreachable_since_ms: None,
            reason: None,
        },
        now_ms(),
    );
    Device {
        local: Arc::new(DaemonLocalCopy::new(
            db,
            None,
            Some(LOCAL_DEVICE.to_string()),
            ManualRefresh::default(),
            sync,
        )),
        _dir: dir,
    }
}

fn settings() -> ReaderSettings {
    ReaderSettings {
        hub_timeout: HUB_TIMEOUT,
        fallback_max_age: Duration::from_secs(3600),
    }
}

/// A reader of the hub at `url` presenting `key`, falling back to `device`.
fn reader_of(url: &str, key: &str, device: &Device) -> HubViewReader {
    let client = RestClient::from_url(url, AuthConfig::with_api_key(key)).expect("client");
    let target = HubTarget {
        name: "hub-a".to_string(),
        identity: url.to_string(),
        transport: Arc::new(RestHubTransport::new(client).expect("transport")),
    };
    reader_with(HubChoice::Hub(target), device)
}

fn reader_with(choice: HubChoice, device: &Device) -> HubViewReader {
    let resolution = HubResolution {
        choice,
        settings: settings(),
    };
    HubViewReader::new(
        Arc::new(move || resolution.clone()),
        device.local.clone(),
        Arc::new(now_ms),
    )
}

fn has(list: &AccountLimitsList, account: &str) -> bool {
    list.accounts.iter().any(|a| a.account_id == account)
}

/// The fallback holds the local copy, marked with `reason` and nothing else
/// a hub could have said.
fn assert_fallback(list: &Viewed<AccountLimitsList>, reason: &str, log: &Log) {
    let view = list.view();
    assert_eq!(
        view.origin,
        view_origin::LOCAL_FALLBACK,
        "{view:?} {}",
        log.at()
    );
    assert_eq!(
        view.reason.as_deref(),
        Some(reason),
        "{view:?} {}",
        log.at()
    );
    assert_eq!(view.hub.as_deref(), Some("hub-a"));
    assert!(view.hub_unreachable_since_ms.is_some(), "{view:?}");
    assert_eq!(view.scope.as_deref(), Some(view_scope::FLEET));
    assert!(has(list.value(), LOCAL_ACCOUNT) && !has(list.value(), HUB_ACCOUNT));
    assert_vocabulary(view);
}

/// No `view` carries response text: its reason is from the vocabulary, and
/// its encoding holds none of the hub's words.
fn assert_vocabulary(view: &AccountLimitsView) {
    if let Some(reason) = &view.reason {
        assert!(REASONS.contains(&reason.as_str()), "{reason}");
    }
    let encoded = serde_json::to_string(view).expect("encode").to_lowercase();
    for text in [
        "unauthorized",
        "not found",
        "data-auth",
        "problem",
        "error",
        "html",
        HUB_KEY,
    ] {
        assert!(!encoded.contains(text), "{encoded}");
    }
}

#[tokio::test]
async fn e2e_al40_every_failure_has_its_reason() {
    let mut log = Log::new("every-failure-has-its-reason");
    let device = device().await;
    let hub = RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        hub_config(&[("workstation-b", HUB_KEY)]),
    )
    .await;
    record(&hub.db, &reading(HUB_DEVICE, HUB_ACCOUNT, 34.0, "hub")).await;
    let query = AccountLimitsQuery::default();

    // The hub answers: its list, marked `hub` with its catalog name.
    let reader = reader_of(&hub.rest_url, HUB_KEY, &device);
    let list = reader.list(&query, ReadMode::Hub).await.expect("the hub's list");
    log.note(format!("hub: {:?}", list.view()));
    assert_eq!(list.view().origin, view_origin::HUB, "{}", log.at());
    assert_eq!(list.view().hub.as_deref(), Some("hub-a"));
    assert!(list.view().as_of_ms.is_some());
    assert!(has(list.value(), HUB_ACCOUNT) && !has(list.value(), LOCAL_ACCOUNT));
    assert!(
        list.value().sync_status.is_none(),
        "the hub's own sync status is dropped"
    );

    // A 404 for one account is the hub's answer, not a fallback.
    let missing = reader.account("claude:al40-nobody", ReadMode::Hub).await;
    log.note(format!("missing account: {missing:?}"));
    assert_eq!(
        missing.map(|_| ()),
        Err(ReadError::NotFound),
        "{}",
        log.at()
    );
    assert!(
        reader.outage().is_none(),
        "a 404 for one account is no outage"
    );
    // An account id whose encoded segment is a dot segment would resolve to
    // another route of the hub (`%2E%2E` is `..`), and a path too long for a
    // server would be refused by it: both are refused before the hub is
    // asked, as the caller's error, and start no outage.
    for id in ["..", ".", ""] {
        let missing = reader.account(id, ReadMode::Hub).await;
        log.note(format!("account {id:?}: {missing:?}"));
        assert_eq!(missing.map(|_| ()), Err(ReadError::NotFound), "{id:?}");
        let history = reader.history(id, &AccountLimitHistoryQuery::default(), ReadMode::Hub).await;
        assert_eq!(history.map(|_| ()), Err(ReadError::NotFound), "{id:?}");
        assert!(
            reader.outage().is_none(),
            "{id:?}: a malformed account id is no outage {}",
            log.at()
        );
    }
    let long = AccountLimitsQuery {
        provider: Some("p".repeat(ah_account_limits_hub::MAX_HUB_PATH_BYTES)),
        ..AccountLimitsQuery::default()
    };
    assert!(matches!(
        reader.list(&long, ReadMode::Hub).await,
        Err(ReadError::BadRequest(_))
    ));
    assert!(HubViewReader::check_events_query(&long).is_err());
    assert!(HubViewReader::check_events_query(&query).is_ok());
    assert!(reader.outage().is_none(), "an overlong query is no outage");
    let account = reader.account(HUB_ACCOUNT, ReadMode::Hub).await.expect("one account");
    assert_eq!(account.view().origin, view_origin::HUB);
    let history = reader
        .history(
            HUB_ACCOUNT,
            &AccountLimitHistoryQuery {
                window_kind: Some("rolling_5h".to_string()),
                ..AccountLimitHistoryQuery::default()
            },
            ReadMode::Hub,
        )
        .await
        .expect("the hub's history");
    assert_eq!(history.view().origin, view_origin::HUB);
    assert!(history.value().rows.iter().all(|row| row.device_id == HUB_DEVICE));

    // The local copy on request.
    let local = reader.list(&query, ReadMode::Local).await.expect("the local copy");
    log.note(format!("forced local: {:?}", local.view()));
    assert_eq!(local.view().origin, view_origin::LOCAL);
    assert_eq!(
        local.view().reason.as_deref(),
        Some(view_reason::FORCED_LOCAL)
    );
    assert!(has(local.value(), LOCAL_ACCOUNT) && !has(local.value(), HUB_ACCOUNT));
    assert_vocabulary(local.view());

    // No hub configured.
    let none = reader_with(HubChoice::NotConfigured, &device);
    let only = none.list(&query, ReadMode::Hub).await.expect("the local store");
    log.note(format!("no hub: {:?}", only.view()));
    assert_eq!(only.view().origin, view_origin::LOCAL_ONLY);
    assert_eq!(
        only.view().reason.as_deref(),
        Some(view_reason::NOT_CONFIGURED)
    );
    assert_eq!(only.view().hub, None);
    assert_vocabulary(only.view());

    // A server without the routes: the real hub, under a path it does not
    // serve.
    let elsewhere = reader_of(&format!("{}/not-a-hub/", hub.rest_url), HUB_KEY, &device);
    let list = elsewhere.list(&query, ReadMode::Hub).await.expect("the fallback");
    log.note(format!("no routes: {:?}", list.view()));
    assert_fallback(&list, view_reason::UNSUPPORTED, &log);

    // Unreachable: a port nothing listens on.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("address").port()
    };
    let gone = reader_of(&format!("http://127.0.0.1:{port}"), HUB_KEY, &device);
    let list = gone.list(&query, ReadMode::Hub).await.expect("the fallback");
    log.note(format!("unreachable: {:?}", list.view()));
    assert_fallback(&list, view_reason::UNREACHABLE, &log);

    // A hub that accepts and never answers: `timeout` after `hub-timeout`,
    // and the second read is served at once.
    let stall = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let stall_url = format!("http://{}", stall.local_addr().expect("address"));
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = stall.accept().await {
            open.push(socket);
        }
    });
    let stalled = reader_of(&stall_url, HUB_KEY, &device);
    let started = Instant::now();
    let list = stalled.list(&query, ReadMode::Hub).await.expect("the fallback");
    let waited = started.elapsed();
    log.note(format!("stalled after {waited:?}: {:?}", list.view()));
    assert_fallback(&list, view_reason::TIMEOUT, &log);
    assert!(
        waited >= HUB_TIMEOUT && waited < HUB_TIMEOUT + Duration::from_secs(2),
        "{waited:?} {}",
        log.at()
    );
    let started = Instant::now();
    let again = stalled.list(&query, ReadMode::Hub).await.expect("the fallback");
    let waited = started.elapsed();
    log.note(format!("second read after {waited:?}"));
    assert!(
        waited < Duration::from_millis(500),
        "{waited:?} {}",
        log.at()
    );
    assert_eq!(
        again.view().hub_unreachable_since_ms,
        list.view().hub_unreachable_since_ms
    );
    held.abort();

    // A revoked key: the same hub, restarted over its database without the
    // key the reader presents.
    let database = Arc::clone(&hub.db);
    hub.shutdown();
    let restarted = RestHarness::start_with_config_and_database(
        Arc::new(TestTaskController::new()),
        hub_config(&[("another-client", "al40-invented-other-key-55d2")]),
        database,
    )
    .await;
    let revoked = reader_of(&restarted.rest_url, HUB_KEY, &device);
    let list = revoked.list(&query, ReadMode::Hub).await.expect("the fallback");
    log.note(format!("revoked: {:?}", list.view()));
    assert_fallback(&list, view_reason::REFUSED, &log);
    // The stream of a reader whose hub refuses: a snapshot of the local copy,
    // marked.
    let mut events = revoked.events(query.clone(), ReadMode::Hub);
    let frame = tokio::time::timeout(
        Duration::from_secs(10),
        futures::StreamExt::next(&mut events),
    )
    .await
    .expect("a frame")
    .expect("the stream goes on");
    match frame {
        ah_account_limits_hub::StreamFrame::Snapshot(snapshot) => {
            assert_fallback(&snapshot, view_reason::REFUSED, &log)
        }
        other => panic!("{other:?} {}", log.at()),
    }
    restarted.shutdown();
}
