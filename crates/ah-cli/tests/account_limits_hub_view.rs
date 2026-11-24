// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's view is complete (milestone AL39 of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Hub as the source of truth, "Push:
//! every collection point to the hub"): each device daemon pushes its
//! credential facts, its registry's accounts (the roster) and its collector
//! state beside its windows, the hub lists the union of the rosters with
//! every device's facts and status, and a reading recorded on a device
//! reaches the hub on the write, not on the next round.
//!
//! And every surface reads it (milestone AL40; spec § "Pull: every display
//! surface from the hub", "The local fallback copy", "Failure modes"): a
//! device daemon's `GET /api/v1/account-limits*` routes relay the hub's view,
//! read with the daemon's GUI token as the Electron app reads them; when the
//! hub is stopped they answer the daemon's local copy, marked
//! `local_fallback`, and when it comes back the hub's view again; a manual
//! refresh is followed by `refresh_pushed` once the hub has its rows.
//!
//! Every test runs the real `ah` binary as separate processes on 127.0.0.1,
//! each in a namespace of its own (`common/account_limits_fleet.rs`, shared
//! with the AL16 tests): a hub (`ah server start`, SQLite) with named
//! per-client API keys, and workstation daemons (`ah server start
//! --no-access-point-loop`) that catalog it and synchronize with it. Each
//! workstation's registry is written before it starts, so the daemon derives
//! its credential facts from it (AL6) as it would on a workstation; readings
//! and collector rows are recorded directly through the daemon's store, as
//! the proxy's sink (a) and the scheduler write them, so no provider is
//! called. The hub's list is read with `GET /api/v1/account-limits` and a
//! workstation's key, a daemon's with `ah credentials status --json`.
//!
//! The test lives in `ah-cli` for the reason `account_limits_sync.rs` does:
//! the daemon runtime that starts the sync worker is here, and only this
//! package's tests get the freshly built `test-support` `ah`
//! (`CARGO_BIN_EXE_ah`), whose two AL39 switches the tests use: the sync
//! round period (`ROUND_PERIOD_OVERRIDE_ENV`) and a hub that ignores the new
//! batch members, as one older than AL39 does
//! (`HUB_IGNORES_BATCH_MEMBERS_ENV`).
//!
//! # Mocks
//!
//! None of the components under test is replaced: real processes, real
//! databases, real HTTP. `e2e_al39_pushed_members_carry_no_secret` places a
//! byte-recording TCP relay between a daemon and the hub, so the batches the
//! daemon actually sent can be scanned; it forwards every byte unchanged in
//! both directions and answers nothing itself (justification: the batches
//! travel inside the daemon process, and the only place to read them as sent
//! is the wire). The AL40 refresh test calls the provider through the real
//! Anthropic usage collector, at `ah-cred-test-server` standing in for
//! `api.anthropic.com` (spec § Tests and fixtures: no real accounts, external
//! determinism, blast radius). Every account, device id, key and secret is
//! an invented fixture.

#![cfg(unix)]

#[path = "common/account_limits_fleet.rs"]
mod account_limits_fleet;
#[path = "common/private_daemon.rs"]
mod private_daemon;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use account_limits_fleet::{
    Hub, Node, credentials_of, now_ms, reading, record, start_as_workstation, start_workstation,
    wait_until, wait_until_within, workstation_config,
};
use ah_account_limits::{CollectorOutcome, ResetBasis, WindowKind};
use ah_credentials::{Account, AgentSoftware, kind::CredentialKind};
use ah_local_db::{AccountLimitStore, CollectorStateRow, DEFAULT_TENANT_ID};
use ah_rest_api_contract::{AccountCredentialSummary, AccountLimits, AccountLimitsList};
use chrono::{TimeZone as _, Utc};

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// The invented per-workstation API keys.
const KEY_A: &str = "al39-invented-key-workstation-a-2b7e";
const KEY_B: &str = "al39-invented-key-workstation-b-90c4";
/// The invented device ids.
const DEVICE_A: &str = "a39a0000000000000000000000000001";
const DEVICE_B: &str = "a39b0000000000000000000000000002";

/// The collector row recorded on daemon A.
const COLLECTOR: &str = "anthropic.oauth_usage";

fn keys() -> [(&'static str, &'static str); 2] {
    [("workstation-a", KEY_A), ("workstation-b", KEY_B)]
}

/// A Claude account created at `created_ms`.
fn claude(name: &str, created_ms: i64) -> Account {
    let mut account = Account::new(name.to_string(), AgentSoftware::Claude);
    account.created = Utc.timestamp_millis_opt(created_ms).single().expect("a time");
    account
}

/// Give `account` of the namespace `home` an invented setup token (a
/// long-lived issued token) that expires at `expires_ms`: what AL6 derives
/// as a `long-lived-issued-token` with that issued-token expiry. Written
/// before the daemon starts, as a workstation holds it.
async fn give_setup_token(home: &std::path::Path, account: &Account, expires_ms: i64) {
    let expires = Utc.timestamp_millis_opt(expires_ms).single().expect("a time");
    ah_credentials::storage::write_account_credentials(
        &credentials_of(home),
        account,
        &serde_json::json!({
            "CLAUDE_CODE_OAUTH_TOKEN": "al39-invented-setup-token-not-a-secret",
            "token_kind": "setup-token",
            "expires_at": expires.to_rfc3339()
        }),
        None,
        None,
    )
    .await
    .expect("write the setup token fixture");
}

fn account<'a>(list: &'a AccountLimitsList, account_id: &str) -> Option<&'a AccountLimits> {
    list.accounts.iter().find(|account| account.account_id == account_id)
}

fn account_ids(list: &AccountLimitsList) -> Vec<String> {
    let mut ids: Vec<String> =
        list.accounts.iter().map(|account| account.account_id.clone()).collect();
    ids.sort();
    ids
}

/// The devices whose facts `account` lists.
fn fact_devices(account: &AccountLimits) -> Vec<String> {
    let mut devices: Vec<String> =
        account.credentials.iter().map(|facts| facts.device_id.clone()).collect();
    devices.sort();
    devices
}

/// Record a collector row of `account_id` into `node`'s database, as the
/// refresh scheduler writes one after a run.
async fn record_collector(node: &Node, account_id: &str, now: i64) {
    let database = node.database().await;
    AccountLimitStore::new(database.pool())
        .upsert_collector_state(
            DEFAULT_TENANT_ID,
            &CollectorStateRow {
                account_id: account_id.to_string(),
                collector: COLLECTOR.to_string(),
                next_due_at_ms: Some(now + 30 * MINUTE_MS),
                last_attempt_at_ms: Some(now - MINUTE_MS),
                last_success_at_ms: Some(now - MINUTE_MS),
                consecutive_failures: 0,
                backoff_until_ms: None,
                last_outcome: Some(CollectorOutcome::Ok),
                last_error_code: None,
                updated_at_ms: now,
                refused_requests: Vec::new(),
                last_variant: Some("v1".to_string()),
                exercise: Default::default(),
            },
        )
        .await
        .expect("record a collector row");
}

/// A reading of `account_id` observed now by `device`, unique by `seed`.
fn fresh_reading(
    device: &str,
    account_id: &str,
    used: f64,
    seed: &str,
) -> ah_account_limits::WindowObservation {
    let now = now_ms();
    reading(
        device,
        account_id,
        WindowKind::Rolling5h,
        used,
        now - 1_000,
        now + 2 * HOUR_MS,
        ResetBasis::Absolute,
        seed,
    )
}

/// Whether the hub lists a window of `account_id` with `used` percent.
fn hub_lists_reading(list: &AccountLimitsList, account_id: &str, used: f64) -> bool {
    account(list, account_id).is_some_and(|account| {
        account
            .windows
            .iter()
            .any(|window| window.used_percent.is_some_and(|value| (value - used).abs() < 1e-9))
    })
}

/// AL39: two daemons push their facts, rosters and status. The hub lists
/// exactly the union of the rosters (not an account it holds rows for that
/// no roster names), `fresh-b` with no windows and its roster's creation
/// time, both devices' facts each with its device, A's collector with A's
/// device, and a credential summary computed over both devices' facts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al39_facts_roster_and_device_status_reach_the_hub() {
    let now = now_ms();
    let created_a = now - 30 * DAY_MS;
    let created_b = now - 60 * DAY_MS;
    let created_fresh = now - 2 * DAY_MS;
    // Whole seconds: the credential states its expiry in RFC 3339.
    let setup_expiry = (now + 355 * DAY_MS) / 1000 * 1000;
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    // An account the hub holds rows for that no device's registry names any
    // more: listed only while no roster has reached the hub.
    {
        let database = hub.node.database().await;
        AccountLimitStore::new(database.pool())
            .record_observation(
                DEFAULT_TENANT_ID,
                &fresh_reading(
                    "a39c0000000000000000000000000003",
                    "claude:retired-z",
                    9.0,
                    "z",
                ),
                Some(1),
                now,
            )
            .await
            .expect("record the retired account's row");
    }
    let work_a = claude("work-a", created_a);
    let mut a = Node::new(
        "al39-a-",
        &workstation_config(&hub.url(), KEY_A),
        vec![work_a.clone(), claude("fresh-b", created_fresh)],
    )
    .await;
    give_setup_token(a.home(), &work_a, setup_expiry).await;
    start_as_workstation(&mut a, DEVICE_A, 0, &[]).await;
    // B holds work-a as an OAuth login (`rotating-token`).
    let work_a_on_b = claude("work-a", created_b);
    let mut b = Node::new(
        "al39-b-",
        &workstation_config(&hub.url(), KEY_B),
        vec![work_a_on_b.clone()],
    )
    .await;
    ah_credentials::storage::write_account_credentials(
        &credentials_of(b.home()),
        &work_a_on_b,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": "al39-invented-oauth-access-not-a-secret",
            "refreshToken": "al39-invented-oauth-refresh-not-a-secret",
            "expiresAt": now + 6 * HOUR_MS
        }}),
        None,
        None,
    )
    .await
    .expect("write the OAuth fixture");
    start_as_workstation(&mut b, DEVICE_B, 0, &[]).await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 17.0, "a-5h"),
        now,
    )
    .await;
    record_collector(&a, "claude:work-a", now).await;

    wait_until(
        "the hub lists both devices' facts, rosters and status",
        &[&hub.node, &a, &b],
        || async {
            let list = hub.list(KEY_A).await;
            // A's collector row, not just any row of that collector: B holds
            // work-a too, and its scheduler's first (stale) turn at start-up
            // pushes B's own `anthropic.oauth_usage` row, which may reach
            // the hub before A's status does.
            account(&list, "claude:work-a").is_some_and(|work_a| {
                fact_devices(work_a) == [DEVICE_A, DEVICE_B]
                    && !work_a.windows.is_empty()
                    && work_a.collectors.iter().any(|collector| {
                        collector.collector == COLLECTOR
                            && collector.device_id.as_deref() == Some(DEVICE_A)
                    })
            }) && account(&list, "claude:fresh-b").is_some()
        },
    )
    .await;
    let list = hub.list(KEY_A).await;

    assert_eq!(
        account_ids(&list),
        ["claude:fresh-b", "claude:work-a"],
        "exactly the union of the rosters"
    );
    let fresh = account(&list, "claude:fresh-b").expect("fresh-b");
    assert!(fresh.windows.is_empty(), "no data yet: {fresh:?}");
    assert_eq!(
        fresh.created_at_ms,
        Some(created_fresh),
        "fresh-b's creation time comes from A's roster"
    );
    let work_a = account(&list, "claude:work-a").expect("work-a");
    assert_eq!(
        work_a.created_at_ms,
        Some(created_b),
        "the earliest creation time any roster states"
    );
    let facts_a = work_a
        .credentials
        .iter()
        .find(|facts| facts.device_id == DEVICE_A)
        .expect("A's facts");
    assert_eq!(
        facts_a.credential_kind.as_deref(),
        Some("long-lived-issued-token")
    );
    assert_eq!(facts_a.issued_token_expires_at_ms, Some(setup_expiry));
    let facts_b = work_a
        .credentials
        .iter()
        .find(|facts| facts.device_id == DEVICE_B)
        .expect("B's facts");
    assert_eq!(facts_b.credential_kind.as_deref(), Some("rotating-token"));
    let collector = work_a
        .collectors
        .iter()
        .find(|collector| collector.collector == COLLECTOR)
        .expect("A's collector");
    assert_eq!(collector.device_id.as_deref(), Some(DEVICE_A));
    assert_eq!(collector.last_outcome.as_deref(), Some("ok"));
    assert_eq!(collector.last_variant.as_deref(), Some("v1"));
    let summary = work_a.credential_summary.as_ref().expect("a summary");
    assert_eq!(
        *summary,
        AccountCredentialSummary::of(&work_a.agent, &work_a.credentials),
        "the summary is computed over both devices' facts"
    );
    assert!(
        [DEVICE_A, DEVICE_B].contains(&summary.agent_credential.device_id.as_deref().unwrap_or("")),
        "{summary:?}"
    );
    assert!(list.sync_status.is_none(), "a hub synchronizes with no one");
    // Each daemon says its hub stores everything it pushes. A daemon says
    // `connecting` until its first round has pulled, which the hub's list can
    // show the round's pushes before, so wait for the round's end.
    wait_until(
        "both daemons finished a round",
        &[&hub.node, &a, &b],
        || async {
            let mut connected = true;
            for node in [&a, &b] {
                connected &=
                    node.list().await.sync_status.is_some_and(|status| status.state == "connected");
            }
            connected
        },
    )
    .await;
    for node in [&a, &b] {
        let status = node.list().await.sync_status.expect("a daemon's sync status");
        assert_eq!(status.state, "connected", "{status:?}");
        assert_eq!(status.reason, None, "{status:?}");
    }
}

/// No test daemon reaches a real provider (spec § Tests and fixtures): the
/// AL39 situation of daemon B, whose registry holds an invented OAuth login
/// no collection has seen, so its scheduler's first, stale turn at start-up
/// calls `anthropic.oauth_usage`. That call lands on the node's loopback
/// provider sink (`ProviderSink`, which every collector's base-URL override
/// names) and goes nowhere else. The harness has already checked that the
/// daemon logged that it confines its collectors to loopback
/// (`AH_ACCOUNT_LIMITS_TEST_LOOPBACK_ONLY`), the guard that holds even when the
/// `ah` at `CARGO_BIN_EXE_ah` is a build without `test-support`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_stale_accounts_refresh_lands_on_the_loopback_sink() {
    let now = now_ms();
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let work_a = claude("work-a", now - DAY_MS);
    let mut b = Node::new(
        "alsink-b-",
        &workstation_config(&hub.url(), KEY_B),
        vec![work_a.clone()],
    )
    .await;
    ah_credentials::storage::write_account_credentials(
        &credentials_of(b.home()),
        &work_a,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": "alsink-invented-oauth-access-not-a-secret",
            "refreshToken": "alsink-invented-oauth-refresh-not-a-secret",
            "expiresAt": now + 6 * HOUR_MS
        }}),
        None,
        None,
    )
    .await
    .expect("write the OAuth fixture");
    start_as_workstation(&mut b, DEVICE_B, 0, &[]).await;

    wait_until(
        "B's start-up refresh of work-a reaches its provider sink",
        &[&hub.node, &b],
        || async { b.sink.requests().iter().any(|request| request == "GET /api/oauth/usage") },
    )
    .await;
    assert!(
        hub.node.sink.requests().is_empty(),
        "the hub runs no refresh scheduler and calls no provider: {:?}",
        hub.node.sink.requests()
    );
}

/// AL39, push on write: with the round raised to 60 s, a reading recorded on
/// daemon A is on the hub within 2 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al39_a_reading_reaches_the_hub_on_write_not_on_the_round() {
    let now = now_ms();
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al39-w-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        vec![claude("work-a", now - DAY_MS)],
        &[(
            ah_account_limits::sync_test_support::ROUND_PERIOD_OVERRIDE_ENV,
            "60000",
        )],
    )
    .await;
    // The first round runs when the daemon starts; it has run once the
    // hub lists A's roster. The next is a minute away.
    wait_until(
        "the first round reached the hub",
        &[&hub.node, &a],
        || async { account(&hub.list(KEY_A).await, "claude:work-a").is_some() },
    )
    .await;
    // Let the first round's own writes settle, so the wake-up below is the
    // reading's.
    tokio::time::sleep(Duration::from_secs(2)).await;

    let observation = fresh_reading(DEVICE_A, "claude:work-a", 42.5, "on-write");
    record(&a, &observation, now_ms()).await;
    let recorded_at = std::time::Instant::now();
    wait_until_within(
        "the reading is on the hub within 2 s of its write",
        Duration::from_secs(2),
        &[&hub.node, &a],
        || async { hub_lists_reading(&hub.list(KEY_A).await, "claude:work-a", 42.5) },
    )
    .await;
    assert!(recorded_at.elapsed() < Duration::from_secs(2));
}

/// AL39: against a hub that ignores the new members and acknowledges none
/// (one older than AL39), the daemon keeps pushing its windows, and says
/// `hub_partial`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al39_an_older_hub_is_told_apart() {
    let now = now_ms();
    // With no roster, a hub lists its own registry's accounts, as before AL39.
    let hub = Hub::start(
        &keys(),
        vec![claude("work-a", now - DAY_MS)],
        &[(
            ah_account_limits::sync_test_support::HUB_IGNORES_BATCH_MEMBERS_ENV,
            "1",
        )],
    )
    .await;
    let a = start_workstation(
        "al39-o-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        vec![claude("work-a", now - DAY_MS)],
        &[],
    )
    .await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 23.0, "old-hub-1"),
        now,
    )
    .await;
    wait_until(
        "the windows reach the older hub and the daemon says hub_partial",
        &[&hub.node, &a],
        || async {
            let on_hub = hub_lists_reading(&hub.list(KEY_A).await, "claude:work-a", 23.0);
            let status = a.list().await.sync_status;
            on_hub
                && status.as_ref().is_some_and(|status| {
                    status.state == "connected" && status.reason.as_deref() == Some("hub_partial")
                })
        },
    )
    .await;
    // A later reading still reaches it.
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 31.0, "old-hub-2"),
        now_ms(),
    )
    .await;
    wait_until(
        "a later window reaches the older hub",
        &[&hub.node, &a],
        || async { hub_lists_reading(&hub.list(KEY_A).await, "claude:work-a", 31.0) },
    )
    .await;
    // The older hub stored none of the members.
    let database = hub.node.database().await;
    let store = AccountLimitStore::new(database.pool());
    assert_eq!(
        store.roster_union(DEFAULT_TENANT_ID).await.expect("rosters"),
        None
    );
    assert!(
        store
            .device_statuses(DEFAULT_TENANT_ID, now_ms())
            .await
            .expect("statuses")
            .is_empty()
    );
    assert!(
        store
            .credential_facts(DEFAULT_TENANT_ID, None)
            .await
            .expect("facts")
            .iter()
            .all(|facts| facts.device_id != DEVICE_A),
        "no facts of A"
    );
    let status = a.list().await.sync_status.expect("A's sync status");
    assert_eq!(status.reason.as_deref(), Some("hub_partial"), "{status:?}");
}

// ---------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------

/// Invented secrets daemon A holds: an OAuth token pair in a credential file,
/// a browser session's cookie value, and a TOTP seed (Base32).
const TOKEN_MARKERS: [&str; 2] = [
    "sk-ant-oat01-AL39MARKER-access-7c1e",
    "sk-ant-ort01-AL39MARKER-refresh-4a90",
];
const COOKIE_MARKER: &str = "AL39MARKER-cookie-value-e5d2";
const TOTP_SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const FACTOR_PASSPHRASE: &str = "AL39MARKER-factor-passphrase";

fn secret_markers() -> Vec<&'static str> {
    let mut markers = TOKEN_MARKERS.to_vec();
    markers.extend([COOKIE_MARKER, TOTP_SEED, FACTOR_PASSPHRASE, "AL39MARKER"]);
    markers
}

/// Fail when `bytes` (named `what`) holds a secret marker.
fn assert_no_secret(what: &str, bytes: &[u8]) {
    for marker in secret_markers() {
        assert!(
            !bytes.windows(marker.len()).any(|window| window == marker.as_bytes()),
            "{what} holds secret material ({} bytes)",
            bytes.len()
        );
    }
}

/// A TCP relay on loopback that forwards every byte between its clients and
/// `upstream` unchanged, keeping a copy of both directions (module docs,
/// "Mocks").
struct RecordingRelay {
    port: u16,
    captured: Arc<Mutex<Vec<u8>>>,
    accept: tokio::task::JoinHandle<()>,
}

impl RecordingRelay {
    async fn start(upstream: u16) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the relay");
        let port = listener.local_addr().expect("the relay's address").port();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = captured.clone();
        let accept = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let sink = sink.clone();
                tokio::spawn(async move {
                    let Ok(server) = tokio::net::TcpStream::connect(("127.0.0.1", upstream)).await
                    else {
                        return;
                    };
                    let (client_read, client_write) = client.into_split();
                    let (server_read, server_write) = server.into_split();
                    let up = Self::pipe(client_read, server_write, sink.clone());
                    let down = Self::pipe(server_read, client_write, sink);
                    let _ = tokio::join!(up, down);
                });
            }
        });
        Self {
            port,
            captured,
            accept,
        }
    }

    async fn pipe(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        sink: Arc<Mutex<Vec<u8>>>,
    ) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            let read = match from.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            sink.lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .extend_from_slice(&buffer[..read]);
            if to.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
        let _ = to.shutdown().await;
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn captured(&self) -> Vec<u8> {
        self.captured.lock().unwrap_or_else(|poison| poison.into_inner()).clone()
    }
}

impl Drop for RecordingRelay {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

/// Read the hub's SSE stream for `within`, returning every byte received.
async fn read_events(hub_url: String, key: &str, within: Duration) -> Vec<u8> {
    let mut response = reqwest::Client::new()
        .get(format!("{hub_url}/api/v1/account-limits/events"))
        .header("Authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("open the hub's stream");
    assert!(
        response.status().is_success(),
        "the hub's stream: {}",
        response.status()
    );
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + within;
    while let Ok(Ok(Some(chunk))) = tokio::time::timeout_at(deadline, response.chunk()).await {
        frames.extend_from_slice(&chunk);
    }
    frames
}

/// AL39 / AL-AREQ6: seeded secret byte strings (tokens in a credential file,
/// a browser session's cookie value, a TOTP seed) appear in no batch daemon A
/// sent, no hub response, no SSE frame, no executor report built from the
/// same facts, and not in the hub's database.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al39_pushed_members_carry_no_secret() {
    let now = now_ms();
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let relay = RecordingRelay::start(hub.port).await;
    // The hub's stream from before A's first push.
    let events = tokio::spawn(read_events(hub.url(), KEY_A, Duration::from_secs(25)));

    let mut browser = claude("browser-c", now - DAY_MS);
    browser.credential_kind = Some(CredentialKind::BrowserSession);
    let work_a = claude("work-a", now - DAY_MS);
    let mut a = Node::new(
        "al39-s-",
        &workstation_config(&relay.url(), KEY_A),
        vec![work_a.clone(), browser.clone()],
    )
    .await;
    // The secrets, written before the daemon first derives its facts.
    let credentials = credentials_of(a.home());
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &work_a,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": TOKEN_MARKERS[0],
            "refreshToken": TOKEN_MARKERS[1],
            "expiresAt": now + 7 * HOUR_MS,
            "subscriptionType": "max"
        }}),
        None,
        None,
    )
    .await
    .expect("write the token fixture");
    ah_credentials::storage::write_account_credentials(
        &credentials,
        &browser,
        &serde_json::json!({"cookies": [{
            "name": "session",
            "value": COOKIE_MARKER,
            "expires": (now + 2 * DAY_MS) / 1000
        }]}),
        None,
        None,
    )
    .await
    .expect("write the cookie fixture");
    ah_credentials::two_factor::VaultTwoFactorStore::new(credentials, FACTOR_PASSPHRASE)
        .enroll_totp("work-a", "phone", TOTP_SEED)
        .await
        .expect("enroll the factor fixture");
    start_as_workstation(&mut a, DEVICE_A, 0, &[]).await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 12.0, "secret-5h"),
        now,
    )
    .await;
    record_collector(&a, "claude:work-a", now).await;

    // Vacuity guard: the members did travel, the factor's label and the
    // browser session's expiry with them.
    wait_until(
        "the hub holds A's facts, factor, roster and status",
        &[&hub.node, &a],
        || async {
            let list = hub.list(KEY_A).await;
            let work_a_ready = account(&list, "claude:work-a").is_some_and(|account| {
                account.credentials.iter().any(|facts| {
                    facts.device_id == DEVICE_A
                        && facts.factors.iter().any(|factor| factor.label == "phone")
                }) && account.collectors.iter().any(|collector| collector.collector == COLLECTOR)
            });
            let browser_ready = account(&list, "claude:browser-c").is_some_and(|account| {
                account.credentials.iter().any(|facts| {
                    facts.device_id == DEVICE_A && facts.session_expires_at_ms.is_some()
                })
            });
            work_a_ready && browser_ready
        },
    )
    .await;

    let sent = relay.captured();
    let sent_text = String::from_utf8_lossy(&sent);
    for member in [
        "\"facts\"",
        "\"roster\"",
        "\"device_status\"",
        "\"phone\"",
        "browser-c",
    ] {
        assert!(
            sent_text.contains(member),
            "the captured batches carry {member}"
        );
    }
    assert_no_secret("a batch A sent, or the hub's answer", &sent);
    assert_no_secret("the hub's list", hub.list_body(KEY_A).await.as_bytes());
    for path in [
        "/api/v1/account-limits/claude%3Awork-a",
        "/api/v1/account-limits/claude%3Abrowser-c",
    ] {
        let body = reqwest::Client::new()
            .get(format!("{}{path}", hub.url()))
            .header("Authorization", format!("ApiKey {KEY_A}"))
            .send()
            .await
            .expect("reach the hub")
            .text()
            .await
            .expect("the hub's answer");
        assert!(body.contains("\"credentials\""), "{path}");
        assert_no_secret(path, body.as_bytes());
    }
    let frames = events.await.expect("the stream reader");
    assert!(
        String::from_utf8_lossy(&frames).contains("event: snapshot"),
        "the stream was read"
    );
    assert_no_secret("an SSE frame of the hub", &frames);

    // An executor's report carries what its sender builds from the stored
    // facts (`facts_upload_of`); built here from A's own facts.
    let database = a.database().await;
    let own_facts = AccountLimitStore::new(database.pool())
        .credential_facts(DEFAULT_TENANT_ID, None)
        .await
        .expect("A's facts");
    assert!(own_facts.iter().any(|facts| facts.device_id == DEVICE_A));
    let report = ah_executor_control_proto::ReportAccountLimitObservations {
        executor_id: "exec-al39-invented".to_string(),
        batch: serde_json::to_value(ah_rest_api_contract::AccountLimitObservationsBatch {
            sent_at_ms: now,
            observations: Vec::new(),
            refreshed: Vec::new(),
            facts: own_facts
                .iter()
                .filter(|facts| facts.device_id == DEVICE_A)
                .map(ah_rest_server::account_limits::sync::facts_upload_of)
                .collect(),
            roster: None,
            device_status: None,
            bindings: Vec::new(),
        })
        .expect("encode the report's batch"),
    };
    assert_no_secret(
        "an executor report",
        serde_json::to_string(&report).expect("encode the report").as_bytes(),
    );

    // And nothing reached the hub's database files.
    hub.node.stop();
    let mut scanned = std::fs::read(hub.node.home().join("daemon.sqlite"))
        .expect("the hub's database file is read");
    for suffix in ["-wal", "-shm"] {
        // These exist only while the database is not checkpointed.
        if let Ok(bytes) = std::fs::read(hub.node.home().join(format!("daemon.sqlite{suffix}"))) {
            scanned.extend_from_slice(&bytes);
        }
    }
    assert!(
        scanned.windows(b"browser-c".len()).any(|window| window == b"browser-c"),
        "vacuity: the scanned database files hold the pushed roster"
    );
    assert_no_secret("the hub's database files", &scanned);
}

// ===========================================================================
// Milestone AL40: the daemon's relay to the hub and the marked local fallback
// ===========================================================================

/// The catalog name the workstations give the hub (`workstation_config`).
const HUB_NAME: &str = "hub";

/// Whether `node`'s own database holds a window of `account_id` that
/// `device` observed at `used` percent: the local copy, not the hub.
async fn store_holds(node: &Node, device: &str, account_id: &str, used: f64) -> bool {
    let database = node.database().await;
    AccountLimitStore::new(database.pool())
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the local copy")
        .iter()
        .any(|row| {
            row.values.account_id == account_id
                && row.values.device_id == device
                && row.values.used_percent.is_some_and(|value| (value - used).abs() < 1e-9)
        })
}

/// Whether `list` holds a window of `account_id` that `device` observed at
/// `used` percent.
fn lists_device_reading(
    list: &AccountLimitsList,
    device: &str,
    account_id: &str,
    used: f64,
) -> bool {
    account(list, account_id).is_some_and(|account| {
        account.windows.iter().any(|window| {
            window.device_id == device
                && window.used_percent.is_some_and(|value| (value - used).abs() < 1e-9)
        })
    })
}

fn origin_of(list: &AccountLimitsList) -> Option<&str> {
    list.view.as_ref().map(|view| view.origin.as_str())
}

/// The hub and workstations A (`work-a`) and B (`work-a`, `work-b`), B
/// started with the extra environment `b_env`.
async fn al40_fleet(b_env: &[(&str, &str)]) -> (Hub, Node, Node) {
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al40-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        account_limits_fleet::claude_accounts(&["work-a"]),
        &[],
    )
    .await;
    let b = start_workstation(
        "al40-b-",
        &hub.url(),
        KEY_B,
        DEVICE_B,
        0,
        account_limits_fleet::claude_accounts(&["work-a", "work-b"]),
        b_env,
    )
    .await;
    (hub, a, b)
}

/// Record A's and B's readings and wait until B's local copy holds A's
/// (pulled) and B's daemon answers the hub's view holding both.
async fn al40_seeded(hub: &Hub, a: &Node, b: &Node, api: &account_limits_fleet::DaemonApi) {
    let now = now_ms();
    record(
        a,
        &fresh_reading(DEVICE_A, "claude:work-a", 44.0, "al40-a"),
        now,
    )
    .await;
    record(
        b,
        &fresh_reading(DEVICE_B, "claude:work-b", 22.0, "al40-b"),
        now,
    )
    .await;
    wait_until(
        "B's local copy holds A's reading",
        &[&hub.node, a, b],
        || async { store_holds(b, DEVICE_A, "claude:work-a", 44.0).await },
    )
    .await;
    wait_until(
        "B answers the hub's view holding both readings",
        &[&hub.node, a, b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && lists_device_reading(&list, DEVICE_A, "claude:work-a", 44.0)
                && lists_device_reading(&list, DEVICE_B, "claude:work-b", 22.0)
        },
    )
    .await;
}

/// AL40: daemon B's list is the hub's, marked `hub` with the catalog name;
/// a reading recorded on daemon A reaches B's answer and B's stream (as
/// `window_updated`) within 3 s, while B's own pull runs only every 60 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_the_daemon_list_is_the_hubs_view() {
    let round = [(
        ah_account_limits::sync_test_support::ROUND_PERIOD_OVERRIDE_ENV,
        "60000",
    )];
    let (hub, a, b) = al40_fleet(&round).await;
    let api = b.daemon_api().await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 21.0, "al40-b"),
        now_ms(),
    )
    .await;
    wait_until(
        "B answers the hub's view with both rosters",
        &[&hub.node, &a, &b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && account_ids(&list) == ["claude:work-a", "claude:work-b"]
                && lists_device_reading(&list, DEVICE_B, "claude:work-b", 21.0)
                && account_limits_fleet::listed(&list)
                    == account_limits_fleet::listed(&hub.list(KEY_B).await)
                && account_ids(&hub.list(KEY_B).await) == account_ids(&list)
        },
    )
    .await;
    let relayed = api.list().await;
    let direct = hub.list(KEY_B).await;
    let view = relayed.view.clone().expect("a view");
    assert_eq!(view.origin, "hub");
    assert_eq!(
        view.hub.as_deref(),
        Some(HUB_NAME),
        "the catalog name, never the URL"
    );
    assert!(view.reason.is_none() && view.hub_unreachable_since_ms.is_none());
    let hub_view = direct.view.clone().expect("the hub marks its own list");
    assert_eq!(hub_view.origin, "hub");
    assert_eq!(hub_view.hub, None, "a hub does not know its catalog name");
    // The same accounts, windows and facts; the times at which freshness is
    // computed differ, the stored values do not.
    assert_eq!(account_ids(&relayed), account_ids(&direct));
    assert_eq!(
        account_limits_fleet::listed(&relayed),
        account_limits_fleet::listed(&direct)
    );
    for direct_account in &direct.accounts {
        let relayed_account = account(&relayed, &direct_account.account_id).expect("relayed");
        assert_eq!(fact_devices(relayed_account), fact_devices(direct_account));
        assert_eq!(relayed_account.created_at_ms, direct_account.created_at_ms);
    }
    assert!(direct.sync_status.is_none());
    assert!(relayed.sync_status.is_some(), "B's own synchronization");

    let mut events = api.events().await;
    events
        .until(Duration::from_secs(20), |event, _| event == "snapshot")
        .await
        .expect("the stream's snapshot");
    let recorded_at = std::time::Instant::now();
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 63.0, "al40-a-63"),
        now_ms(),
    )
    .await;
    wait_until_within(
        "B's answer holds A's new reading",
        Duration::from_secs(3),
        &[&hub.node, &a, &b],
        || async { lists_device_reading(&api.list().await, DEVICE_A, "claude:work-a", 63.0) },
    )
    .await;
    let left = Duration::from_secs(3).saturating_sub(recorded_at.elapsed());
    let updated = events
        .until(left, |event, value| {
            event == "window_updated"
                && value["account_id"] == "claude:work-a"
                && value["window"]["device_id"] == DEVICE_A
                && value["window"]["used_percent"].as_f64() == Some(63.0)
        })
        .await;
    assert!(
        updated.is_some(),
        "no window_updated for A's reading on B's stream within 3 s: {:?}",
        events.seen
    );
    assert!(
        !store_holds(&b, DEVICE_A, "claude:work-a", 63.0).await,
        "B's own pull did not bring it: it came through the hub"
    );
}

/// AL40: the hub is killed. Every read route of daemon B answers the marked
/// local copy at once, the open stream sends `view` then a snapshot of the
/// copy, and a second read waits for no timeout; the hub is restarted on the
/// same port and database, and within 30 s the stream and the list are the
/// hub's again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_a_stopped_hub_turns_every_read_into_the_marked_fallback() {
    let (mut hub, a, b) = al40_fleet(&[]).await;
    let api = b.daemon_api().await;
    al40_seeded(&hub, &a, &b, &api).await;
    let mut events = api.events().await;
    let (_, snapshot) = events
        .until(Duration::from_secs(20), |event, _| event == "snapshot")
        .await
        .expect("the stream's snapshot");
    assert_eq!(snapshot["view"]["origin"], "hub");

    hub.node.stop();
    let started = std::time::Instant::now();
    let list = api.list().await;
    let first = started.elapsed();
    assert!(
        first < Duration::from_secs(3) + Duration::from_secs(2),
        "{first:?}"
    );
    let view = list.view.clone().expect("a view");
    assert_eq!(view.origin, "local_fallback", "{view:?}");
    assert_eq!(view.reason.as_deref(), Some("unreachable"));
    assert_eq!(view.hub.as_deref(), Some(HUB_NAME));
    assert_eq!(view.scope.as_deref(), Some("fleet"));
    let since = view.hub_unreachable_since_ms.expect("the outage's start");
    let last_sync = list.sync_status.as_ref().and_then(|status| status.last_sync_at_ms);
    assert!(last_sync.is_some(), "B synchronized before the outage");
    assert_eq!(view.as_of_ms, last_sync, "the copy's time is B's last sync");
    // Vacuity guard: the copy holds a row of A's (pulled) and one of B's.
    assert!(
        lists_device_reading(&list, DEVICE_A, "claude:work-a", 44.0),
        "{list:?}"
    );
    assert!(
        lists_device_reading(&list, DEVICE_B, "claude:work-b", 22.0),
        "{list:?}"
    );

    let started = std::time::Instant::now();
    let again = api.list().await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        again.view.as_ref().and_then(|v| v.hub_unreachable_since_ms),
        Some(since)
    );
    for path in [
        "/claude%3Awork-a",
        "/claude%3Awork-a/history?window_kind=rolling_5h",
    ] {
        let started = std::time::Instant::now();
        let (status, body) = api.get(path).await;
        assert!(status.is_success(), "{path}: {status} {body}");
        assert!(started.elapsed() < Duration::from_secs(1), "{path}");
        let value: serde_json::Value = serde_json::from_str(&body).expect("json");
        assert_eq!(value["view"]["origin"], "local_fallback", "{path}: {body}");
        assert_eq!(value["view"]["reason"], "unreachable", "{path}");
        assert_eq!(value["view"]["hub_unreachable_since_ms"], since, "{path}");
    }
    let (_, history) = api.get("/claude%3Awork-a/history?window_kind=rolling_5h").await;
    assert!(
        history.contains(DEVICE_A),
        "the copy's history holds A's row: {history}"
    );

    let (read, view_event) = events
        .until(Duration::from_secs(10), |event, _| event == "view")
        .await
        .unwrap_or_else(|| {
            let seen: Vec<&String> = events.seen.iter().map(|(event, _)| event).collect();
            panic!("no view event: {seen:?}\n{}", b.logs())
        });
    assert_eq!(view_event["origin"], "local_fallback", "{read:?}");
    let (event, data) = events.next(Duration::from_secs(10)).await.expect("a snapshot");
    assert_eq!(event, "snapshot");
    let fallback: AccountLimitsList = serde_json::from_str(&data).expect("a list");
    assert_eq!(origin_of(&fallback), Some("local_fallback"));
    assert!(lists_device_reading(
        &fallback,
        DEVICE_A,
        "claude:work-a",
        44.0
    ));
    assert!(lists_device_reading(
        &fallback,
        DEVICE_B,
        "claude:work-b",
        22.0
    ));

    hub.spawn().await;
    let restarted = std::time::Instant::now();
    let (_, back) = events
        .until(Duration::from_secs(30), |event, value| {
            event == "view" && value["origin"] == "hub"
        })
        .await
        .unwrap_or_else(|| panic!("no view `hub` within 30 s: {:?}", events.seen));
    assert_eq!(back["hub"], HUB_NAME);
    let (event, data) = events.next(Duration::from_secs(10)).await.expect("a snapshot");
    assert_eq!(event, "snapshot");
    assert_eq!(
        origin_of(&serde_json::from_str(&data).expect("a list")),
        Some("hub")
    );
    let left = Duration::from_secs(30).saturating_sub(restarted.elapsed());
    wait_until_within(
        "the list is the hub's again",
        left,
        &[&hub.node, &a, &b],
        || async { origin_of(&api.list().await) == Some("hub") },
    )
    .await;
}

/// AL40: with `fallback-max-age` 1 s and the hub stopped, the fallback holds
/// only B's own rows (`own_device`); with the default bound, the fleet copy
/// with A's rows too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_a_copy_older_than_the_bound_shows_only_this_devices_rows() {
    let (mut hub, a, b) = al40_fleet(&[]).await;
    let api = b.daemon_api().await;
    al40_seeded(&hub, &a, &b, &api).await;
    hub.node.stop();
    let list = api.list().await;
    let view = list.view.clone().expect("a view");
    assert_eq!(view.origin, "local_fallback");
    assert_eq!(
        view.scope.as_deref(),
        Some("fleet"),
        "the default bound is 24 h"
    );
    assert!(lists_device_reading(&list, DEVICE_A, "claude:work-a", 44.0));
    assert!(lists_device_reading(&list, DEVICE_B, "claude:work-b", 22.0));

    std::fs::write(
        b.home().join("config.toml"),
        format!(
            "{}fallback-max-age = \"1s\"\n",
            workstation_config(&hub.url(), KEY_B)
        ),
    )
    .expect("set fallback-max-age");
    wait_until_within(
        "the fallback narrows to B's rows",
        Duration::from_secs(15),
        &[&b],
        || async {
            api.list()
                .await
                .view
                .is_some_and(|view| view.scope.as_deref() == Some("own_device"))
        },
    )
    .await;
    let own = api.list().await;
    assert_eq!(origin_of(&own), Some("local_fallback"));
    assert!(
        lists_device_reading(&own, DEVICE_B, "claude:work-b", 22.0),
        "{own:?}"
    );
    for listed in &own.accounts {
        for window in &listed.windows {
            assert_eq!(
                window.device_id, DEVICE_B,
                "{}: {window:?}",
                listed.account_id
            );
        }
        for facts in &listed.credentials {
            assert_eq!(facts.device_id, DEVICE_B, "{}", listed.account_id);
        }
    }
    hub.spawn().await;
}

/// The fixture provider (`ah-cred-test-server` as `api.anthropic.com`) the
/// refresh test's daemon calls, its resets moved into the future.
async fn usage_provider() -> (
    ah_cred_test_server::AppState,
    String,
    tokio::task::JoinHandle<()>,
) {
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (address, task) = ah_cred_test_server::serve(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        state.clone(),
    )
    .await
    .expect("serve the usage fixture");
    let mut body = ah_cred_test_server::usage::anthropic_usage_body();
    let in_two_hours = (Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
    let in_three_days = (Utc::now() + chrono::Duration::days(3)).to_rfc3339();
    body["five_hour"]["resets_at"] = in_two_hours.into();
    for key in ["seven_day", "seven_day_opus", "seven_day_sonnet"] {
        body[key]["resets_at"] = in_three_days.clone().into();
    }
    use ah_cred_test_server::usage::{UsageFixture, UsageReply, UsageScript};
    state.set_usage_script(
        UsageScript::default().with(UsageFixture::Anthropic, UsageReply::json(body)),
    );
    (state, format!("http://{address}"), task)
}

/// Invented secrets of the AL40 tests: B's OAuth login, the hub's key.
const AL40_ACCESS: &str = "sk-ant-oat01-AL40MARKER-work-b-access-6d1f";
const AL40_REFRESH: &str = "sk-ant-ort01-AL40MARKER-work-b-refresh-0b7e";

/// B's namespace for the refresh and secret tests: `work-b` holds an
/// invented OAuth login, unattended refreshes are off, and the Anthropic
/// usage calls go to `provider`.
async fn al40_b_with_login(hub: &Hub, provider: &str) -> Node {
    let work_b = Account::new("work-b".to_string(), AgentSoftware::Claude);
    let mut b = Node::new(
        "al40-b-",
        &format!(
            "{}auto-refresh = false\n",
            workstation_config(&hub.url(), KEY_B)
        ),
        vec![work_b.clone()],
    )
    .await;
    ah_credentials::storage::write_account_credentials(
        &credentials_of(b.home()),
        &work_b,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": AL40_ACCESS,
            "refreshToken": AL40_REFRESH,
            "expiresAt": now_ms() + 6 * HOUR_MS
        }}),
        None,
        None,
    )
    .await
    .expect("write the OAuth fixture");
    start_as_workstation(
        &mut b,
        DEVICE_B,
        0,
        &[(
            ah_account_limits::api_collectors::ANTHROPIC_BASE_URL_OVERRIDE_ENV,
            provider,
        )],
    )
    .await;
    b
}

/// AL40: a manual refresh on daemon B yields `refresh_finished` then
/// `refresh_pushed` with `acked: true`, after which the hub's list holds the
/// reading; with the hub stopped, `refresh_pushed` says `acked: false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_refresh_pushed_follows_the_hubs_acknowledgement() {
    let (provider, provider_url, _provider_task) = usage_provider().await;
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let b = al40_b_with_login(&hub, &provider_url).await;
    let api = b.daemon_api().await;
    // The hand-over runs with the sync worker, which starts after the REST
    // server: wait until it has exchanged with the hub.
    wait_until(
        "B relays the hub and synchronizes with it",
        &[&hub.node, &b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && list.sync_status.is_some_and(|status| status.state == "connected")
        },
    )
    .await;
    let mut events = api.events().await;
    events
        .until(Duration::from_secs(20), |event, _| event == "snapshot")
        .await
        .expect("snapshot");

    let asked_at = now_ms();
    // The scheduler is installed once it runs, after the REST server
    // (`503` until then).
    let mut answer = api.post("/claude%3Awork-b/refresh").await;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while answer.0 == reqwest::StatusCode::SERVICE_UNAVAILABLE
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(250)).await;
        answer = api.post("/claude%3Awork-b/refresh").await;
    }
    let (status, body) = answer;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED, "{body}");
    let refresh_id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["refresh_id"]
        .as_str()
        .expect("a refresh id")
        .to_string();
    let (read, pushed) = events
        .until(Duration::from_secs(90), |event, value| {
            event == "refresh_pushed" && value["refresh_id"] == refresh_id.as_str()
        })
        .await
        .unwrap_or_else(|| panic!("no refresh_pushed: {:?}\n{}", events.seen, b.logs()));
    let finished_at = read
        .iter()
        .position(|(event, data)| event == "refresh_finished" && data.contains(&refresh_id));
    assert!(
        finished_at.is_some(),
        "refresh_finished comes first: {read:?}"
    );
    assert!(
        read[finished_at.unwrap()].1.contains("\"outcome\":\"ok\""),
        "{read:?}"
    );
    assert_eq!(pushed["acked"], true, "{pushed}");
    assert_eq!(pushed["account_id"], "claude:work-b");
    assert!(provider.usage_calls().get("anthropic").copied().unwrap_or(0) >= 1);
    // The hub holds the refreshed reading when `refresh_pushed` says so.
    let list = hub.list(KEY_B).await;
    let work_b = account(&list, "claude:work-b").expect("work-b on the hub");
    assert!(
        work_b.windows.iter().any(|window| window.device_id == DEVICE_B
            && window.source == "provider_api"
            && window.observed_at_ms >= asked_at - MINUTE_MS),
        "{work_b:?}"
    );

    hub.node.stop();
    let (status, body) = api.post("/claude%3Awork-b/refresh").await;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED, "{body}");
    let refresh_id = serde_json::from_str::<serde_json::Value>(&body).expect("json")["refresh_id"]
        .as_str()
        .expect("a refresh id")
        .to_string();
    let (_, pushed) = events
        .until(Duration::from_secs(90), |event, value| {
            event == "refresh_pushed" && value["refresh_id"] == refresh_id.as_str()
        })
        .await
        .unwrap_or_else(|| panic!("no refresh_pushed: {:?}\n{}", events.seen, b.logs()));
    assert_eq!(pushed["acked"], false, "{pushed}");
}

/// AL40: seeded secrets (B's OAuth tokens, the hub's API key, the GUI token)
/// appear in no relayed answer, fallback answer, SSE frame or daemon log line.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_relayed_and_fallback_answers_carry_no_secret() {
    let (_provider, provider_url, _provider_task) = usage_provider().await;
    let mut hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let b = al40_b_with_login(&hub, &provider_url).await;
    // Vacuity: the secrets are where a leak would come from.
    let config = std::fs::read_to_string(b.home().join("config.toml")).expect("B's config");
    assert!(
        config.contains(KEY_B),
        "B's catalog entry holds the hub's key"
    );
    let api = b.daemon_api().await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 27.0, "al40-secret"),
        now_ms(),
    )
    .await;
    // The hub's view, not only the reading: B's own copy lists the reading
    // too, so a first read that hit the hub's `hub-timeout` (an outage that
    // the background probe ends a second later) would otherwise end the wait
    // in the fallback, and the relayed reads and the stream below would all
    // be served from it.
    wait_until(
        "B relays the hub's view of its reading",
        &[&hub.node, &b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && lists_device_reading(&list, DEVICE_B, "claude:work-b", 27.0)
        },
    )
    .await;
    let markers = [AL40_ACCESS, AL40_REFRESH, KEY_A, KEY_B, api.token()];
    let scan = |what: &str, text: &str| {
        for marker in markers {
            assert!(
                !text.contains(marker),
                "{what} holds secret material ({} bytes)",
                text.len()
            );
        }
    };
    let routes = [
        "",
        "/claude%3Awork-b",
        "/claude%3Awork-b/history?window_kind=rolling_5h",
    ];
    let mut events = api.events().await;
    let mut origins = Vec::new();
    for path in routes {
        let (status, body) = api.get(path).await;
        assert!(status.is_success(), "{path}: {status}");
        origins.push(
            serde_json::from_str::<serde_json::Value>(&body).expect("json")["view"]["origin"]
                .clone(),
        );
        scan(&format!("the relayed answer of {path:?}"), &body);
    }
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 29.0, "al40-secret-2"),
        now_ms(),
    )
    .await;
    events
        .until(Duration::from_secs(20), |event, _| {
            event == "window_updated"
        })
        .await
        .expect("a relayed window_updated");
    hub.node.stop();
    for path in routes {
        let (status, body) = api.get(path).await;
        assert!(status.is_success(), "{path}: {status}");
        origins.push(
            serde_json::from_str::<serde_json::Value>(&body).expect("json")["view"]["origin"]
                .clone(),
        );
        scan(&format!("the fallback answer of {path:?}"), &body);
    }
    events
        .until(Duration::from_secs(20), |event, value| {
            event == "snapshot" && value["view"]["origin"] == "local_fallback"
        })
        .await
        .expect("the fallback's snapshot");
    assert!(origins.iter().any(|origin| origin == "hub"));
    assert!(origins.iter().any(|origin| origin == "local_fallback"));
    for (event, data) in &events.seen {
        scan(&format!("the SSE frame {event}"), data);
    }
    scan("B's log", &b.logs());
    hub.spawn().await;
}

/// AL40, no regression of `ah credentials status --refresh` while the daemon
/// relays the hub: the command refreshes this device's accounts only (the
/// hub's view also lists another device's account, which this device's
/// scheduler cannot refresh), waits for `refresh_pushed`, and prints the
/// hub's view holding the refreshed reading.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al40_credentials_status_refresh_prints_the_hubs_refreshed_view() {
    let (_provider, provider_url, _provider_task) = usage_provider().await;
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al40-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        account_limits_fleet::claude_accounts(&["al40-only-a"]),
        &[],
    )
    .await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:al40-only-a", 31.0, "al40-only-a"),
        now_ms(),
    )
    .await;
    let b = al40_b_with_login(&hub, &provider_url).await;
    let api = b.daemon_api().await;
    wait_until(
        "B relays the hub's view with A's account and B's",
        &[&hub.node, &a, &b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && account(&list, "claude:al40-only-a").is_some()
                && account(&list, "claude:work-b").is_some()
        },
    )
    .await;

    let asked_at = now_ms();
    let (stdout, stderr) = b.status(&["--refresh", "--json"]).await;
    let printed: AccountLimitsList = serde_json::from_str(&stdout).expect("the JSON list");
    assert_eq!(origin_of(&printed), Some("hub"), "{stdout}");
    let work_b = account(&printed, "claude:work-b").expect("work-b in the hub's view");
    assert!(
        work_b.windows.iter().any(|window| window.device_id == DEVICE_B
            && window.source == "provider_api"
            && window.observed_at_ms >= asked_at - MINUTE_MS),
        "the printed hub view holds the refreshed reading: {work_b:?}\n{stderr}"
    );
    assert!(
        stderr.contains("refresh claude:work-b:"),
        "this device's account is refreshed: {stderr}"
    );
    assert!(
        !stderr.contains("al40-only-a"),
        "another device's account is not asked for: {stderr}"
    );
}

// ===========================================================================
// Milestone AL49: a hub named by several addresses
// ===========================================================================

/// AL49: workstation B's catalog entry names the hub by an address that
/// refuses the connection (`url`: `127.0.0.2` on the hub's port, where
/// nothing listens, the hub being bound to `127.0.0.1`) and by the hub's
/// real address (`fallback_urls`). Through the fallback alone, B's sync
/// worker pushes B's reading to the hub and pulls A's into B's copy, B's
/// daemon relays the hub's view (`view.origin` `hub`, under the catalog
/// name), and `ah credentials status --json`, which reads the hub itself,
/// does too. No address reaches a view or B's daemon log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_al49_a_hub_reachable_only_through_its_fallback_is_the_hub() {
    let hub = Hub::start(&keys(), Vec::new(), &[]).await;
    let a = start_workstation(
        "al49-a-",
        &hub.url(),
        KEY_A,
        DEVICE_A,
        0,
        account_limits_fleet::claude_accounts(&["work-a"]),
        &[],
    )
    .await;
    let unreachable = format!("http://127.0.0.2:{}", hub.port);
    let config = format!(
        "[servers.hub]\nurl = \"{unreachable}\"\nfallback_urls = [\"{}\"]\n\
         auth_mode = \"api_key\"\napi_key = \"{KEY_B}\"\n\n\
         [credentials.account-limits]\nsync-server = \"hub\"\n",
        hub.url()
    );
    let mut b = Node::new(
        "al49-b-",
        &config,
        account_limits_fleet::claude_accounts(&["work-a", "work-b"]),
    )
    .await;
    start_as_workstation(&mut b, DEVICE_B, 0, &[]).await;
    assert!(
        std::net::TcpStream::connect(("127.0.0.2", hub.port)).is_err(),
        "the entry's url refuses the connection"
    );
    let api = b.daemon_api().await;
    record(
        &a,
        &fresh_reading(DEVICE_A, "claude:work-a", 31.0, "al49-a"),
        now_ms(),
    )
    .await;
    record(
        &b,
        &fresh_reading(DEVICE_B, "claude:work-b", 27.0, "al49-b"),
        now_ms(),
    )
    .await;

    // The sync worker's push and pull, through the fallback.
    wait_until(
        "the hub holds B's reading and B's copy holds A's",
        &[&hub.node, &a, &b],
        || async {
            lists_device_reading(&hub.list(KEY_A).await, DEVICE_B, "claude:work-b", 27.0)
                && store_holds(&b, DEVICE_A, "claude:work-a", 31.0).await
        },
    )
    .await;

    // The daemon's relay, through the fallback: the hub's view, no banner.
    wait_until(
        "B's daemon answers the hub's view",
        &[&hub.node, &a, &b],
        || async {
            let list = api.list().await;
            origin_of(&list) == Some("hub")
                && lists_device_reading(&list, DEVICE_A, "claude:work-a", 31.0)
                && lists_device_reading(&list, DEVICE_B, "claude:work-b", 27.0)
        },
    )
    .await;
    let relayed = api.list().await;
    let view = relayed.view.clone().expect("a view");
    assert_eq!(view.hub.as_deref(), Some(HUB_NAME), "the catalog name");
    assert!(view.reason.is_none() && view.hub_unreachable_since_ms.is_none());
    let encoded = serde_json::to_string(&view).expect("encode");
    assert!(!encoded.contains("127.0.0"), "{encoded}");

    // The CLI reads the hub itself, through the fallback.
    let (stdout, stderr) = b.status(&["--json"]).await;
    let direct: AccountLimitsList = serde_json::from_str(&stdout).expect("the JSON list");
    assert_eq!(origin_of(&direct), Some("hub"), "{stderr}");
    assert!(lists_device_reading(
        &direct,
        DEVICE_A,
        "claude:work-a",
        31.0
    ));
    assert!(!stderr.contains("127.0.0.2"), "{stderr}");

    let logs = b.logs();
    // Every line of B's log. One line of another component is known to carry
    // the entry's `url`: the session federation's server pool announcing an
    // upstream at info, recorded in
    // issues/2026-11-03-the-daemons-server-pool-logs-a-catalog-entrys-address-at-info.org.
    // Only that exact line (its target and its message) is left out.
    let known_issue = |line: &str| {
        line.contains("ah_server::server_pool")
            && line.contains("upstream server joined the connection pool")
    };
    let leaked: Vec<&str> = logs
        .lines()
        .filter(|line| line.contains("127.0.0.2") && !known_issue(line))
        .collect();
    assert!(leaked.is_empty(), "an address reached B's log: {leaked:#?}");
}
