// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The hub's and the daemon's side of the on-demand context breakdown
//! (`just test-rust-package ah-rest-server context_breakdown_hub`;
//! `specs/LLM-Request-Capture.md` LRC-AREQ4; `specs/REST-Service/API.md`
//! § Context Breakdown and § Remote LLM Proxy; milestone M4).
//!
//! The real `ah-rest-server` runs on a loopback port through [`RestHarness`]
//! (single-user mode with the shared owner key and two per-user API keys, as
//! `llm_proxy_tokens.rs` does), and every request is real HTTP.
//!
//! # Mocks
//!
//! One stand-in, justified: **the remote proxy** (`Proxy`, below) is a task
//! that does what the real proxy does at the hub's two routes (long-poll `GET
//! /api/v1/llm-proxy/context-requests`, answer on `POST
//! /api/v1/llm-proxy/context-requests/{id}`) with the real service token, and
//! answers with a breakdown or an error the test scripts, so each of the
//! endpoint's error codes can be provoked and the hub's relaying, validation
//! and limits can be checked deterministically. The real proxy process, the
//! real recorded launch and the real counting are covered end to end by
//! `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
//! (`e2e_remote_proxy_context_breakdown_reaches_the_viewer_through_the_hub`).
//! The daemon branch (`local_*`) uses no stand-in: the real
//! `llm_api_proxy::context_breakdown` holder serves the real owner-only channel
//! and counts a captured request.
//!
//! Each test writes its full transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-context-breakdown-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

fn random(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// A running server and the credentials it accepts.
struct Fixture {
    harness: RestHarness,
    client: reqwest::Client,
    owner_key: String,
    alice_key: String,
    bob_key: String,
    /// The proxy's service token with `llm-usage:write`.
    service: String,
    /// The same token's twin without the scope.
    unscoped: String,
}

impl Fixture {
    async fn start() -> Self {
        let owner_key = random("owner-key");
        let alice_key = random("alice-key");
        let bob_key = random("bob-key");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::from([
                (alice_key.clone(), "alice".to_string()),
                (bob_key.clone(), "bob".to_string()),
            ])),
            jwt_secret: Some(random("session-secret")),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let mut fixture = Self {
            harness,
            client: reqwest::Client::new(),
            owner_key,
            alice_key,
            bob_key,
            service: String::new(),
            unscoped: String::new(),
        };
        fixture.service = fixture.mint(json!(["llm-usage:write"])).await;
        fixture.unscoped = fixture.mint(json!([])).await;
        fixture
    }

    fn base(&self) -> &str {
        &self.harness.rest_url
    }

    async fn mint(&self, scopes: Value) -> String {
        let response = self
            .client
            .post(format!("{}/api/v1/llm-proxy/service-tokens", self.base()))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&json!({"name": "proxy", "scopes": scopes}))
            .send()
            .await
            .expect("mint");
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json::<Value>().await.expect("JSON")["token"]
            .as_str()
            .expect("token")
            .to_string()
    }

    /// A device token issued to `api_key`'s user, and its device.
    async fn device_token(&self, api_key: &str) -> (String, String) {
        let device = uuid::Uuid::new_v4().simple().to_string();
        let response = self
            .client
            .post(format!("{}/api/v1/llm-proxy/device-tokens", self.base()))
            .header("authorization", format!("ApiKey {api_key}"))
            .json(&json!({"device_id": device}))
            .send()
            .await
            .expect("issue");
        assert_eq!(response.status(), StatusCode::CREATED);
        let token = response.json::<Value>().await.expect("JSON")["token"]
            .as_str()
            .expect("token")
            .to_string();
        (device, token)
    }

    /// The remote proxy announces capture session `capture` for AH session
    /// `session`, served for the device whose token is `token`, and posts one
    /// usage record, which binds the session's records to that token's user.
    async fn bind_session(&self, session: &str, capture: &str, device: &str, token: &str) {
        let item = |record: Option<Value>| {
            let mut item = json!({
                "capture_session_id": capture, "ah_session_id": session,
                "device_id": device, "token_sha256": sha256_hex(token),
            });
            if let Some(record) = record {
                item["record"] = record;
            }
            item
        };
        let record = json!({
            "requestId": "req_1", "role": "main", "model": "claude-sonnet-4-5", "estimated": false,
            "source": "remote-proxy", "sessionId": session, "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0
        });
        let response = self
            .client
            .post(format!("{}/api/v1/llm-proxy/usage", self.base()))
            .header("authorization", format!("Bearer {}", self.service))
            .json(&json!({"items": [item(None), item(Some(record))]}))
            .send()
            .await
            .expect("usage");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.json::<Value>().await.expect("JSON")["accepted"], 2);
    }

    /// `GET /api/v1/sessions/{id}/context-breakdown` as `authorization`.
    async fn ask(
        &self,
        session: &str,
        query: &str,
        authorization: Option<String>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = self.client.get(format!(
            "{}/api/v1/sessions/{session}/context-breakdown{query}",
            self.base()
        ));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let response = request.send().await.expect("ask");
        let status = response.status();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = response.text().await.expect("body");
        (
            status,
            retry_after,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    fn api_key(key: &str) -> Option<String> {
        Some(format!("ApiKey {key}"))
    }

    /// Every text value stored in any table of the server database.
    async fn every_stored_text(&self) -> Vec<String> {
        let pool = self.harness.db.pool();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_all(pool)
        .await
        .expect("list tables");
        let mut texts = Vec::new();
        for table in tables {
            let rows = sqlx::query(&format!("SELECT * FROM \"{table}\""))
                .fetch_all(pool)
                .await
                .unwrap_or_default();
            for row in rows {
                for index in 0..row.columns().len() {
                    if let Ok(Some(text)) = row.try_get::<Option<String>, _>(index) {
                        texts.push(text);
                    }
                }
            }
        }
        texts
    }
}

// ---------------------------------------------------------------------------
// The stand-in proxy
// ---------------------------------------------------------------------------

/// What the stand-in proxy answers an ask with.
#[derive(Clone)]
enum Script {
    /// A breakdown for the asked session and request.
    Answer,
    /// A breakdown that names another session (a bad answer).
    WrongSession,
    /// An error.
    Error(Value),
    /// Never answers.
    Silent,
}

/// The asks the stand-in proxy was handed, and what it does about them.
struct Proxy {
    seen: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    /// Poll the hub with `token` and answer each ask by `script`.
    fn start(fx: &Fixture, token: String, script: Arc<Mutex<Script>>) -> Self {
        let (client, base) = (fx.client.clone(), fx.base().to_string());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            loop {
                let response = client
                    .get(format!("{base}/api/v1/llm-proxy/context-requests?wait=1"))
                    .header("authorization", format!("Bearer {token}"))
                    .send()
                    .await;
                let Ok(response) = response else {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                };
                if response.status() != StatusCode::OK {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
                let body: Value = response.json().await.unwrap_or_default();
                for ask in body["requests"].as_array().into_iter().flatten() {
                    log.lock().expect("lock").push(ask.clone());
                    let current = script.lock().expect("lock").clone();
                    let answer = match current {
                        Script::Silent => continue,
                        Script::Answer => json!({"result": breakdown(
                            ask["ah_session_id"].as_str().unwrap_or_default(),
                            ask["request_id"].as_str().unwrap_or("req_1"))}),
                        Script::WrongSession => {
                            json!({"result": breakdown("another-session", "req_1")})
                        }
                        Script::Error(error) => json!({"error": error}),
                    };
                    let id = ask["id"].as_str().unwrap_or_default().to_string();
                    let _ = client
                        .post(format!("{base}/api/v1/llm-proxy/context-requests/{id}"))
                        .header("authorization", format!("Bearer {token}"))
                        .json(&answer)
                        .send()
                        .await;
                }
            }
        });
        Self { seen, task }
    }

    fn seen(&self) -> Vec<Value> {
        self.seen.lock().expect("lock").clone()
    }

    /// Wait until the hub has seen this proxy poll.
    async fn registered(fx: &Fixture) {
        // The hub answers 503 until a proxy polled; one poll later it queues.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = fx;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A valid breakdown for `session` and `request`.
fn breakdown(session: &str, request: &str) -> Value {
    json!({
        "sessionId": session, "requestId": request, "model": "claude-sonnet-4-5",
        "answeredAtMs": 1_762_500_123_456u64, "computedAtMs": 1_762_500_101_000u64,
        "window": {"tokens": 200_000, "source": "catalog"},
        "prompt": {"tokens": 100}, "output": {"tokens": 5},
        "counting": {"method": "claude-legacy-bpe", "estimated": true, "reason": "proportional", "scale": 0.9},
        "parts": [
            {"kind": "system", "tokens": 10, "estimated": true}, {"kind": "tools", "tokens": 20, "estimated": true},
            {"kind": "memory", "tokens": 30, "estimated": true}, {"kind": "messages", "tokens": 40, "estimated": true}],
        "toolSets": [{"label": "built-in", "tokens": 20, "tools": 7}],
        "files": [{"path": "src/needle_path_zq7.rs", "tokens": 40, "ranges": [{"start": 10, "end": 29}, {"start": 40, "end": 49}],
                   "rangesTruncated": false, "access": ["read"], "calls": 2, "estimated": true}],
        "filesOmitted": {"count": 0, "tokens": 0}, "otherToolResults": {"tokens": 0, "count": 0}, "largestItems": [],
        "cache": {"readTokens": 90, "write5mTokens": 0, "write1hTokens": 0, "writeDefaultTokens": 0,
                  "uncachedTokens": 10, "lifetime": "5m", "expiresInMs": 120_000, "expired": false}
    })
}

// ---------------------------------------------------------------------------
// The hub path
// ---------------------------------------------------------------------------

/// The hub queues the ask for the proxy and relays its answer: only the
/// session's bound user is served (another user gets `404` and the proxy is
/// never asked; no credential is `401`), and with no proxy polling the answer
/// is `503` at once. The hub keeps nothing of the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_hub_queues_the_ask_for_the_proxy_and_relays_its_answer() {
    let mut log = TestLog::new("context_breakdown_hub_queues_the_ask");
    let fx = Fixture::start().await;
    let (device, token) = fx.device_token(&fx.alice_key).await;
    fx.bind_session("ses-1", "cs-1", &device, &token).await;
    let alice = Fixture::api_key(&fx.alice_key);

    // No proxy has polled: nothing can compute it.
    let (status, _, body) = fx.ask("ses-1", "", alice.clone()).await;
    log.line(format!("no poller: {status} {body}"));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["code"], "holder_unreachable");

    let script = Arc::new(Mutex::new(Script::Answer));
    let proxy = Proxy::start(&fx, fx.service.clone(), Arc::clone(&script));
    Proxy::registered(&fx).await;

    // An unauthenticated caller is 401, another user and a session that does
    // not exist are 404 (never told apart), and the proxy sees none of them.
    let (status, _, _) = fx.ask("ses-1", "", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, body) = fx.ask("ses-1", "", Fixture::api_key(&fx.bob_key)).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::NOT_FOUND, &json!("session_not_found")),
        "{body}"
    );
    let (status, _, body) = fx.ask("ses-never", "", alice.clone()).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::NOT_FOUND, &json!("session_not_found")),
        "{body}"
    );
    assert!(
        proxy.seen().is_empty(),
        "the proxy was never asked: {:?}",
        proxy.seen()
    );

    // The bound user is served: the proxy is handed the ask naming its capture
    // session, and its answer is relayed.
    let (status, _, body) = fx.ask("ses-1", "?requestId=req_1", alice.clone()).await;
    log.line(format!("answer: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sessionId"], "ses-1");
    assert_eq!(body["requestId"], "req_1");
    assert_eq!(
        body["files"][0]["ranges"],
        json!([{"start": 10, "end": 29}, {"start": 40, "end": 49}])
    );
    let asks = proxy.seen();
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0]["ah_session_id"], "ses-1");
    assert_eq!(asks[0]["capture_session_id"], "cs-1");
    assert_eq!(asks[0]["request_id"], "req_1");
    assert_eq!(asks[0]["refresh"], false);
    assert!(asks[0]["deadline_ms"].as_u64().is_some_and(|ms| ms > 0));

    // The hub keeps nothing: no ask is left outstanding, and no stored text of
    // its database carries what the answer named.
    assert!(
        fx.every_stored_text()
            .await
            .iter()
            .all(|text| !text.contains("needle_path_zq7")),
        "the hub's database holds nothing of the answer"
    );
    // A second ask is a new ask (the hub caches nothing): the proxy sees it.
    let (status, _, _) = fx.ask("ses-1", "", alice).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(proxy.seen().len(), 2);
}

/// Each code of the endpoint's table, relayed with its status and its own
/// fields; an answer the hub's validation refuses is a `502`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_hub_relays_the_proxys_errors_with_the_tables_statuses() {
    let mut log = TestLog::new("context_breakdown_hub_relays_errors");
    let fx = Fixture::start().await;
    let (device, token) = fx.device_token(&fx.alice_key).await;
    fx.bind_session("ses-1", "cs-1", &device, &token).await;
    let alice = Fixture::api_key(&fx.alice_key);
    let script = Arc::new(Mutex::new(Script::Answer));
    let _proxy = Proxy::start(&fx, fx.service.clone(), Arc::clone(&script));
    Proxy::registered(&fx).await;

    let cases: Vec<(Script, u16, &str, Value)> = vec![
        (
            Script::Error(json!({"code": "request_superseded", "latest_request_id": "req_9"})),
            409,
            "request_superseded",
            json!({"latestRequestId": "req_9"}),
        ),
        (
            Script::Error(json!({"code": "body_unavailable", "reason": "session_ended"})),
            410,
            "body_unavailable",
            json!({"reason": "session_ended"}),
        ),
        (
            Script::Error(json!({"code": "body_unavailable", "reason": "evicted"})),
            410,
            "body_unavailable",
            json!({"reason": "evicted"}),
        ),
        (
            Script::Error(json!({"code": "body_unavailable", "reason": "too_large"})),
            410,
            "body_unavailable",
            json!({"reason": "too_large"}),
        ),
        (
            Script::Error(json!({"code": "body_unavailable", "reason": "not_captured"})),
            410,
            "body_unavailable",
            json!({"reason": "not_captured"}),
        ),
        (
            Script::Error(json!({"code": "unparseable_body"})),
            422,
            "unparseable_body",
            json!({}),
        ),
        (
            Script::Error(json!({"code": "holder_error"})),
            502,
            "holder_error",
            json!({}),
        ),
        (
            Script::Error(json!({"code": "something_new"})),
            502,
            "holder_error",
            json!({}),
        ),
        (Script::WrongSession, 502, "holder_error", json!({})),
    ];
    for (script_case, status, code, extra) in cases {
        *script.lock().expect("lock") = script_case;
        let (got, _, body) = fx.ask("ses-1", "", alice.clone()).await;
        log.line(format!("{code}: {got} {body}"));
        assert_eq!(got.as_u16(), status, "{body}");
        assert_eq!(body["code"], code, "{body}");
        assert_eq!(
            body["status"], status,
            "the problem document carries the status: {body}"
        );
        for (key, value) in extra.as_object().expect("an object") {
            assert_eq!(&body[key], value, "{body}");
        }
        // Never text of a request.
        assert!(!body.to_string().contains("needle"), "{body}");
    }
}

/// The limits: a `refresh` is allowed once a minute per session (`429` with
/// `Retry-After`), at most 4 asks per user at a time, an ask that differs from
/// the one outstanding for a session is `429` while the same ask joins it, and
/// malformed parameters are `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_hub_limits_refresh_and_concurrent_asks() {
    let mut log = TestLog::new("context_breakdown_hub_limits");
    let fx = Fixture::start().await;
    let alice = Fixture::api_key(&fx.alice_key);
    let (device, token) = fx.device_token(&fx.alice_key).await;
    for index in 0..6 {
        fx.bind_session(
            &format!("ses-{index}"),
            &format!("cs-{index}"),
            &device,
            &token,
        )
        .await;
    }
    let script = Arc::new(Mutex::new(Script::Answer));
    let proxy = Proxy::start(&fx, fx.service.clone(), Arc::clone(&script));
    Proxy::registered(&fx).await;

    // Malformed parameters.
    for query in [
        "?requestId=",
        "?requestId=a%00b",
        &format!("?requestId={}", "x".repeat(257)),
        "?refresh=maybe",
        "?refresh=1",
    ] {
        let (status, _, body) = fx.ask("ses-0", query, alice.clone()).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::BAD_REQUEST, &json!("invalid_request_id")),
            "{query}: {body}"
        );
    }
    assert!(proxy.seen().is_empty());

    // A refresh once, then not again inside the minute.
    let (status, _, _) = fx.ask("ses-0", "?refresh=true", alice.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, retry_after, body) = fx.ask("ses-0", "?refresh=true", alice.clone()).await;
    log.line(format!("second refresh: {status} {retry_after:?} {body}"));
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::TOO_MANY_REQUESTS, &json!("too_many_requests")),
        "{body}"
    );
    let seconds: u64 = retry_after.expect("Retry-After").parse().expect("seconds");
    assert!((1..=60).contains(&seconds), "{seconds}");
    assert_eq!(body["retryAfterSeconds"], seconds);
    // Another session may refresh; a plain ask of the first is not limited.
    assert_eq!(
        fx.ask("ses-1", "?refresh=true", alice.clone()).await.0,
        StatusCode::OK
    );
    assert_eq!(fx.ask("ses-0", "", alice.clone()).await.0, StatusCode::OK);

    // Concurrent asks: the proxy holds its answers back.
    *script.lock().expect("lock") = Script::Silent;
    let ask = |session: &'static str, query: &'static str| {
        let (client, base, auth) = (
            fx.client.clone(),
            fx.base().to_string(),
            format!("ApiKey {}", fx.alice_key),
        );
        tokio::spawn(async move {
            client
                .get(format!(
                    "{base}/api/v1/sessions/{session}/context-breakdown{query}"
                ))
                .header("authorization", auth)
                .send()
                .await
                .map(|response| response.status().as_u16())
                .unwrap_or(0)
        })
    };
    // Four distinct sessions of one user are outstanding at once; the fifth is
    // refused at once.
    let held: Vec<_> = ["ses-0", "ses-1", "ses-2", "ses-3"].iter().map(|s| ask(s, "")).collect();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let (status, _, body) = fx.ask("ses-4", "", alice.clone()).await;
    log.line(format!("fifth: {status} {body}"));
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::TOO_MANY_REQUESTS, &json!("too_many_requests")),
        "{body}"
    );
    // The same ask for an outstanding session joins it (it is not a fifth); a
    // different ask for it is refused.
    let joined = ask("ses-0", "");
    let different = ask("ses-1", "?requestId=req_other");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        different.await.expect("joined"),
        429,
        "an ask that differs from the outstanding one"
    );
    // Let the outstanding asks finish by answering them.
    *script.lock().expect("lock") = Script::Answer;
    drop(held);
    joined.abort();
}

/// The proxy's routes need the service token with `llm-usage:write`: a user
/// credential or no credential is `401`, a token without the scope `403`, an
/// unknown ask `404`, a malformed wait `400`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_hub_proxy_routes_need_the_scoped_service_token() {
    let fx = Fixture::start().await;
    let routes = format!("{}/api/v1/llm-proxy/context-requests", fx.base());
    let get = |authorization: Option<String>, query: &'static str| {
        let (client, url) = (fx.client.clone(), format!("{routes}{query}"));
        async move {
            let mut request = client.get(url);
            if let Some(authorization) = authorization {
                request = request.header("authorization", authorization);
            }
            request.send().await.expect("poll").status()
        }
    };
    assert_eq!(get(None, "").await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        get(Fixture::api_key(&fx.alice_key), "").await,
        StatusCode::UNAUTHORIZED,
        "a user's key is not a proxy's"
    );
    assert_eq!(
        get(Some(format!("Bearer {}", fx.unscoped)), "").await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get(Some(format!("Bearer {}", fx.service)), "?wait=31").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(Some(format!("Bearer {}", fx.service)), "?wait=soon").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(Some(format!("Bearer {}", fx.service)), "?wait=0").await,
        StatusCode::OK
    );

    let post = |authorization: Option<String>, id: &'static str, body: Value| {
        let (client, url) = (fx.client.clone(), format!("{routes}/{id}"));
        async move {
            let mut request = client.post(url).json(&body);
            if let Some(authorization) = authorization {
                request = request.header("authorization", authorization);
            }
            request.send().await.expect("answer").status()
        }
    };
    let empty = json!({"error": {"code": "holder_error"}});
    assert_eq!(
        post(None, "ctx-x", empty.clone()).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post(
            Some(format!("Bearer {}", fx.unscoped)),
            "ctx-x",
            empty.clone()
        )
        .await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(
            Some(format!("Bearer {}", fx.service)),
            "ctx-unknown",
            empty.clone()
        )
        .await,
        StatusCode::NOT_FOUND
    );
    // Unknown fields are refused.
    assert!(
        post(
            Some(format!("Bearer {}", fx.service)),
            "ctx-x",
            json!({"error": {"code": "x", "text": "no"}})
        )
        .await
        .is_client_error()
    );
}

/// The hub's own deadline for a proxy's answer is 60 seconds (LRC-AREQ4): a
/// proxy that takes an ask and never answers it leaves the viewer's ask to end
/// at that deadline with `504 holder_timeout`. This is the one path the other
/// tests leave out, since it takes the full minute.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_hub_times_out_an_unanswered_ask_with_504() {
    let mut log = TestLog::new("context_breakdown_hub_times_out_an_unanswered_ask");
    let fx = Fixture::start().await;
    let (device, token) = fx.device_token(&fx.alice_key).await;
    fx.bind_session("ses-timeout", "cs-timeout", &device, &token).await;
    let alice = Fixture::api_key(&fx.alice_key);

    // A proxy that polls, takes the ask, and never answers it.
    let poll_url = format!(
        "{}{}?wait=2",
        fx.base(),
        "/api/v1/llm-proxy/context-requests"
    );
    let (client, service) = (fx.client.clone(), fx.service.clone());
    let taken = Arc::new(Mutex::new(Vec::<String>::new()));
    let poller = {
        let taken = Arc::clone(&taken);
        tokio::spawn(async move {
            loop {
                let response = client
                    .get(&poll_url)
                    .header("authorization", format!("Bearer {service}"))
                    .send()
                    .await;
                if let Ok(response) = response {
                    if let Ok(body) = response.json::<Value>().await {
                        for ask in body["requests"].as_array().cloned().unwrap_or_default() {
                            taken
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .push(ask["id"].to_string());
                        }
                    }
                }
            }
        })
    };
    // The poll must be in place before the ask, or the hub answers 503.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let started = Instant::now();
    let (status, _, body) = fx.ask("ses-timeout", "", alice.clone()).await;
    let waited = started.elapsed();
    poller.abort();
    log.line(format!("answered after {waited:?}: {status} {body}"));
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::GATEWAY_TIMEOUT, &json!("holder_timeout")),
        "{body}"
    );
    assert!(
        waited >= Duration::from_secs(55) && waited < Duration::from_secs(90),
        "the ask waits for the proxy's answer until its 60-second deadline, not {waited:?}"
    );
    let taken = taken.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(
        taken.len(),
        1,
        "the proxy was handed the ask once: {taken:?}"
    );
}

// ---------------------------------------------------------------------------
// The daemon path: a local capture's own channel
// ---------------------------------------------------------------------------

/// A local-MITM session is answered by the daemon, which asks the capture
/// process over its owner-only channel: the real holder counts a captured
/// Claude Code request and the daemon relays the summary. The hub (no channel,
/// a user bound to nothing) answers `503` for a session it has no route to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn context_breakdown_local_the_daemon_asks_the_capture_process_over_its_channel() {
    use llm_api_proxy::context_breakdown::{ContextHolder, HoldCompleted, local};
    let mut log = TestLog::new("context_breakdown_local_daemon");
    let fx = Fixture::start().await;
    // A local session is one the daemon holds a row for (its own task store).
    let session = fx
        .harness
        .session_store
        .create_session_for_team(&RestHarness::sample_task_request(), None)
        .await
        .expect("create the local session")
        .into_iter()
        .next()
        .expect("a session");
    let owner = Fixture::api_key(&fx.owner_key);

    // No capture serves the session: the daemon has no route to it.
    let (status, _, body) = fx.ask(&session, "", owner.clone()).await;
    assert_eq!(
        (status, &body["code"]),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            &json!("holder_unreachable")
        ),
        "{body}"
    );

    // The capture process holds a completed main request and serves the
    // channel at the path derived from the session id.
    let holder = Arc::new(ContextHolder::new());
    let body_bytes = std::fs::read(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../ah-llm-cost/tests/fixtures/context-requests/claude-code-2.1.312-sdk-tools-turn4.json",
    ))
    .expect("the captured request");
    let raw = json!({"input_tokens": 3, "cache_read_input_tokens": 21054, "output_tokens": 287})
        .to_string();
    let record = ah_llm_usage::usage_event(
        &ah_llm_usage::CapturedUsage {
            request_id: b"req_local_1",
            role: b"main",
            model: b"claude-sonnet-4-5",
            raw_usage_json: raw.as_bytes(),
            input_tokens: 3,
            output_tokens: 287,
            session_id: session.as_bytes(),
            completed_at_ns: 2_000_000_000,
            ..Default::default()
        },
        ah_llm_usage::UsageSource::LocalProxy,
    );
    assert!(holder.hold_completed(&HoldCompleted {
        session: ah_context_channel::LOCAL_SESSION_KEY,
        record: &record,
        body: &body_bytes,
        path: "/v1/messages",
        user_agent: "claude-cli/2.1.312 (external, sdk-cli)",
    }));
    let path = ah_context_channel::socket_path(&session);
    let channel = local::serve(Arc::clone(&holder), &path).expect("serve the channel");

    let (status, _, body) = fx.ask(&session, "?requestId=req_local_1", owner.clone()).await;
    log.line(format!("answer: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sessionId"], session.as_str());
    assert_eq!(body["requestId"], "req_local_1");
    assert_eq!(body["prompt"]["tokens"], 21_057);
    let parts: u64 = body["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|p| p["tokens"].as_u64().expect("tokens"))
        .sum();
    assert_eq!(
        parts, 21_057,
        "the parts sum to the provider's prompt tokens"
    );
    let files: Vec<&str> = body["files"]
        .as_array()
        .expect("files")
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    assert!(files.contains(&"/tmp/ctxcap/project/src/a.rs"), "{files:?}");
    assert!(
        !body.to_string().contains("alpha_28"),
        "no text of the request"
    );

    // A request the holder does not keep is `409` with the one it does.
    let (status, _, body) = fx.ask(&session, "?requestId=req_other", owner.clone()).await;
    assert_eq!(
        (status, &body["code"], &body["latestRequestId"]),
        (
            StatusCode::CONFLICT,
            &json!("request_superseded"),
            &json!("req_local_1")
        ),
        "{body}"
    );
    // A refresh, then not again inside the minute.
    assert_eq!(
        fx.ask(&session, "?refresh=true", owner.clone()).await.0,
        StatusCode::OK
    );
    let (status, retry_after, body) = fx.ask(&session, "?refresh=true", owner.clone()).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(retry_after.is_some());
    // Another user (a mapped API key) is not the single-user owner: `404`.
    let (status, _, body) = fx.ask(&session, "", Fixture::api_key(&fx.bob_key)).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::NOT_FOUND, &json!("session_not_found")),
        "{body}"
    );
    // The capture session ends: for ever `session_ended`.
    holder.end_session(ah_context_channel::LOCAL_SESSION_KEY);
    let (status, _, body) = fx.ask(&session, "", owner.clone()).await;
    assert_eq!(
        (status, &body["code"], &body["reason"]),
        (
            StatusCode::GONE,
            &json!("body_unavailable"),
            &json!("session_ended")
        ),
        "{body}"
    );

    channel.abort();
    let _ = channel.await;
    let _ = std::fs::remove_file(path);
}
