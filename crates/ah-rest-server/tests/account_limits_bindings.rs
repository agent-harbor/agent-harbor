// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A remote proxy's bindings reach the hub and its answers (milestone EWS10
//! of `milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § "Push: every collection point to the
//! hub", "Bindings (EWS10 …)", and § REST API, "`latest_binding` (EWS10 …)";
//! `specs/REST-Service/API.md` § Account Limits).
//!
//! A real server (`RestHarness`: the real router, ingest authorization,
//! credential checks, store and migrations over a real database) on loopback
//! TCP, driven with plain HTTP. The senders are real credentials of that
//! server: a proxy service token stored as `POST
//! /api/v1/llm-proxy/service-tokens` stores one (with and without
//! `account-limits:write`), a named per-client API key with its
//! `X-AH-Device-Id` (a device daemon), a limit-ingest session token minted by
//! the server's own issuer (a session's proxy), and the server's own GUI
//! token (a user's UI session).
//!
//! # Mocks
//!
//! None (the milestone's `allowed_mocks`: "none (the real route and
//! credential check)"). Every account, device, key and token is an invented
//! fixture.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID};
use ah_rest_api_contract::{
    AccountBindingUpload, AccountLimitObservationUpload, AccountLimitObservationsAck,
    AccountLimitObservationsBatch,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::AcpConfig;
use ah_rest_server::sdk_auth::LimitIngestBinding;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use failure_log::FailureLog;
use futures::StreamExt as _;
use serde_json::{Value, json};

const DEVICE_KEY: &str = "ews10-invented-device-key-5b2e";
const DEVICE: &str = "e1000000000000000000000000000001";
const DAEMON_DEVICE: &str = "e1000000000000000000000000000002";
const BOUND: &str = "claude:account-A";
const NEVER_BOUND: &str = "claude:account-B";
/// The account the refused senders' batches name; no accepted batch does.
const REFUSED: &str = "claude:account-R";

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

async fn start() -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        named_api_keys: Some(
            ah_rest_server::auth::NamedApiKeys::new([(
                "workstation-ews10".to_string(),
                DEVICE_KEY.to_string(),
            )])
            .expect("named keys"),
        ),
        // A session token's batch is this daemon's own device's.
        account_limits_device_id: Some(DAEMON_DEVICE.to_string()),
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("ACP bind address"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

fn url(server: &RestHarness, path: &str) -> String {
    format!("{}/api/v1/account-limits{path}", server.rest_url)
}

/// Store a proxy service token with `scopes`; `(Authorization, proxy:<id>)`.
async fn proxy_token(server: &RestHarness, scopes: &str, label: &str) -> (String, String) {
    let value = format!("ahps_ews10-invented-{label}-token");
    let token_id = format!("ews10-{label}-token-id");
    ah_local_db::LlmProxyStore::new(server.db.pool())
        .insert_service_token(&ah_local_db::NewProxyToken {
            token_id: &token_id,
            org_id: DEFAULT_TENANT_ID,
            kind: ah_local_db::ProxyTokenKind::Service,
            token_sha256: &ah_rest_server::handlers::llm_proxy::token_sha256(&value),
            device_id: None,
            label: Some("ews10-proxy"),
            user_id: None,
            created_at: now_ms(),
            expires_at: None,
            scopes,
        })
        .await
        .expect("store a service token");
    (format!("Bearer {value}"), format!("proxy:{token_id}"))
}

/// One window reading of `account_id`, numbered `local_seq`.
fn reading(account_id: &str, local_seq: i64, at: i64) -> AccountLimitObservationUpload {
    AccountLimitObservationUpload {
        observation_id: ah_account_limits::ObservationId::generate(at).as_str().to_string(),
        local_seq,
        account_id: account_id.to_string(),
        agent: "claude".to_string(),
        limit_provider: "anthropic".to_string(),
        window_kind: "rolling_5h".to_string(),
        scope: String::new(),
        label: None,
        used_percent: Some(20.0),
        used: None,
        limit_value: None,
        unit: None,
        status: "ok".to_string(),
        reset_at_ms: Some(at + 3 * 3_600_000),
        window_seconds: Some(18_000),
        observed_at_raw_ms: at,
        reset_basis: "absolute".to_string(),
        source: "proxy_header".to_string(),
        source_detail: Some("anthropic-ratelimit-unified".to_string()),
    }
}

fn binding(account_id: &str, reason: &str, decided: bool, at_ms: i64) -> AccountBindingUpload {
    AccountBindingUpload {
        account_id: account_id.to_string(),
        reason: reason.to_string(),
        reset_ordering_decided: decided,
        at_ms,
    }
}

fn batch(
    observations: Vec<AccountLimitObservationUpload>,
    bindings: Vec<AccountBindingUpload>,
) -> AccountLimitObservationsBatch {
    AccountLimitObservationsBatch {
        sent_at_ms: now_ms(),
        observations,
        refreshed: Vec::new(),
        facts: Vec::new(),
        roster: None,
        device_status: None,
        bindings,
    }
}

/// POST `body` with `headers`; `(status, body)`.
async fn post(
    server: &RestHarness,
    headers: &[(&str, &str)],
    body: &AccountLimitObservationsBatch,
) -> (u16, String) {
    let mut request = reqwest::Client::new().post(url(server, "/observations:batch")).json(body);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.send().await.expect("post a batch");
    let status = response.status().as_u16();
    (status, response.text().await.expect("the answer"))
}

async fn stored_bindings(server: &RestHarness) -> Vec<ah_local_db::LatestBindingRow> {
    AccountLimitStore::new(server.db.pool())
        .latest_bindings(DEFAULT_TENANT_ID, None)
        .await
        .expect("read the bindings")
}

/// A sender the bindings test expects to be refused: its label, the request
/// headers that authenticate it, and whether its windows-only batch (no
/// bindings) is accepted.
type RefusedSender<'a> = (&'a str, Vec<(&'a str, &'a str)>, bool);

/// A batch carrying bindings is accepted from a proxy service token with
/// `account-limits:write`, also with no observations, and refused with
/// nothing stored from a device's named key, a session's token, a service
/// token without the scope and a UI session (the GUI token). Each refused
/// sender's own windows-only batch, where it may push one, is accepted, so
/// the refusal is about the bindings. A batch naming one account twice is
/// refused whole with `400`.
#[tokio::test]
async fn test_bindings_are_accepted_only_from_a_proxy_credential() {
    let mut log = FailureLog::new(
        "account-limits-bindings",
        "test_bindings_are_accepted_only_from_a_proxy_credential",
    );
    let server = start().await;
    let at = now_ms() - 30_000;
    let (unscoped, _) = proxy_token(&server, "", "unscoped").await;
    let session_id = server.create_session().await;
    let session = server
        .sdk_tokens
        .mint_limit_ingest_token(
            &session_id,
            &[BOUND.to_string(), REFUSED.to_string()],
            LimitIngestBinding::Detached,
        )
        .expect("mint a limit-ingest token")
        .token;
    let session = format!("AhSessionToken {session}");
    let gui = server.gui_authorization();
    let device_key = format!("ApiKey {DEVICE_KEY}");

    // Refused senders: (label, headers, whether its windows-only batch is
    // accepted; it is refused before any batch for a service token without
    // the scope and for a UI session).
    let refused: [RefusedSender<'_>; 4] = [
        (
            "device named key",
            vec![
                ("authorization", device_key.as_str()),
                ("x-ah-device-id", DEVICE),
            ],
            true,
        ),
        (
            "session token",
            vec![("authorization", session.as_str())],
            true,
        ),
        (
            "service token without the scope",
            vec![("authorization", unscoped.as_str())],
            false,
        ),
        (
            "UI session (GUI token)",
            vec![("authorization", gui.as_str())],
            false,
        ),
    ];
    let mut seq = 0;
    for (label, headers, windows_accepted) in &refused {
        seq += 1;
        // The session token may write both accounts, so only the bindings
        // can be what refuses it.
        let with_bindings = batch(
            vec![reading(REFUSED, seq, at + seq)],
            vec![binding(REFUSED, "policy", true, at)],
        );
        let (status, answer) = post(&server, headers, &with_bindings).await;
        log.record(format_args!("{label}, with bindings: {status} {answer}"));
        assert_eq!(status, 403, "{label}: {answer}");
        let bindings_only = batch(Vec::new(), vec![binding(REFUSED, "policy", true, at)]);
        let (status, answer) = post(&server, headers, &bindings_only).await;
        log.record(format_args!("{label}, bindings only: {status} {answer}"));
        assert_eq!(status, 403, "{label}, bindings only: {answer}");
        assert!(
            stored_bindings(&server).await.is_empty(),
            "{label}: no binding is stored"
        );
        let windows = AccountLimitStore::new(server.db.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(REFUSED))
            .await
            .expect("windows");
        assert!(
            windows.is_empty(),
            "{label}: nothing of the batch is stored: {windows:?}"
        );
        if *windows_accepted {
            seq += 1;
            let (status, answer) = post(
                &server,
                headers,
                &batch(vec![reading(BOUND, seq, at + seq)], Vec::new()),
            )
            .await;
            log.record(format_args!("{label}, windows only: {status} {answer}"));
            assert_eq!(
                status, 200,
                "{label}: its windows-only batch is accepted: {answer}"
            );
            // The next sender starts from an empty store again.
            assert!(stored_bindings(&server).await.is_empty());
        }
    }

    // The windows stored by the controls stay; the accepted sender follows.
    let (proxy, proxy_device) = proxy_token(&server, "account-limits:write", "proxy").await;
    let proxy_headers = [("authorization", proxy.as_str())];

    // A batch naming one account twice: 400, nothing stored.
    let repeated = batch(
        Vec::new(),
        vec![
            binding(BOUND, "policy", true, at),
            binding(BOUND, "load_fallback", false, at + 1),
        ],
    );
    let (status, answer) = post(&server, &proxy_headers, &repeated).await;
    log.record(format_args!("repeated account: {status} {answer}"));
    assert_eq!(status, 400, "{answer}");
    assert!(stored_bindings(&server).await.is_empty());

    // Accepted: windows and bindings, then bindings alone.
    let (status, answer) = post(
        &server,
        &proxy_headers,
        &batch(
            vec![reading(BOUND, 1, at)],
            vec![binding(BOUND, "policy", true, at)],
        ),
    )
    .await;
    log.record(format_args!(
        "proxy, windows and bindings: {status} {answer}"
    ));
    assert_eq!(status, 200, "{answer}");
    let ack: AccountLimitObservationsAck = serde_json::from_str(&answer).expect("an ack");
    assert_eq!(ack.accepted, ["bindings"]);
    let (status, answer) = post(
        &server,
        &proxy_headers,
        &batch(
            Vec::new(),
            vec![binding(NEVER_BOUND, "load_fallback", false, at)],
        ),
    )
    .await;
    log.record(format_args!("proxy, bindings only: {status} {answer}"));
    assert_eq!(status, 200, "a bindings-only batch is accepted: {answer}");
    let ack: AccountLimitObservationsAck = serde_json::from_str(&answer).expect("an ack");
    assert_eq!(ack.accepted, ["bindings"]);
    let stored = stored_bindings(&server).await;
    log.record(format_args!("stored: {stored:?}"));
    assert_eq!(
        stored
            .iter()
            .map(|row| (
                row.account_id.as_str(),
                row.reason.as_str(),
                row.device_id.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            (BOUND, "policy", proxy_device.as_str()),
            (NEVER_BOUND, "load_fallback", proxy_device.as_str())
        ]
    );
    // Vacuity guard: at least one accepted and three refused senders.
    assert!(refused.len() >= 3);
}

/// Read the `snapshot` event of the account-limits stream.
async fn snapshot(server: &RestHarness) -> Value {
    let response = reqwest::Client::new()
        .get(url(server, "/events"))
        .header("authorization", server.gui_authorization())
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("open the stream");
    assert_eq!(response.status().as_u16(), 200);
    let mut stream = response.bytes_stream();
    let mut buffer = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let normalized = buffer.replace("\r\n", "\n");
        for block in normalized.split("\n\n") {
            if block.lines().any(|line| line.trim_end() == "event: snapshot")
                && normalized.contains(&format!("{block}\n\n"))
            {
                let data: Vec<&str> = block
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(|data| data.strip_prefix(' ').unwrap_or(data))
                    .collect();
                return serde_json::from_str(&data.join("\n")).expect("snapshot JSON");
            }
        }
        let chunk = tokio::time::timeout_at(deadline, stream.next())
            .await
            .expect("a snapshot within 20 s")
            .expect("the stream stays open")
            .expect("stream bytes");
        buffer.push_str(std::str::from_utf8(&chunk).expect("UTF-8"));
    }
}

fn entry<'a>(list: &'a Value, account_id: &str) -> &'a Value {
    list["accounts"]
        .as_array()
        .expect("accounts")
        .iter()
        .find(|account| account["account_id"] == account_id)
        .unwrap_or_else(|| panic!("{account_id} is listed: {list}"))
}

/// The list and the single-account answers carry `latest_binding` for the
/// account with a stored row and leave it out (never `null`) for the account
/// never bound; the SSE snapshot carries the same.
#[tokio::test]
async fn test_answer_carries_latest_binding_only_for_a_bound_account() {
    let mut log = FailureLog::new(
        "account-limits-bindings",
        "test_answer_carries_latest_binding_only_for_a_bound_account",
    );
    let server = start().await;
    let (proxy, _) = proxy_token(&server, "account-limits:write", "proxy").await;
    let at = now_ms() - 30_000;
    let bound_at = at + 500;
    let (status, answer) = post(
        &server,
        &[("authorization", proxy.as_str())],
        &batch(
            vec![reading(BOUND, 1, at), reading(NEVER_BOUND, 2, at)],
            vec![binding(BOUND, "policy", true, bound_at)],
        ),
    )
    .await;
    log.record(format_args!("post: {status} {answer}"));
    assert_eq!(status, 200, "{answer}");
    let expected = json!({"reason": "policy", "reset_ordering_decided": true, "at_ms": bound_at});

    let get = |path: String| {
        let request = reqwest::Client::new()
            .get(url(&server, &path))
            .header("authorization", server.gui_authorization());
        async move {
            let response = request.send().await.expect("get");
            assert_eq!(response.status().as_u16(), 200, "GET {path}");
            response.json::<Value>().await.expect("JSON")
        }
    };
    let list = get(String::new()).await;
    log.record(format_args!("list: {list}"));
    // Vacuity guard: one bound and one never-bound account in one answer.
    assert_eq!(entry(&list, BOUND)["latest_binding"], expected, "{list}");
    assert!(
        entry(&list, NEVER_BOUND).get("latest_binding").is_none(),
        "the never-bound account carries no member, not even null: {list}"
    );

    let single = get("/claude%3Aaccount-A".to_string()).await;
    log.record(format_args!("single bound: {single}"));
    assert_eq!(single["latest_binding"], expected);
    let single = get("/claude%3Aaccount-B".to_string()).await;
    log.record(format_args!("single never bound: {single}"));
    assert!(single.get("latest_binding").is_none(), "{single}");

    let snapshot = snapshot(&server).await;
    log.record(format_args!("snapshot: {snapshot}"));
    for account in [BOUND, NEVER_BOUND] {
        assert_eq!(
            entry(&snapshot, account).get("latest_binding"),
            entry(&list, account).get("latest_binding"),
            "{account}: the snapshot matches the list"
        );
    }
}
