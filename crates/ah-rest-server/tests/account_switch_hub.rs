// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! The hub's side of the operator-initiated account switch
//! (`just test-rust-package ah-rest-server account_switch_hub`;
//! `specs/REST-Service/API.md` § Switch Session Account;
//! `specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated switch
//! and ASTR-AREQ1; milestone M7 of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! The real `ah-rest-server` runs on a loopback port through [`RestHarness`]
//! (single-user mode with the shared owner key and two per-user API keys), and
//! every request is real HTTP.
//!
//! # Mocks
//!
//! One stand-in, justified: **the remote proxy** (`Proxy`, below) is a task
//! that does what the real proxy does at the hub's two routes (long-poll `GET
//! /api/v1/llm-proxy/switch-requests`, answer on `POST
//! /api/v1/llm-proxy/switch-requests/{id}`) with the real service token, and
//! answers with a switch or an error the test scripts, so each status of the
//! endpoint (the hub's validation, authorization, relaying and recording) can
//! be provoked deterministically. The real proxy process choosing and
//! re-binding accounts, with two enrolled accounts and the upstream replayed,
//! is covered end to end by `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
//! (`e2e_remote_proxy_account_switch_*`).
//!
//! Each test writes its full transcript to its own log file and prints the path
//! only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-account-switch-logs");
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
    /// The task controller the server delivers prompts through.
    controller: Arc<TestTaskController>,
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
        let controller = Arc::new(TestTaskController::new());
        let harness = RestHarness::start_with_config(Arc::clone(&controller) as _, config).await;
        let mut fixture = Self {
            harness,
            controller,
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

    /// `POST /api/v1/sessions/{id}/account-switch` with `body` as
    /// `authorization`: the status, `Retry-After` and the JSON answer.
    async fn switch(
        &self,
        session: &str,
        body: Option<&str>,
        authorization: Option<String>,
    ) -> (StatusCode, Option<String>, Value) {
        let mut request = self.client.post(format!(
            "{}/api/v1/sessions/{session}/account-switch",
            self.base()
        ));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        if let Some(body) = body {
            request = request.header("content-type", "application/json").body(body.to_string());
        }
        let response = request.send().await.expect("switch");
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
}

// ---------------------------------------------------------------------------
// The stand-in proxy
// ---------------------------------------------------------------------------

/// What the stand-in proxy answers a switch with.
#[derive(Clone)]
enum Script {
    /// Moves the session: to the named target, or to `picked` for an
    /// automatic choice.
    Switched { picked: &'static str },
    /// Answers that it moved the session to the account it was on.
    NoMove,
    /// An error code (and the strategies it serves).
    Error(&'static str, Vec<&'static str>),
    /// Never answers.
    Silent,
}

/// The account every stand-in switch leaves.
const FROM: &str = "acct-a";

/// The switches the stand-in proxy was handed, and what it does about them.
struct Proxy {
    seen: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    /// Poll the hub with `token` and answer each switch by `script`.
    fn start(fx: &Fixture, token: String, script: Arc<Mutex<Script>>) -> Self {
        let (client, base) = (fx.client.clone(), fx.base().to_string());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let task = tokio::spawn(async move {
            loop {
                let response = client
                    .get(format!("{base}/api/v1/llm-proxy/switch-requests?wait=1"))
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
                        Script::Switched { picked } => {
                            let account = ask["target_account"].as_str().unwrap_or(picked);
                            json!({"result": {"previous_account": FROM, "account": account}})
                        }
                        Script::NoMove => {
                            json!({"result": {"previous_account": FROM, "account": FROM}})
                        }
                        Script::Error(code, strategies) => {
                            json!({"error": {"code": code, "strategies": strategies}})
                        }
                    };
                    let id = ask["id"].as_str().unwrap_or_default().to_string();
                    let _ = client
                        .post(format!("{base}/api/v1/llm-proxy/switch-requests/{id}"))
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
    async fn registered() {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A server with one session a proxy serves for alice (with a row on the hub,
/// so the switch is recorded) and the stand-in proxy polling.
struct Served {
    fx: Fixture,
    session: String,
    proxy: Proxy,
    script: Arc<Mutex<Script>>,
}

async fn served(first: Script) -> Served {
    let fx = Fixture::start().await;
    let session = fx
        .harness
        .session_store
        .create_session_for_team(&RestHarness::sample_task_request(), None)
        .await
        .expect("create the session")
        .into_iter()
        .next()
        .expect("a session");
    // The session's records are bound to the owner (the shared key), the
    // user a single-user daemon's caller is.
    let (device, token) = fx.device_token(&fx.owner_key).await;
    fx.bind_session(&session, "cs-1", &device, &token).await;
    let script = Arc::new(Mutex::new(first));
    let proxy = Proxy::start(&fx, fx.service.clone(), Arc::clone(&script));
    Proxy::registered().await;
    Served {
        fx,
        session,
        proxy,
        script,
    }
}

// ---------------------------------------------------------------------------
// The hub path
// ---------------------------------------------------------------------------

/// With no proxy polling the answer is `503` at once; a caller with no
/// credential is `401`, another user and a session that does not exist are
/// `404` (never told apart), and the proxy is asked of none of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_switch_authorization_and_an_absent_proxy() {
    let mut log = TestLog::new("account_switch_authorization");
    let fx = Fixture::start().await;
    let (device, token) = fx.device_token(&fx.alice_key).await;
    fx.bind_session("ses-1", "cs-1", &device, &token).await;
    let alice = Fixture::api_key(&fx.alice_key);

    let (status, _, body) = fx.switch("ses-1", Some("{}"), alice.clone()).await;
    log.line(format!("no poller: {status} {body}"));
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "holder_unreachable");

    let script = Arc::new(Mutex::new(Script::Switched { picked: "acct-b" }));
    let proxy = Proxy::start(&fx, fx.service.clone(), script);
    Proxy::registered().await;

    let (status, _, _) = fx.switch("ses-1", Some("{}"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, body) = fx.switch("ses-1", Some("{}"), Fixture::api_key(&fx.bob_key)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _, body) = fx.switch("ses-never", Some("{}"), alice.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    // A caller who may not act on a session is not told what its request
    // would have been refused for: even a bad body is a 404 first.
    let (status, _, body) = fx
        .switch(
            "ses-1",
            Some(r#"{"strategy":"cheapest"}"#),
            Fixture::api_key(&fx.bob_key),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        proxy.seen().is_empty(),
        "the proxy was never asked: {:?}",
        proxy.seen()
    );

    // The bound user is served.
    let (status, _, body) = fx.switch("ses-1", Some("{}"), alice).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(proxy.seen().len(), 1);

    // The proxy's routes take only its service token with the usage scope.
    for token in [None, Some(fx.unscoped.clone()), Some(device)] {
        let mut request = fx.client.get(format!("{}/api/v1/llm-proxy/switch-requests", fx.base()));
        if let Some(token) = &token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let status = request.send().await.expect("poll").status();
        let expected = match token {
            None => StatusCode::UNAUTHORIZED,
            Some(token) if token == fx.unscoped => StatusCode::FORBIDDEN,
            Some(_) => StatusCode::UNAUTHORIZED,
        };
        assert_eq!(status, expected);
    }
    // A user's API key is not a proxy's service token: it can neither read the
    // queue nor answer a switch, and neither can a service token without the
    // usage scope (the switches would otherwise be answerable by any caller).
    let answer = json!({"error": {"code": "pinned", "strategies": []}});
    for authorization in [
        format!("ApiKey {}", fx.alice_key),
        format!("Bearer {}", fx.alice_key),
    ] {
        let polled = fx
            .client
            .get(format!("{}/api/v1/llm-proxy/switch-requests", fx.base()))
            .header("authorization", &authorization)
            .send()
            .await
            .expect("poll");
        assert_eq!(polled.status(), StatusCode::UNAUTHORIZED, "{authorization}");
        let answered = fx
            .client
            .post(format!(
                "{}/api/v1/llm-proxy/switch-requests/sw-x",
                fx.base()
            ))
            .header("authorization", &authorization)
            .json(&answer)
            .send()
            .await
            .expect("answer");
        assert_eq!(
            answered.status(),
            StatusCode::UNAUTHORIZED,
            "{authorization}"
        );
    }
    let answered = fx
        .client
        .post(format!(
            "{}/api/v1/llm-proxy/switch-requests/sw-x",
            fx.base()
        ))
        .header("authorization", format!("Bearer {}", fx.unscoped))
        .json(&answer)
        .send()
        .await
        .expect("answer");
    assert_eq!(answered.status(), StatusCode::FORBIDDEN);
    let status = fx
        .client
        .get(format!(
            "{}/api/v1/llm-proxy/switch-requests?wait=31",
            fx.base()
        ))
        .header("authorization", format!("Bearer {}", fx.service))
        .send()
        .await
        .expect("poll")
        .status();
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A switch with a named target, with a strategy, with `auto` (answered as
/// `balanced`) and with no body is handed to the proxy as the spec says and
/// answered with `previous_account`, `account` and, for an automatic choice,
/// `strategy`; and the hub records `SessionAccountSwitched` (reason
/// `operator`) on the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_switch_forwards_the_choice_and_records_the_switch() {
    let mut log = TestLog::new("account_switch_forwards_and_records");
    let s = served(Script::Switched {
        picked: "acct-picked",
    })
    .await;
    let owner = Fixture::api_key(&s.fx.owner_key);

    // A named target: no strategy in the answer, none handed to the proxy.
    let (status, _, body) =
        s.fx.switch(
            &s.session,
            Some(r#"{"target_account":"acct-b"}"#),
            owner.clone(),
        )
        .await;
    log.line(format!("target: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"previous_account": FROM, "account": "acct-b"}));
    let asks = s.proxy.seen();
    assert_eq!(asks[0]["target_account"], "acct-b");
    assert!(asks[0].get("strategy").is_none(), "{}", asks[0]);
    assert_eq!(asks[0]["ah_session_id"], s.session.as_str());
    assert_eq!(asks[0]["capture_session_id"], "cs-1");

    // An automatic choice names its strategy: each of the three, `auto`
    // as `balanced`, and an empty body and no body as the default.
    for (request_body, strategy) in [
        (Some(r#"{"strategy":"highest-limit"}"#), "highest-limit"),
        (Some(r#"{"strategy":"round-robin"}"#), "round-robin"),
        (Some(r#"{"strategy":"balanced"}"#), "balanced"),
        (Some(r#"{"strategy":"auto"}"#), "balanced"),
        (Some("{}"), "balanced"),
        (None, "balanced"),
    ] {
        let (status, _, body) = s.fx.switch(&s.session, request_body, owner.clone()).await;
        log.line(format!("{request_body:?}: {status} {body}"));
        assert_eq!(status, StatusCode::OK, "{request_body:?}: {body}");
        assert_eq!(
            body,
            json!({"previous_account": FROM, "account": "acct-picked", "strategy": strategy}),
            "{request_body:?}"
        );
        let asked = s.proxy.seen().pop().expect("the ask");
        assert_eq!(asked["strategy"], strategy, "{request_body:?}: {asked}");
        assert!(asked.get("target_account").is_none(), "{asked}");
    }

    // The hub recorded each switch as the session's event, reason `operator`.
    let events = s.fx.harness.session_store.get_session_events(&s.session).await.expect("events");
    let switches: Vec<_> = events
        .iter()
        .filter_map(|event| event.account_event())
        .filter_map(|event| match event {
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched {
                from_account,
                to_account,
                reason,
                ..
            } => Some((from_account, to_account, reason)),
            _ => None,
        })
        .collect();
    log.line(format!("recorded: {switches:?}"));
    assert_eq!(switches.len(), 7, "{switches:?}");
    assert_eq!(
        switches[0],
        (
            Some(FROM.to_string()),
            "acct-b".to_string(),
            ah_domain_types::AccountLineageReason::Operator
        )
    );
    assert!(switches[1..].iter().all(|(from, to, reason)| {
        from.as_deref() == Some(FROM)
            && to == "acct-picked"
            && *reason == ah_domain_types::AccountLineageReason::Operator
    }));
}

/// A body naming both a target and a strategy, an unknown strategy, a label
/// where a name is expected and an unreadable body are `400`, list the
/// strategies the host serves, and ask nobody: nothing moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_switch_refuses_a_bad_request_without_asking_the_proxy() {
    let mut log = TestLog::new("account_switch_refuses_bad_requests");
    let s = served(Script::Switched {
        picked: "acct-picked",
    })
    .await;
    let owner = Fixture::api_key(&s.fx.owner_key);
    let served_names = json!(["balanced", "highest-limit", "round-robin"]);
    for (body, error) in [
        (
            r#"{"target_account":"acct-b","strategy":"balanced"}"#,
            "target_and_strategy",
        ),
        (
            r#"{"target_account":"acct-b","strategy":"auto"}"#,
            "target_and_strategy",
        ),
        (r#"{"strategy":"cheapest"}"#, "unknown_strategy"),
        (r#"{"strategy":"default"}"#, "unknown_strategy"),
        (r#"{"target_account":"claude:acct-b"}"#, "invalid_request"),
        (r#"{"target_account":""}"#, "invalid_request"),
        ("not json", "invalid_request"),
        (r#"{"strategy":"balanced","extra":1}"#, "invalid_request"),
    ] {
        let (status, _, answer) = s.fx.switch(&s.session, Some(body), owner.clone()).await;
        log.line(format!("{body}: {status} {answer}"));
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer["error"], error, "{body}: {answer}");
        assert_eq!(answer["strategies"], served_names, "{body}: {answer}");
    }
    assert!(
        s.proxy.seen().is_empty(),
        "nothing was asked: {:?}",
        s.proxy.seen()
    );
    let events = s.fx.harness.session_store.get_session_events(&s.session).await.expect("events");
    assert!(
        events.iter().all(|event| event.account_event().is_none_or(|event| !matches!(
            event,
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched { .. }
        ))),
        "nothing was recorded"
    );
}

/// Each refusal of the proxy is relayed with its status, and moves nothing: the
/// `409` reasons, the strategy the proxy does not serve (`400` with the names
/// it serves), a proxy that no longer holds the session (`503`) and an answer
/// that is not one (`502`). Nothing is recorded for any of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_switch_relays_the_proxys_refusals() {
    let mut log = TestLog::new("account_switch_relays_refusals");
    let s = served(Script::Switched {
        picked: "acct-picked",
    })
    .await;
    let owner = Fixture::api_key(&s.fx.owner_key);
    for (code, status, field, value) in [
        ("pinned", StatusCode::CONFLICT, "reason", "pinned"),
        (
            "no_alternate",
            StatusCode::CONFLICT,
            "reason",
            "no_alternate",
        ),
        (
            "target_not_permitted",
            StatusCode::CONFLICT,
            "reason",
            "target_not_permitted",
        ),
        (
            "session_unknown",
            StatusCode::SERVICE_UNAVAILABLE,
            "error",
            "holder_unreachable",
        ),
        (
            "something_else",
            StatusCode::BAD_GATEWAY,
            "error",
            "holder_error",
        ),
    ] {
        *s.script.lock().expect("lock") = Script::Error(code, Vec::new());
        let (got, _, body) =
            s.fx.switch(
                &s.session,
                Some(r#"{"target_account":"acct-b"}"#),
                owner.clone(),
            )
            .await;
        log.line(format!("{code}: {got} {body}"));
        assert_eq!(got, status, "{code}: {body}");
        assert_eq!(body[field], value, "{code}: {body}");
        if status == StatusCode::CONFLICT {
            assert!(
                body["message"].as_str().is_some_and(|message| !message.is_empty()),
                "a refusal is told in words: {body}"
            );
        }
    }
    // A strategy the proxy host does not serve: the names it serves.
    *s.script.lock().expect("lock") = Script::Error("unknown_strategy", vec!["balanced"]);
    let (status, _, body) =
        s.fx.switch(
            &s.session,
            Some(r#"{"strategy":"round-robin"}"#),
            owner.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "unknown_strategy");
    assert_eq!(body["strategies"], json!(["balanced"]));
    // A proxy that answers it moved the session nowhere is not believed.
    *s.script.lock().expect("lock") = Script::NoMove;
    let (status, _, body) = s.fx.switch(&s.session, Some("{}"), owner.clone()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    let events = s.fx.harness.session_store.get_session_events(&s.session).await.expect("events");
    assert!(
        events.iter().all(|event| event.account_event().is_none_or(|event| !matches!(
            event,
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched { .. }
        ))),
        "no refused switch was recorded"
    );
}

/// Two switches of one session do not race: while one waits for the proxy, a
/// second is `429` with `Retry-After`, and a session served by no proxy the hub
/// knows of (one a local capture serves, or that no proxy announced) is `503`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_switch_serializes_a_session_and_needs_a_serving_proxy() {
    let mut log = TestLog::new("account_switch_serializes");
    let s = served(Script::Silent).await;
    let owner = Fixture::api_key(&s.fx.owner_key);
    let first = {
        let (client, url, key) = (
            s.fx.client.clone(),
            format!(
                "{}/api/v1/sessions/{}/account-switch",
                s.fx.base(),
                s.session
            ),
            s.fx.owner_key.clone(),
        );
        tokio::spawn(async move {
            client
                .post(url)
                .header("authorization", format!("ApiKey {key}"))
                .header("content-type", "application/json")
                .body("{}")
                .send()
                .await
                .map(|response| response.status())
        })
    };
    // Wait until the proxy has been handed the first.
    for _ in 0..100 {
        if !s.proxy.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(s.proxy.seen().len(), 1);
    let (status, retry_after, body) = s.fx.switch(&s.session, Some("{}"), owner.clone()).await;
    log.line(format!("second: {status} {retry_after:?} {body}"));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(retry_after.as_deref(), Some("1"));
    first.abort();

    // A session of the caller's the hub has a row for and no proxy announced.
    let local =
        s.fx.harness
            .session_store
            .create_session_for_team(&RestHarness::sample_task_request(), None)
            .await
            .expect("create the local session")
            .into_iter()
            .next()
            .expect("a session");
    let (status, _, body) = s.fx.switch(&local, Some("{}"), owner).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "holder_unreachable");
}

// ---------------------------------------------------------------------------
// A granted Extension's switch (M9i deliverable 3)
// ---------------------------------------------------------------------------

/// The result a granted intent is answered with when it ran.
fn granted_result() -> ah_plugin_protocol::messages::IntentResultParams {
    ah_plugin_protocol::messages::IntentResultParams {
        request_id: "p:t1:switch".to_string(),
        plugin: "ci-status".to_string(),
        ok: true,
        error: None,
        extra: serde_json::Map::new(),
    }
}

/// M9i: an Extension's granted account switch switches the session at once,
/// with no confirmation (`specs/Intents.md` § Switch a session's account,
/// "From `extension` with the grant"): the core hands it to the session's
/// proxy as the operator's switch is, records it, and answers the Extension
/// `ok`; with no proxy serving the session it is `unavailable`, naming why,
/// and nothing moves. The agent-qualified `to` reaches the proxy as the bare
/// account name; with no `to` the proxy picks (the default strategy).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m9i_a_granted_extension_switch_switches_at_once() {
    use ah_rest_server::plugin_intents::{answer_switch, switch_target};
    let mut log = TestLog::new("m9i_granted_extension_switch");
    let s = served(Script::Switched {
        picked: "acct-picked",
    })
    .await;
    let tenant = ah_rest_server::plugin_sessions::tenant_of_org(ah_local_db::DEFAULT_TENANT_ID);

    let answer = answer_switch(
        tenant,
        &s.session,
        Some(switch_target("claude:acct-b").to_string()),
        granted_result(),
    )
    .await;
    log.line(format!("named: {answer:?}"));
    assert!(answer.ok, "{answer:?}");
    let asked = s.proxy.seen().pop().expect("the proxy was asked");
    assert_eq!(asked["target_account"], "acct-b", "{asked}");
    assert_eq!(asked["ah_session_id"], s.session.as_str());

    let answer = answer_switch(tenant, &s.session, None, granted_result()).await;
    log.line(format!("picked: {answer:?}"));
    assert!(answer.ok, "{answer:?}");
    let asked = s.proxy.seen().pop().expect("the proxy was asked");
    assert_eq!(asked["strategy"], "balanced", "{asked}");

    let events = s.fx.harness.session_store.get_session_events(&s.session).await.expect("events");
    let moved: Vec<String> = events
        .iter()
        .filter_map(|event| event.account_event())
        .filter_map(|event| match event {
            ah_domain_types::SessionAccountEvent::SessionAccountSwitched { to_account, .. } => {
                Some(to_account.clone())
            }
            _ => None,
        })
        .collect();
    log.line(format!("recorded: {moved:?}"));
    assert_eq!(
        moved,
        ["acct-b", "acct-picked"],
        "both switches are recorded"
    );

    // A session no proxy serves: unavailable, with the reason, and nothing
    // is asked.
    let before = s.proxy.seen().len();
    let answer = answer_switch(
        tenant,
        "01JM9INOPROXY",
        Some("acct-b".to_string()),
        granted_result(),
    )
    .await;
    log.line(format!("unserved: {answer:?}"));
    assert!(!answer.ok);
    let error = answer.error.expect("a reason");
    assert_eq!(
        error.code,
        ah_plugin_protocol::messages::INTENT_ERROR_UNAVAILABLE
    );
    assert!(
        error.message.contains("holder_unreachable"),
        "{}",
        error.message
    );
    assert_eq!(s.proxy.seen().len(), before, "nothing is asked");
}

// ---------------------------------------------------------------------------
// Credential rotation after an expired login (NI-AREQ3)
// ---------------------------------------------------------------------------

/// The events a recorder writes when the agent's turn ends on an expired
/// login (`specs/Session-Activity-States.md` § An expired login): its
/// published state with the reason, and the park with its `login_expired`
/// refinement.
fn expired_login_events(at_ms: u64) -> Vec<ah_rest_api_contract::SessionEvent> {
    let mut events = vec![
        ah_rest_api_contract::SessionEvent::session_activity_observation(
            "session.activity.state",
            format!(
                r#"{{"state":"waiting_on_operator","source":"claude-task-ledger","since":{at_ms},"reason":"login_expired"}}"#
            ),
            at_ms,
        ),
    ];
    events.extend(ah_rest_api_contract::SessionEvent::awaiting_input_pair(
        "claude-stop-hook",
        ah_rest_api_contract::AwaitingInputKind::LoginExpired,
        at_ms,
    ));
    events
}

impl Fixture {
    async fn park_on_expired_login(&self, session: &str) {
        // A session whose agent ended its turn on an expired login is running:
        // its agent sits at its prompt, and a prompt is delivered to it.
        self.harness
            .set_session_status(session, ah_rest_api_contract::SessionStatus::Running)
            .await;
        let now = u64::try_from(chrono::Utc::now().timestamp_millis()).expect("now");
        for event in expired_login_events(now) {
            self.harness
                .session_store
                .add_session_event(session, event)
                .await
                .expect("store the event");
        }
    }

    /// The session's inbox item, if it waits.
    async fn item(&self, session: &str) -> Option<Value> {
        let inbox: Value = self
            .client
            .get(format!("{}/api/v1/inbox", self.base()))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .send()
            .await
            .expect("GET /api/v1/inbox")
            .json()
            .await
            .expect("JSON");
        inbox["items"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|item| item["session"]["id"] == session)
            .cloned()
    }

    /// The session's item once its rotation has an outcome, waiting up to
    /// `within`; `None` when the session no longer waits.
    async fn rotated_item(
        &self,
        session: &str,
        within: Duration,
        log: &mut TestLog,
    ) -> Option<Value> {
        let until = tokio::time::Instant::now() + within;
        loop {
            let item = self.item(session).await;
            let settled = match &item {
                None => true,
                Some(item) => item["rotation"]["outcome"].as_str().is_some_and(|o| o != "rotating"),
            };
            if settled || tokio::time::Instant::now() >= until {
                log.line(format!("item: {item:?}"));
                return item;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn delivered(&self, session: &str) -> Vec<String> {
        self.controller
            .injected_frames(session)
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                ah_rest_server::test_harness::test_controller::InjectedFrame::Bytes(bytes) => {
                    Some(String::from_utf8_lossy(&bytes).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    async fn events(&self, session: &str) -> Vec<ah_rest_api_contract::SessionEvent> {
        self.harness.session_store.get_session_events(session).await.expect("events")
    }
}

/// NI-AREQ3, the switch path: a session a remote proxy serves parks on an
/// expired login, and credential rotation moves it to a permitted account
/// with the balanced strategy (recorded as `auth_failure`), resumes it with
/// the continuation prompt and releases its wait, with nobody acting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_login_is_rotated_to_another_account_and_the_session_resumes() {
    let mut log = TestLog::new("login_rotation_switched");
    let served = served(Script::Switched { picked: "acct-b" }).await;
    let fx = &served.fx;
    fx.park_on_expired_login(&served.session).await;

    let item = fx.rotated_item(&served.session, Duration::from_secs(20), &mut log).await;
    assert!(item.is_none(), "the wait was released: {item:?}");
    let asked = served.proxy.seen();
    log.line(format!("asked: {asked:?}"));
    assert_eq!(asked.len(), 1, "one switch, asked once: {asked:?}");
    assert_eq!(asked[0]["strategy"], "balanced");
    assert!(asked[0]["target_account"].is_null());

    let switched: Vec<_> = fx
        .events(&served.session)
        .await
        .into_iter()
        .filter_map(|event| match event {
            ah_rest_api_contract::SessionEvent::SessionAccountSwitched(switched) => Some(switched),
            _ => None,
        })
        .collect();
    assert_eq!(switched.len(), 1, "{switched:?}");
    assert_eq!(String::from_utf8_lossy(&switched[0].reason), "auth_failure");
    assert_eq!(String::from_utf8_lossy(&switched[0].to_account), "acct-b");

    let delivered = fx.delivered(&served.session).await;
    log.line(format!("delivered: {delivered:?}"));
    assert_eq!(delivered.len(), 1, "one continuation prompt: {delivered:?}");
    assert!(delivered[0].contains("acct-b"), "{delivered:?}");

    // Rotation runs once per wait: nothing more is asked or sent.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(served.proxy.seen().len(), 1);
    assert_eq!(fx.delivered(&served.session).await.len(), 1);
}

impl Fixture {
    /// Complete login request `id` as its login surface does once the
    /// person signed in (`POST /api/v1/login-requests/{id}/transition`).
    async fn complete_login(&self, id: &str) {
        let response = self
            .client
            .post(format!(
                "{}/api/v1/login-requests/{id}/transition",
                self.base()
            ))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&json!({"status": "completed"}))
            .send()
            .await
            .expect("transition");
        assert!(response.status().is_success(), "{}", response.status());
    }

    /// The login request `id`.
    async fn login_request(&self, id: &str) -> Value {
        self.client
            .get(format!("{}/api/v1/login-requests/{id}", self.base()))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .send()
            .await
            .expect("GET login request")
            .json()
            .await
            .expect("JSON")
    }

    /// Until the session no longer waits, up to `within`; whether it stopped.
    async fn released(&self, session: &str, within: Duration) -> bool {
        let until = tokio::time::Instant::now() + within;
        while tokio::time::Instant::now() < until {
            if self.item(session).await.is_none() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// The renewal path the tests below share: rotation raised a login
    /// request bound to `session`; completing it resumes the session with the
    /// continuation prompt and releases the wait.
    async fn renew_through_the_login_request(
        &self,
        item: &Value,
        session: &str,
        log: &mut TestLog,
    ) {
        assert_eq!(item["rotation"]["outcome"], "login_requested", "{item}");
        assert_eq!(item["rotation"]["actions"], json!(["send_login"]), "{item}");
        let request_id =
            item["rotation"]["loginRequestId"].as_str().expect("the request").to_string();
        let request = self.login_request(&request_id).await;
        log.line(format!("login request: {request}"));
        assert_eq!(request["status"], "pending", "{request}");
        assert_eq!(
            request["session_id"].as_str().or(request["sessionId"].as_str()),
            Some(session),
            "{request}"
        );
        assert!(
            self.delivered(session).await.is_empty(),
            "nothing is sent before the login"
        );

        self.complete_login(&request_id).await;
        assert!(
            self.released(session, Duration::from_secs(10)).await,
            "the wait was released"
        );
        let delivered = self.delivered(session).await;
        log.line(format!("delivered: {delivered:?}"));
        assert_eq!(delivered.len(), 1, "one continuation prompt: {delivered:?}");
        assert!(
            delivered[0].contains("Continue where you left off"),
            "{delivered:?}"
        );
        assert!(
            self.events(session).await.iter().any(|event| matches!(event,
                ah_rest_api_contract::SessionEvent::SessionResumed(resumed)
                    if resumed.deliverer == ah_rest_api_contract::SessionDeliverer::System)),
            "rotation recorded the resume"
        );
    }
}

/// NI-AREQ3, no permitted alternate: the proxy refuses the switch, so
/// rotation renews the login itself by raising a login request bound to the
/// session (operator decision, 2026-12-10); `send_login` stays an extra
/// action, and the request's completion resumes the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_login_with_no_alternate_raises_a_login_request_whose_completion_resumes() {
    let mut log = TestLog::new("login_rotation_no_alternate");
    let served = served(Script::Error("no_alternate", vec![])).await;
    let fx = &served.fx;
    fx.park_on_expired_login(&served.session).await;

    let item = fx
        .rotated_item(&served.session, Duration::from_secs(20), &mut log)
        .await
        .expect("the session still waits");
    assert_eq!(item["kind"], "login_expired");
    assert_eq!(item["rotation"]["reason"], "no_alternate", "{item}");
    assert_eq!(served.proxy.seen().len(), 1);
    fx.renew_through_the_login_request(&item, &served.session, &mut log).await;
}

/// NI-AREQ3, a login Agent Harbor does not hold: no remote proxy serves the
/// session (the agent's own login, behind this host's local proxy), so there
/// is nothing to switch, and rotation raises the login request at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_login_no_proxy_holds_raises_a_login_request() {
    let mut log = TestLog::new("login_rotation_no_holder");
    let fx = Fixture::start().await;
    let session = fx
        .harness
        .session_store
        .create_session_for_team(&RestHarness::sample_task_request(), None)
        .await
        .expect("create the session")
        .into_iter()
        .next()
        .expect("a session");
    fx.park_on_expired_login(&session).await;

    let item = fx
        .rotated_item(&session, Duration::from_secs(20), &mut log)
        .await
        .expect("the session still waits");
    assert_eq!(item["kind"], "login_expired");
    assert_eq!(item["rotation"]["reason"], "holder_unreachable", "{item}");
    fx.renew_through_the_login_request(&item, &session, &mut log).await;
}
