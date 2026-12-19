// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm-api-proxy proxy` authenticates its clients with the hub's device
//! tokens (specs/Remote-LLM-Proxy.md, RLP-AREQ10; SEC-861).
//!
//! Every test runs the real `llm-api-proxy proxy` binary as a separate
//! process against:
//!
//! - **A scripted hub** answering `POST /api/v1/llm-proxy/tokens/introspect`
//!   from a token table the test edits (issue, revoke). Justification: the
//!   real server's introspection contract is covered against the real server
//!   in `tests/server_introspection_verifier.rs`; here the hub must revoke a
//!   token at a chosen moment.
//! - **A recording provider** on loopback, which answers a fixed reply and
//!   records every request's headers. Justification: no metered or
//!   credentialed calls, and the test must see what reaches the provider.
//!
//! Every token here is a fake test value.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(30);
const SERVICE_TOKEN: &str = "ahps_test_proxy_client_auth_service_token";
const DEVICE_TOKEN: &str = "ahdt_test_proxy_client_auth_device_one";
const OTHER_DEVICE_TOKEN: &str = "ahdt_test_proxy_client_auth_device_two";
const PROVIDER_KEY: &str = "invented-provider-account-key";

// ---------------------------------------------------------------------------
// The scripted hub
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Hub {
    /// Token → (device id, revoked).
    tokens: Arc<Mutex<HashMap<String, (String, bool)>>>,
}

impl Hub {
    async fn start() -> (Self, String, tokio::task::JoinHandle<()>) {
        let hub = Self::default();
        let app = Router::new()
            .route("/api/v1/llm-proxy/tokens/introspect", post(introspect))
            .with_state(hub.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the hub");
        let addr = listener.local_addr().expect("hub address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the hub");
        });
        (hub, format!("http://{addr}"), task)
    }

    fn issue(&self, token: &str, device_id: &str) {
        self.tokens
            .lock()
            .unwrap()
            .insert(token.to_string(), (device_id.to_string(), false));
    }

    fn revoke(&self, token: &str) {
        if let Some(entry) = self.tokens.lock().unwrap().get_mut(token) {
            entry.1 = true;
        }
    }
}

async fn introspect(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    assert_eq!(
        headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {SERVICE_TOKEN}").as_str()),
        "the proxy authenticates to the hub with its service token"
    );
    let token = body["token"].as_str().unwrap_or_default().to_string();
    match hub.tokens.lock().unwrap().get(&token) {
        Some((device_id, false)) => Json(json!({ "active": true, "device_id": device_id })),
        Some((_, true)) => Json(json!({ "active": false, "reason": "revoked" })),
        None => Json(json!({ "active": false, "reason": "unknown" })),
    }
}

// ---------------------------------------------------------------------------
// The recording provider
// ---------------------------------------------------------------------------

/// One forwarded request's headers, as (name, value) pairs.
type Headers = Vec<(String, String)>;

#[derive(Clone, Default)]
struct Provider {
    received: Arc<Mutex<Vec<Headers>>>,
}

impl Provider {
    async fn start() -> (Self, String, tokio::task::JoinHandle<()>) {
        let provider = Self::default();
        let app = Router::new()
            .route("/v1/messages", post(answer_messages))
            .with_state(provider.clone());
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the provider");
        let addr: SocketAddr = listener.local_addr().expect("provider address");
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve the provider");
        });
        (provider, format!("http://{addr}"), task)
    }

    fn requests(&self) -> Vec<Vec<(String, String)>> {
        self.received.lock().unwrap().clone()
    }
}

async fn answer_messages(State(provider): State<Provider>, headers: HeaderMap) -> Json<Value> {
    provider.received.lock().unwrap().push(
        headers
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap_or("<non-ascii>").to_string(),
                )
            })
            .collect(),
    );
    Json(json!({
        "id": "msg_rlp_areq10",
        "type": "message",
        "role": "assistant",
        "model": "claude-fixture",
        "content": [{"type": "text", "text": "fixture reply"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 2}
    }))
}

// ---------------------------------------------------------------------------
// The real proxy process
// ---------------------------------------------------------------------------

/// The proxy's default provider (`api.anthropic.com`), reached only through
/// this HTTP proxy (`HTTPS_PROXY`), which records each `CONNECT` target and
/// refuses it: a request served on the default provider is seen and never
/// sent. Justification: the default provider cannot be pointed at a local
/// server, and no request may leave the host.
#[derive(Clone, Default)]
struct ConnectRecorder {
    targets: Arc<Mutex<Vec<String>>>,
}

impl ConnectRecorder {
    async fn start() -> (Self, String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let recorder = Self::default();
        let listener =
            tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind the recorder");
        let addr = listener.local_addr().expect("recorder address");
        let targets = recorder.targets.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = vec![0u8; 4096];
                let read = stream.read(&mut head).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&head[..read])
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                targets.lock().unwrap().push(line);
                let _ =
                    stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
            }
        });
        (recorder, format!("http://{addr}"), task)
    }

    fn targets(&self) -> Vec<String> {
        self.targets.lock().unwrap().clone()
    }
}

struct Proxy {
    url: String,
    dir: PathBuf,
    _child: tokio::process::Child,
    http: reqwest::Client,
}

fn proxy_command(dir: &Path, args: &[&str]) -> tokio::process::Command {
    proxy_command_env(dir, args, &[])
}

/// [`proxy_command`] with `env` set on the proxy's process.
fn proxy_command_env(dir: &Path, args: &[&str], env: &[(&str, String)]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    for (name, _) in std::env::vars_os() {
        let inherited = name.to_str().is_some_and(|name| {
            [
                "AH_",
                "ANTHROPIC_",
                "OPENAI_",
                "OPENROUTER_",
                "CLAUDE",
                "CODEX_",
            ]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        });
        if inherited {
            command.env_remove(&name);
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
            PROVIDER_KEY,
        ])
        .args(args)
        .env("RUST_LOG", "trace")
        .envs(env.iter().map(|(name, value)| (*name, value.as_str())))
        .stdout(std::fs::File::create(dir.join("proxy.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("stderr file"))
        .kill_on_drop(true);
    command
}

/// The verifier flags for `hub_url`, with a 1 s cache and revalidation.
fn verifier_args(dir: &Path, hub_url: &str) -> Vec<String> {
    let service_token = dir.join("service-token");
    std::fs::write(&service_token, SERVICE_TOKEN).expect("service token file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&service_token, std::fs::Permissions::from_mode(0o600))
            .expect("service token file mode");
    }
    let state = dir.join("state");
    std::fs::create_dir_all(&state).expect("state dir");
    vec![
        "--token-verifier".into(),
        format!("server:{hub_url}"),
        "--server-service-token-file".into(),
        service_token.display().to_string(),
        "--state-dir".into(),
        state.display().to_string(),
        "--token-cache-ttl".into(),
        "1".into(),
        "--token-revalidate-interval".into(),
        "1".into(),
    ]
}

impl Proxy {
    async fn start(dir: &Path, args: &[String]) -> Self {
        Self::start_env(dir, args, &[]).await
    }

    async fn start_env(dir: &Path, args: &[String], env: &[(&str, String)]) -> Self {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let child = proxy_command_env(dir, &args, env).spawn().expect("start llm-api-proxy");
        let started = Instant::now();
        let port = loop {
            let announced = std::fs::read_to_string(dir.join("proxy.stdout")).unwrap_or_default();
            if let Some(port) = announced.lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                break port;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "llm-api-proxy never announced its port; see {}",
                dir.join("proxy.stderr").display()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        Self {
            url: format!("http://127.0.0.1:{port}"),
            dir: dir.to_path_buf(),
            _child: child,
            http: reqwest::Client::new(),
        }
    }

    async fn health(&self) -> Value {
        self.http
            .get(format!("{}/health", self.url))
            .send()
            .await
            .expect("health")
            .json()
            .await
            .expect("health answer")
    }

    /// `/prepare-session` for the recording provider, with `device_token`
    /// (as `Proxy-Authorization: Bearer`) and `api_key` in the body.
    async fn prepare(
        &self,
        provider_url: &str,
        device_token: Option<&str>,
        api_key: Option<&str>,
    ) -> (u16, Value) {
        let mut body = json!({
            "providers": [{
                "name": "anthropic",
                "base_url": provider_url,
                "headers": {"x-api-key": PROVIDER_KEY},
                "auth_mode": "api_key",
            }],
            "model_mappings": [],
            "default_provider": "anthropic",
        });
        if let Some(api_key) = api_key {
            body["api_key"] = json!(api_key);
        }
        let mut request = self.http.post(format!("{}/prepare-session", self.url)).json(&body);
        if let Some(token) = device_token {
            request = request.header("proxy-authorization", format!("Bearer {token}"));
        }
        let response = request.send().await.expect("prepare-session");
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn end(&self, device_token: &str, key: &str) -> u16 {
        self.http
            .post(format!("{}/end-session", self.url))
            .header("proxy-authorization", format!("Bearer {device_token}"))
            .json(&json!({ "api_key": key }))
            .send()
            .await
            .expect("end-session")
            .status()
            .as_u16()
    }

    /// One Anthropic Messages request carrying `headers` (each appended, so a
    /// name given twice is sent twice).
    async fn turn_with(&self, headers: &[(&str, String)]) -> (u16, String) {
        let mut request = self.http.post(format!("{}/v1/messages", self.url)).json(&json!({
            "model": "claude-fixture",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "hello"}]
        }));
        for (name, value) in headers {
            request = request.header(*name, value);
        }
        let response = request.send().await.expect("messages through the proxy");
        let status = response.status().as_u16();
        (status, response.text().await.unwrap_or_default())
    }

    /// One Anthropic Messages request with `key` as its `x-api-key`.
    async fn turn(&self, key: Option<&str>) -> (u16, String) {
        let mut request = self.http.post(format!("{}/v1/messages", self.url)).json(&json!({
            "model": "claude-fixture",
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "hello"}]
        }));
        if let Some(key) = key {
            request = request.header("x-api-key", key);
        }
        let response = request.send().await.expect("messages through the proxy");
        let status = response.status().as_u16();
        (status, response.text().await.unwrap_or_default())
    }

    fn output(&self) -> String {
        let read = |name| std::fs::read_to_string(self.dir.join(name)).unwrap_or_default();
        format!("{}{}", read("proxy.stdout"), read("proxy.stderr"))
    }
}

fn error_type(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value["error"]["type"].as_str().map(str::to_string))
        .unwrap_or_default()
}

async fn wait_until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    while !check().await {
        assert!(started.elapsed() < DEADLINE, "never: {what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// A device the hub vouches for prepares a session and gets a minted key;
/// that key alone opens the LLM routes, and nothing else does. Neither the
/// key nor the device token reaches the provider or the proxy's output.
#[tokio::test(flavor = "multi_thread")]
async fn a_hub_vouched_device_gets_a_minted_key_that_alone_opens_the_llm_routes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hub, hub_url, _hub_task) = Hub::start().await;
    hub.issue(DEVICE_TOKEN, "device-1");
    hub.issue(OTHER_DEVICE_TOKEN, "device-2");
    let (provider, provider_url, _provider_task) = Provider::start().await;
    let proxy = Proxy::start(dir.path(), &verifier_args(dir.path(), &hub_url)).await;

    assert_eq!(
        proxy.health().await["client_authentication"],
        "device-token"
    );

    // /prepare-session takes a device token, and only that.
    assert_eq!(
        proxy.prepare(&provider_url, None, None).await.0,
        407,
        "no credential"
    );
    assert_eq!(
        proxy.prepare(&provider_url, Some("ahdt_never_issued"), None).await.0,
        401,
        "a token the hub does not know"
    );
    let (status, body) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), Some("sk-chosen")).await;
    assert_eq!(
        (status, body["error"]["type"].as_str()),
        (400, Some("client_chosen_session_key"))
    );
    let (status, answer) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await;
    assert_eq!(status, 200, "{answer}");
    let key = answer["session_api_key"].as_str().expect("a minted key").to_string();
    assert!(
        key.starts_with("sk-ahp-") && key.len() == "sk-ahp-".len() + 64,
        "{key}"
    );
    assert_eq!(
        proxy.prepare(&provider_url, Some(&key), None).await.0,
        401,
        "a session key does not prepare sessions"
    );

    // The LLM routes take only a registered session key.
    for (what, credential) in [
        ("no key", None),
        ("a key the proxy never minted", Some("sk-ahp-0000")),
        ("the device token", Some(DEVICE_TOKEN)),
    ] {
        let (status, body) = proxy.turn(credential).await;
        assert_eq!(status, 401, "{what}: {body}");
    }
    let compatibility =
        proxy.http.get(format!("{}/v1/models", proxy.url)).send().await.expect("models");
    assert_eq!(
        compatibility.status().as_u16(),
        401,
        "a provider-compatibility route without a key"
    );
    assert!(
        provider.requests().is_empty(),
        "nothing refused reached the provider"
    );

    let (status, body) = proxy.turn(Some(&key)).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("fixture reply"), "{body}");
    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    for (name, value) in &requests[0] {
        assert!(
            !value.contains(&key) && !value.contains(DEVICE_TOKEN),
            "the provider saw a client credential in {name}"
        );
    }

    // /end-session ends only the presenting device's key.
    assert_eq!(proxy.end(OTHER_DEVICE_TOKEN, &key).await, 404);
    assert_eq!(
        proxy.turn(Some(&key)).await.0,
        200,
        "another device ended nothing"
    );
    assert_eq!(proxy.end(DEVICE_TOKEN, &key).await, 200);
    let (status, body) = proxy.turn(Some(&key)).await;
    assert_eq!(
        (status, error_type(&body).as_str()),
        (401, "unknown_session_key")
    );

    let output = proxy.output();
    for secret in [
        DEVICE_TOKEN,
        OTHER_DEVICE_TOKEN,
        SERVICE_TOKEN,
        key.as_str(),
    ] {
        assert!(
            !output.contains(secret),
            "the proxy's output names a credential"
        );
    }
}

/// Revoking a device on the hub ends its session keys within the token
/// cache TTL plus the revalidation interval (here 1 s + 1 s).
#[tokio::test(flavor = "multi_thread")]
async fn a_device_the_hub_revokes_loses_its_session_keys_within_the_bound() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hub, hub_url, _hub_task) = Hub::start().await;
    hub.issue(DEVICE_TOKEN, "device-1");
    let (_provider, provider_url, _provider_task) = Provider::start().await;
    let proxy = Proxy::start(dir.path(), &verifier_args(dir.path(), &hub_url)).await;
    let (status, answer) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await;
    assert_eq!(status, 200, "{answer}");
    let key = answer["session_api_key"].as_str().expect("a minted key").to_string();
    assert_eq!(proxy.turn(Some(&key)).await.0, 200);

    hub.revoke(DEVICE_TOKEN);
    let revoked_at = Instant::now();
    wait_until("the revoked device's key is refused", || async {
        proxy.turn(Some(&key)).await.0 == 401
    })
    .await;
    assert!(
        revoked_at.elapsed() < Duration::from_secs(10),
        "ended within the bound (2 s, plus scheduling): {:?}",
        revoked_at.elapsed()
    );
    assert_eq!(
        proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await.0,
        401
    );
}

/// A key ends after its idle lifetime without use, and after its absolute
/// lifetime even while in use.
#[tokio::test(flavor = "multi_thread")]
async fn session_keys_expire_idle_and_at_their_absolute_lifetime() {
    let (hub, hub_url, _hub_task) = Hub::start().await;
    hub.issue(DEVICE_TOKEN, "device-1");
    let (_provider, provider_url, _provider_task) = Provider::start().await;

    // Idle: 2 s without use.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut args = verifier_args(dir.path(), &hub_url);
    args.extend(["--session-key-idle-ttl".into(), "2".into()]);
    let proxy = Proxy::start(dir.path(), &args).await;
    let (_, answer) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await;
    let key = answer["session_api_key"].as_str().expect("a minted key").to_string();
    assert_eq!(proxy.turn(Some(&key)).await.0, 200);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (status, body) = proxy.turn(Some(&key)).await;
    assert_eq!(status, 401, "{body}");
    assert!(
        matches!(
            error_type(&body).as_str(),
            "expired_session_key" | "unknown_session_key"
        ),
        "{body}"
    );

    // Absolute: 3 s after minting, used every 500 ms.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut args = verifier_args(dir.path(), &hub_url);
    args.extend(["--session-key-max-ttl".into(), "3".into()]);
    let proxy = Proxy::start(dir.path(), &args).await;
    let (_, answer) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await;
    let key = answer["session_api_key"].as_str().expect("a minted key").to_string();
    let minted = Instant::now();
    while minted.elapsed() < Duration::from_millis(2500) {
        assert_eq!(
            proxy.turn(Some(&key)).await.0,
            200,
            "alive before its absolute lifetime"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        proxy.turn(Some(&key)).await.0,
        401,
        "ended at its absolute lifetime"
    );
}

/// The proxy refuses to start beyond loopback without client
/// authentication, and `--client-auth none` is for loopback only.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_loopback_bind_needs_client_authentication() {
    for args in [
        vec!["--host", "0.0.0.0"],
        vec!["--host", "0.0.0.0", "--client-auth", "none"],
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let status = tokio::time::timeout(DEADLINE, proxy_command(dir.path(), &args).status())
            .await
            .expect("the proxy exits instead of serving")
            .expect("run llm-api-proxy");
        assert!(!status.success(), "{args:?} started");
        let stderr = std::fs::read_to_string(dir.path().join("proxy.stderr")).unwrap_or_default();
        assert!(
            stderr.contains("client authentication"),
            "{args:?}: {stderr}"
        );
    }
    // Loopback, by name or by default: serves without client authentication.
    for args in [
        vec![],
        vec!["--client-auth".to_string(), "none".to_string()],
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let proxy = Proxy::start(dir.path(), &args).await;
        assert_eq!(
            proxy.health().await["client_authentication"],
            "none",
            "{args:?}"
        );
    }
}

/// `/prepare-session` with `extra` merged into an otherwise minimal body.
async fn prepare_with(
    proxy: &Proxy,
    provider_url: &str,
    device_token: Option<&str>,
    extra: Value,
) -> (u16, Value) {
    let mut body = json!({
        "providers": [{
            "name": "anthropic",
            "base_url": provider_url,
            "headers": {"x-api-key": PROVIDER_KEY},
            "auth_mode": "api_key",
        }],
        "model_mappings": [],
        "default_provider": "anthropic",
    });
    if device_token.is_none() {
        body["api_key"] = json!("sk-session-sec897-invented");
    }
    if let (Some(fields), Value::Object(extra)) = (body.as_object_mut(), extra) {
        for (name, value) in extra {
            if name == "provider" {
                if let Value::Object(provider_extra) = value {
                    let provider = fields["providers"][0].as_object_mut().expect("provider");
                    provider.extend(provider_extra);
                }
            } else {
                fields.insert(name, value);
            }
        }
    }
    let mut request = proxy.http.post(format!("{}/prepare-session", proxy.url)).json(&body);
    if let Some(token) = device_token {
        request = request.header("proxy-authorization", format!("Bearer {token}"));
    }
    let response = request.send().await.expect("prepare-session");
    let status = response.status().as_u16();
    (status, response.json().await.unwrap_or(Value::Null))
}

fn credential_source(storage: &Path) -> Value {
    json!({ "provider": { "dynamic_credential_source": {
        "agent": "claude",
        "primary_account_name": "primary",
        "provider_name": "anthropic",
        "auth_mode": "api_key",
        "credentials_storage_path": storage.display().to_string(),
    }}})
}

/// SEC-897: a proxy with client authentication reads no credential files on
/// its host, whichever address the request came from (a TLS terminator on
/// the same host connects from loopback).
#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_with_client_authentication_takes_no_credential_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hub, hub_url, _hub_task) = Hub::start().await;
    hub.issue(DEVICE_TOKEN, "device-1");
    let (_provider, provider_url, _provider_task) = Provider::start().await;
    let root = dir.path().join("root");
    std::fs::create_dir_all(root.join("credentials")).expect("credentials dir");
    let mut args = verifier_args(dir.path(), &hub_url);
    args.extend(["--session-path-root".into(), root.display().to_string()]);
    let proxy = Proxy::start(dir.path(), &args).await;
    let (status, answer) = prepare_with(
        &proxy,
        &provider_url,
        Some(DEVICE_TOKEN),
        credential_source(&root.join("credentials")),
    )
    .await;
    assert_eq!(
        (status, answer["error"]["type"].as_str()),
        (400, Some("credential_source_not_local")),
        "{answer}"
    );
}

/// SEC-897: every path a `/prepare-session` body names lies beneath the
/// session path roots, with no `..` and no symbolic link out; a refused
/// request creates nothing. A loopback proxy without client authentication
/// takes a credential source beneath a root.
#[tokio::test(flavor = "multi_thread")]
async fn session_paths_stay_beneath_the_roots() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_provider, provider_url, _provider_task) = Provider::start().await;
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(root.join("credentials")).expect("credentials dir");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let proxy = Proxy::start(
        dir.path(),
        &["--session-path-root".into(), root.display().to_string()],
    )
    .await;
    let refused = |extra: Value| prepare_with(&proxy, &provider_url, None, extra);
    let mut cases = vec![
        (
            "a file outside the roots as the primary credential file",
            json!({ "provider": { "dynamic_credential_source": {
                "agent": "claude", "primary_account_name": "primary", "provider_name": "anthropic",
                "auth_mode": "api_key",
                "credentials_storage_path": root.join("credentials").display().to_string(),
                "primary_credential_path": "/opt/elsewhere/notes.txt",
            }}}),
        ),
        (
            "a database outside the roots",
            json!({ "session_account_binding": {
                "database": outside.join("daemon.sqlite").display().to_string(),
            }}),
        ),
        (
            "a .. escape",
            json!({ "session_account_binding": {
                "database": format!("{}/../outside/daemon.sqlite", root.display()),
            }}),
        ),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink out");
        cases.push((
            "a symbolic link out of a root",
            json!({ "session_account_binding": {
                "database": root.join("link/daemon.sqlite").display().to_string(),
            }}),
        ));
    }
    for (what, extra) in cases {
        let (status, answer) = refused(extra).await;
        assert_eq!(
            (status, answer["error"]["type"].as_str()),
            (400, Some("session_path_outside_roots")),
            "{what}: {answer}"
        );
    }
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside dir").count(),
        0,
        "nothing was created outside the roots"
    );
    let (status, answer) = prepare_with(
        &proxy,
        &provider_url,
        None,
        credential_source(&root.join("credentials")),
    )
    .await;
    let kind = answer["error"]["type"].as_str();
    assert!(
        status != 400
            && kind != Some("session_path_outside_roots")
            && kind != Some("credential_source_not_local"),
        "a credential source beneath a root on a local proxy: {status} {answer}"
    );
}

/// However the agent spells the header that carries its session key, the
/// request is served by that key's session and its provider, never by the
/// proxy's default provider (RLP-AREQ10: the key admitted is the key the
/// proxy reads).
#[tokio::test(flavor = "multi_thread")]
async fn a_session_key_in_any_spelling_is_served_only_by_its_own_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (hub, hub_url, _hub_task) = Hub::start().await;
    hub.issue(DEVICE_TOKEN, "device-1");
    let (provider, provider_url, _provider_task) = Provider::start().await;
    let (default_provider, recorder_url, _recorder_task) = ConnectRecorder::start().await;
    let env = [
        ("HTTPS_PROXY", recorder_url.clone()),
        ("HTTP_PROXY", recorder_url.clone()),
        ("NO_PROXY", "127.0.0.1,localhost".to_string()),
    ];
    let proxy = Proxy::start_env(dir.path(), &verifier_args(dir.path(), &hub_url), &env).await;
    let (status, answer) = proxy.prepare(&provider_url, Some(DEVICE_TOKEN), None).await;
    assert_eq!(status, 200, "{answer}");
    let key = answer["session_api_key"].as_str().expect("a minted key").to_string();

    for (what, headers) in [
        (
            "a lower-case scheme",
            vec![("authorization", format!("bearer {key}"))],
        ),
        (
            "two spaces",
            vec![("authorization", format!("Bearer  {key}"))],
        ),
        (
            "x-goog-api-key on the Messages route",
            vec![("x-goog-api-key", key.clone())],
        ),
        (
            "a repeated x-api-key",
            vec![("x-api-key", key.clone()), ("x-api-key", key.clone())],
        ),
    ] {
        let before = provider.requests().len();
        let (status, body) = proxy.turn_with(&headers).await;
        assert_eq!(status, 200, "{what}: {body}");
        assert_eq!(
            provider.requests().len(),
            before + 1,
            "{what}: served by the session's provider"
        );
    }
    assert_eq!(
        default_provider.targets(),
        Vec::<String>::new(),
        "nothing went to the default provider"
    );
}

/// A session key never outlives its session, and revalidation cannot be
/// turned off: either is a start failure.
#[tokio::test(flavor = "multi_thread")]
async fn key_lifetimes_stay_within_the_session_and_revalidation_stays_on() {
    let (_hub, hub_url, _hub_task) = Hub::start().await;
    for (flag, value, refusal) in [
        ("--session-key-idle-ttl", "259201", "session idle timeout"),
        ("--token-revalidate-interval", "0", "never revalidate"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut args = verifier_args(dir.path(), &hub_url);
        match args.iter().position(|arg| arg == flag) {
            Some(at) => args[at + 1] = value.to_string(),
            None => args.extend([flag.to_string(), value.to_string()]),
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let status = tokio::time::timeout(DEADLINE, proxy_command(dir.path(), &args).status())
            .await
            .expect("the proxy exits instead of serving")
            .expect("run llm-api-proxy");
        assert!(!status.success(), "{flag} {value} started");
        let stderr = std::fs::read_to_string(dir.path().join("proxy.stderr")).unwrap_or_default();
        assert!(stderr.contains(refusal), "{flag} {value}: {stderr}");
    }
}
