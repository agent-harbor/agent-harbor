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
//! is the wire). Every account, device id, key and secret is an invented
//! fixture.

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
            account(&list, "claude:work-a").is_some_and(|work_a| {
                fact_devices(work_a) == [DEVICE_A, DEVICE_B]
                    && !work_a.windows.is_empty()
                    && work_a.collectors.iter().any(|collector| collector.collector == COLLECTOR)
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
