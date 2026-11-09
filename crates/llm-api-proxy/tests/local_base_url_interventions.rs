// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device's local base-URL proxy under ACS-M2
//! (`specs/3rd-Party-Agents/Credential-Switching.md` § Configuration flags
//! (ACS-M2), decisions Q3 and Q6; review rows 9 and 10 of
//! `specs/3rd-Party-Agents/Credential-Substitution-Review.md`).
//!
//! - **Q6, row 10.** A session prepared over `/prepare-session` (as
//!   `ah agent start --llm-api-proxy-url` prepares one) forwards the
//!   agent's own headers to the provider and replaces only the credential:
//!   the agent's `User-Agent`, beta and version headers, SDK and session
//!   headers reach the provider unchanged, while its key (the session key)
//!   and any account identity it claims are replaced by the account's. The
//!   same holds for the request a credential switch re-sends.
//! - **Q3, row 9.** The forged Claude Code identity of the subscription path
//!   is cloaking: a session whose provider does not carry the cloaking
//!   permission is refused with `llm_proxy_cloaking_disabled` before
//!   anything reaches the provider, and one that carries it is served as
//!   before.
//!
//! Every test runs the real `llm-api-proxy proxy` binary as a separate
//! process, as `account_limits_recording.rs` does.
//!
//! # Mocks
//!
//! - **Recording upstream** (this file, `Upstream`): a loopback HTTP server
//!   that records every request's headers and answers `401` or `200` by the
//!   credential it is shown. Justification: no test may present a key to a
//!   real provider, and the assertions are about the exact header set the
//!   proxy sent, which no existing fixture records in full.
//!
//! Every key, token, account and session id below is an invented test value.

#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};

/// How long a test waits for the proxy to start.
const DEADLINE: Duration = Duration::from_secs(30);

const SESSION_KEY: &str = "sk-session-acs-m2-invented";
const ACCOUNT_KEY_A: &str = "invented-anthropic-api-key-account-a";
const ACCOUNT_KEY_B: &str = "invented-anthropic-api-key-account-b";
const OPENAI_ACCOUNT_KEY: &str = "invented-openai-api-key-account";
const SUBSCRIPTION_TOKEN: &str = "sk-ant-oat01-invented-acs-m2-subscription";

/// The agent's own headers that are not credentials: each must reach the
/// provider byte for byte (Q6).
const AGENT_ANTHROPIC_HEADERS: &[(&str, &str)] = &[
    ("user-agent", "claude-cli/2.1.300 (external, cli)"),
    ("anthropic-version", "2023-06-01"),
    (
        "anthropic-beta",
        "claude-code-20250219,interleaved-thinking-2025-05-14",
    ),
    ("x-app", "cli"),
    ("x-stainless-lang", "js"),
    ("x-stainless-os", "Linux"),
    ("x-stainless-retry-count", "0"),
    (
        "x-claude-code-session-id",
        "5d0c7a1b-9e2f-4a3b-8c4d-6e7f8a9b0c1d",
    ),
];

const AGENT_OPENAI_HEADERS: &[(&str, &str)] = &[
    ("user-agent", "codex_cli_rs/0.162.1 (Linux 6.18; x86_64)"),
    ("originator", "codex_cli_rs"),
    ("session_id", "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"),
    ("x-stainless-lang", "rust"),
];

// ---------------------------------------------------------------------------
// Per-test log directory
// ---------------------------------------------------------------------------

/// A test's working directory with the proxy's logs, kept and printed when
/// the test fails.
struct TestDir {
    dir: Option<tempfile::TempDir>,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("acs-m2-device-{name}-"))
            .tempdir()
            .expect("create the test directory");
        Self { dir: Some(dir) }
    }

    fn path(&self) -> &Path {
        self.dir.as_ref().expect("directory present").path()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Some(dir) = self.dir.take() {
                let kept = dir.keep();
                let mut report = format!("test logs: {}", kept.display());
                for name in ["proxy.stdout", "proxy.stderr"] {
                    let path = kept.join(name);
                    if let Ok(metadata) = std::fs::metadata(&path) {
                        report.push_str(&format!(
                            "\n  {} ({} bytes)",
                            path.display(),
                            metadata.len()
                        ));
                    }
                }
                let _ = writeln!(std::io::stderr().lock(), "{report}");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The recording upstream
// ---------------------------------------------------------------------------

/// One request the upstream received: its path and every header, names
/// lowercased, repeated names kept in order.
#[derive(Clone, Debug)]
struct Received {
    path: String,
    headers: Vec<(String, String)>,
}

impl Received {
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    fn one(&self, name: &str) -> Option<&str> {
        let values = self.all(name);
        assert!(
            values.len() <= 1,
            "{name} was sent {} times: {values:?}",
            values.len()
        );
        values.first().copied()
    }

    /// The header names, without their values: safe to print in an
    /// assertion message, since some carry invented credentials.
    fn names(&self) -> Vec<&str> {
        self.headers.iter().map(|(name, _)| name.as_str()).collect()
    }
}

#[derive(Clone, Default)]
struct UpstreamState {
    received: Arc<Mutex<Vec<Received>>>,
    /// Credentials answered with `401`.
    refused: Arc<Vec<String>>,
}

struct Upstream {
    url: String,
    state: UpstreamState,
    task: tokio::task::JoinHandle<()>,
}

impl Upstream {
    async fn start(refused: &[&str]) -> Self {
        let state = UpstreamState {
            received: Arc::default(),
            refused: Arc::new(refused.iter().map(|value| value.to_string()).collect()),
        };
        let app = Router::new()
            .route("/v1/messages", post(answer_anthropic))
            .route("/v1/chat/completions", post(answer_openai))
            .with_state(state.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the upstream");
        let addr: SocketAddr = listener.local_addr().expect("upstream address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the upstream");
        });
        Self {
            url: format!("http://{addr}"),
            state,
            task,
        }
    }

    fn received(&self) -> Vec<Received> {
        self.state.received.lock().expect("upstream record").clone()
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn record(state: &UpstreamState, path: &str, headers: &HeaderMap) -> Option<String> {
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_ascii_lowercase(),
                value.to_str().unwrap_or("<non-ascii>").to_string(),
            )
        })
        .collect();
    let credential = headers
        .iter()
        .find(|(name, _)| name == "x-api-key")
        .map(|(_, value)| value.clone())
        .or_else(|| {
            headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .and_then(|(_, value)| value.strip_prefix("Bearer ").map(str::to_string))
        });
    state.received.lock().expect("upstream record").push(Received {
        path: path.to_string(),
        headers,
    });
    credential
}

async fn answer_anthropic(State(state): State<UpstreamState>, headers: HeaderMap) -> Response {
    let credential = record(&state, "/v1/messages", &headers);
    if credential.is_some_and(|credential| state.refused.contains(&credential)) {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({
                "type": "error",
                "error": {"type": "authentication_error", "message": "invalid x-api-key"}
            })),
        )
            .into_response();
    }
    axum::Json(json!({
        "id": "msg_acs_m2_0001",
        "type": "message",
        "role": "assistant",
        "model": "claude-fixture",
        "content": [{"type": "text", "text": "fixture reply"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 2}
    }))
    .into_response()
}

async fn answer_openai(State(state): State<UpstreamState>, headers: HeaderMap) -> Response {
    record(&state, "/v1/chat/completions", &headers);
    axum::Json(json!({
        "id": "chatcmpl-acs-m2",
        "object": "chat.completion",
        "created": 1,
        "model": "gpt-fixture",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "fixture reply"},
            "finish_reason": "stop"
        }],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
    }))
    .into_response()
}

// ---------------------------------------------------------------------------
// The real proxy process
// ---------------------------------------------------------------------------

struct ProxyProcess {
    url: String,
    _child: tokio::process::Child,
    client: reqwest::Client,
}

impl ProxyProcess {
    async fn start(dir: &Path) -> Self {
        let stdout: PathBuf = dir.join("proxy.stdout");
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
        // The proxy must not see the ambient Agent Harbor or provider
        // configuration of whoever runs the test.
        for (name, _) in std::env::vars_os() {
            if let Some(name) = name.to_str() {
                let ambient = ["AH_", "ANTHROPIC_", "OPENAI_", "CLAUDE", "CODEX_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix));
                if ambient {
                    command.env_remove(name);
                }
            }
        }
        command
            .args([
                "proxy",
                "--port",
                "0",
                "--provider",
                "anthropic",
                "--api-key",
                "invented-unused-default-provider-key",
            ])
            .env("RUST_LOG", "info,llm_api_proxy=debug")
            .stdout(std::fs::File::create(&stdout).expect("proxy stdout file"))
            .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("proxy stderr file"))
            .kill_on_drop(true);
        let child = command.spawn().expect("start llm-api-proxy");
        let started = Instant::now();
        let port = loop {
            let announced = std::fs::read_to_string(&stdout).unwrap_or_default();
            if let Some(port) = announced.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                break port;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "llm-api-proxy never announced its port"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        Self {
            url: format!("http://127.0.0.1:{port}"),
            _child: child,
            client: reqwest::Client::new(),
        }
    }

    /// `/prepare-session` for one provider, as `ah agent start` sends it.
    async fn prepare(&self, provider: Value) {
        let provider_name = provider["name"].as_str().expect("provider name").to_string();
        let auto_switch = provider["alternate_credentials"]
            .as_array()
            .is_some_and(|alternates| !alternates.is_empty());
        let answer: Value = self
            .client
            .post(format!("{}/prepare-session", self.url))
            .json(&json!({
                "api_key": SESSION_KEY,
                "providers": [provider],
                "model_mappings": [],
                "default_provider": provider_name,
                "auto_switch_enabled": auto_switch,
            }))
            .send()
            .await
            .expect("prepare-session")
            .json()
            .await
            .expect("prepare-session answer");
        assert!(
            answer.get("error").is_none(),
            "prepare-session refused: {answer}"
        );
    }

    /// One Anthropic Messages request, sent with the agent's headers and the
    /// session key as its `x-api-key`.
    async fn anthropic_turn(&self, agent_headers: &[(&str, &str)]) -> (u16, String) {
        let mut request = self
            .client
            .post(format!("{}/v1/messages", self.url))
            .header("x-api-key", SESSION_KEY);
        for (name, value) in agent_headers {
            request = request.header(*name, *value);
        }
        let response = request
            .json(&json!({
                "model": "claude-fixture",
                "max_tokens": 16,
                "messages": [{"role": "user", "content": "hello"}]
            }))
            .send()
            .await
            .expect("messages through the proxy");
        let status = response.status().as_u16();
        (status, response.text().await.expect("body"))
    }

    /// One OpenAI Chat Completions request with the agent's headers.
    async fn openai_turn(&self, agent_headers: &[(&str, &str)]) -> (u16, String) {
        let mut request = self
            .client
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(SESSION_KEY);
        for (name, value) in agent_headers {
            request = request.header(*name, *value);
        }
        let response = request
            .json(&json!({
                "model": "gpt-fixture",
                "messages": [{"role": "user", "content": "hello"}]
            }))
            .send()
            .await
            .expect("chat completions through the proxy");
        let status = response.status().as_u16();
        (status, response.text().await.expect("body"))
    }
}

/// Headers an agent (or a client posing as one) may send that the proxy must
/// never forward: its cookie, the proxy's own control headers, which only the
/// proxy may set, and the connection's own headers. `accept-encoding` is the
/// agent's wish for its own connection; forwarding it would stop the proxy's
/// client decoding the answer. Its value here is one no HTTP client sends
/// by itself, so finding it upstream can only mean it was forwarded.
const NEVER_FORWARDED: &[(&str, &str)] = &[
    ("cookie", "invented-session-cookie=1"),
    ("x-ah-e2e-role", "main_agent"),
    ("x-scenario-name", "invented-scenario"),
    ("proxy-authorization", "Basic aW52ZW50ZWQ6aW52ZW50ZWQ="),
    ("accept-encoding", "invented-encoding;q=1.0"),
];

fn assert_never_forwarded(received: &Received) {
    for (name, _) in NEVER_FORWARDED {
        let sent: Vec<&str> = received.all(name);
        let agents =
            NEVER_FORWARDED.iter().find(|(never, _)| never == name).map(|(_, value)| *value);
        assert!(
            !sent.iter().any(|value| Some(*value) == agents),
            "the agent's {name} must not reach the provider"
        );
    }
}

fn assert_agent_headers_kept(received: &Received, agent_headers: &[(&str, &str)]) {
    for (name, value) in agent_headers {
        assert_eq!(
            received.one(name),
            Some(*value),
            "the agent's {name} must reach the provider unchanged (Q6); the provider saw {:?}",
            received.names()
        );
    }
}

/// Q6, review row 10: an Anthropic API-key session forwards every header of
/// the agent's own and replaces only the credential. The agent's key is the
/// session key, which must never reach the provider; the account's key is
/// sent once, as `x-api-key`.
#[tokio::test]
async fn base_url_proxy_forwards_the_agent_headers_and_replaces_only_the_credential() {
    let dir = TestDir::new("forward-anthropic");
    let upstream = Upstream::start(&[]).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(json!({
            "name": "anthropic",
            "base_url": upstream.url,
            "headers": {"x-api-key": ACCOUNT_KEY_A},
            "auth_mode": "api_key",
        }))
        .await;

    let mut sent: Vec<(&str, &str)> = AGENT_ANTHROPIC_HEADERS.to_vec();
    sent.extend_from_slice(NEVER_FORWARDED);
    let (status, body) = proxy.anthropic_turn(&sent).await;
    assert_eq!(status, 200, "the request is served: {body}");

    let received = upstream.received();
    assert_eq!(received.len(), 1, "one request reached the provider");
    let request = &received[0];
    assert_eq!(request.path, "/v1/messages");
    assert_agent_headers_kept(request, AGENT_ANTHROPIC_HEADERS);
    assert_never_forwarded(request);
    assert_eq!(
        request.one("x-api-key"),
        Some(ACCOUNT_KEY_A),
        "the credential is replaced by the account's, once"
    );
    assert_eq!(
        request.one("authorization"),
        None,
        "no second credential is added"
    );
    assert!(
        request.headers.iter().all(|(_, value)| !value.contains(SESSION_KEY)),
        "the session key never reaches the provider; the provider saw {:?}",
        request.names()
    );
}

/// Q6 for an OpenAI-format session: the agent's identity headers are kept;
/// its bearer and any account it claims (`chatgpt-account-id`,
/// `openai-organization`) are replaced by the account's credential.
#[tokio::test]
async fn base_url_proxy_replaces_the_agents_bearer_and_account_claims_on_openai() {
    let dir = TestDir::new("forward-openai");
    let upstream = Upstream::start(&[]).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(json!({
            "name": "openai",
            "base_url": upstream.url,
            "headers": {"authorization": format!("Bearer {OPENAI_ACCOUNT_KEY}")},
            "auth_mode": "api_key",
        }))
        .await;

    let mut sent: Vec<(&str, &str)> = AGENT_OPENAI_HEADERS.to_vec();
    sent.push(("chatgpt-account-id", "invented-agent-claimed-account"));
    sent.push(("openai-organization", "org-invented-agent-claimed"));
    sent.push(("openai-project", "proj_invented_agent_claimed"));
    let (status, body) = proxy.openai_turn(&sent).await;
    assert_eq!(status, 200, "the request is served: {body}");

    let received = upstream.received();
    assert_eq!(received.len(), 1, "one request reached the provider");
    let request = &received[0];
    assert_eq!(request.path, "/v1/chat/completions");
    assert_agent_headers_kept(request, AGENT_OPENAI_HEADERS);
    assert_eq!(
        request.one("authorization"),
        Some(format!("Bearer {OPENAI_ACCOUNT_KEY}").as_str()),
        "the bearer is the account's, once"
    );
    assert_eq!(
        request.one("chatgpt-account-id"),
        None,
        "an account the agent claims is not forwarded"
    );
    assert_eq!(request.one("openai-organization"), None);
    assert_eq!(request.one("openai-project"), None);
}

/// Q6 with a switch (review row 10, column S): the request the proxy
/// re-sends on the alternate account carries the agent's headers too, with
/// only the credential changed.
#[tokio::test]
async fn base_url_proxy_keeps_the_agent_headers_when_it_switches_credentials() {
    let dir = TestDir::new("forward-switch");
    let upstream = Upstream::start(&[ACCOUNT_KEY_A]).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(json!({
            "name": "anthropic",
            "base_url": upstream.url,
            "headers": {"x-api-key": ACCOUNT_KEY_A},
            "auth_mode": "api_key",
            "alternate_credentials": [{
                "account_name": "invented-account-b",
                "headers": {"x-api-key": ACCOUNT_KEY_B},
                "priority": 1
            }],
        }))
        .await;

    let (status, body) = proxy.anthropic_turn(AGENT_ANTHROPIC_HEADERS).await;
    assert_eq!(status, 200, "the alternate serves the request: {body}");

    let received = upstream.received();
    let keys: Vec<Option<&str>> = received.iter().map(|request| request.one("x-api-key")).collect();
    assert_eq!(
        keys.last().copied().flatten(),
        Some(ACCOUNT_KEY_B),
        "the request was served by the alternate"
    );
    assert!(
        keys.contains(&Some(ACCOUNT_KEY_A)),
        "the refused account was tried first"
    );
    for request in &received {
        assert_agent_headers_kept(request, AGENT_ANTHROPIC_HEADERS);
    }
}

/// Q3, review row 9: without the cloaking permission a subscription login is
/// refused on the base-URL path before anything reaches the provider.
#[tokio::test]
async fn base_url_proxy_refuses_a_subscription_login_without_cloaking() {
    let dir = TestDir::new("cloaking-off");
    let upstream = Upstream::start(&[]).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(json!({
            "name": "anthropic",
            "base_url": upstream.url,
            "headers": {"authorization": format!("Bearer {SUBSCRIPTION_TOKEN}")},
            "auth_mode": "o_auth_subscription",
        }))
        .await;

    let (status, body) = proxy.anthropic_turn(AGENT_ANTHROPIC_HEADERS).await;
    assert_eq!(status, 403, "the request is refused: {body}");
    assert!(
        body.contains("llm_proxy_cloaking_disabled"),
        "the refusal names its code: {body}"
    );
    assert!(
        !body.contains(SUBSCRIPTION_TOKEN),
        "the refusal does not echo the credential"
    );
    assert!(
        upstream.received().is_empty(),
        "nothing reached the provider"
    );
}

/// Q3, the positive control of the test above, one variable changed: with
/// the cloaking permission the session is served by the subscription path
/// as before, with its forged Claude Code identity.
#[tokio::test]
async fn base_url_proxy_cloaks_a_subscription_login_only_when_allowed() {
    let dir = TestDir::new("cloaking-on");
    let upstream = Upstream::start(&[]).await;
    let proxy = ProxyProcess::start(dir.path()).await;
    proxy
        .prepare(json!({
            "name": "anthropic",
            "base_url": upstream.url,
            "headers": {"authorization": format!("Bearer {SUBSCRIPTION_TOKEN}")},
            "auth_mode": "o_auth_subscription",
            "cloaking": true,
        }))
        .await;

    let (status, body) = proxy.anthropic_turn(AGENT_ANTHROPIC_HEADERS).await;
    assert_eq!(status, 200, "the cloaked request is served: {body}");
    let received = upstream.received();
    assert_eq!(received.len(), 1, "one request reached the provider");
    let user_agent = received[0].one("user-agent").unwrap_or_default();
    assert!(
        user_agent.starts_with("claude-cli/") && user_agent != AGENT_ANTHROPIC_HEADERS[0].1,
        "the cloaked request carries the proxy's forged identity, not the agent's: {user_agent}"
    );
    assert_eq!(
        received[0].one("authorization"),
        Some(format!("Bearer {SUBSCRIPTION_TOKEN}").as_str())
    );
    let headers: BTreeMap<&str, usize> =
        received[0].names().into_iter().fold(BTreeMap::new(), |mut counts, name| {
            *counts.entry(name).or_default() += 1;
            counts
        });
    assert_eq!(headers.get("authorization"), Some(&1));
}
