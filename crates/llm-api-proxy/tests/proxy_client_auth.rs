// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client authentication of the forwarding proxy (`llm-api-proxy proxy`,
//! `specs/Remote-LLM-Proxy.md` § "Client authentication of the forwarding
//! proxy"): which clients may spend the proxy's provider key and its local
//! inference backends, and where the proxy may listen without asking them.
//!
//! Every test runs the real `llm-api-proxy` binary as a separate process and
//! talks to it over real loopback sockets with hand-written HTTP/1.1
//! requests, so the exact credential headers a client sends are what the
//! proxy sees.
//!
//! # Mocks
//!
//! - **Recording backend** ([`RecordingBackend`]): a loopback HTTP server
//!   standing in for a local inference backend (`--backends`). It serves one
//!   model and records every chat completion it receives, with its headers.
//!   Justification: the tests must observe exactly what the proxy forwards
//!   upstream (whether a request arrived at all, and which credential it
//!   carried), which a real inference server does not report; running a
//!   GPU-backed server in a test is also not feasible. Everything between
//!   the client and this backend is the real proxy process.
//! - No request is ever sent towards a real provider: the provider routes are
//!   only exercised with credentials the proxy refuses before routing, and the
//!   provider key is a throwaway value.

use ah_process_output::ReliableOutput;
#[path = "support/remote_proxy.rs"]
mod support;

use std::sync::Mutex;

use support::*;

/// A throwaway client token, listed by digest in the hashes file.
const CLIENT_TOKEN: &str = "ahcl_test_client_token_0001";
/// A second throwaway client token, written to an owner-only token file.
const FILE_CLIENT_TOKEN: &str = "ahcl_test_client_token_file_0002";
/// A well-formed token the proxy does not know.
const WRONG_TOKEN: &str = "ahcl_test_wrong_client_token_0003";
/// The throwaway provider key the proxy holds; never sent anywhere.
const PROVIDER_KEY: &str = "invented-unused-default-provider-key";
/// The one model the recording backend serves.
const BACKEND_MODEL: &str = "local-gpu-m";

fn sha256_hex(value: &str) -> String {
    DeviceToken::new(value).sha256_hex()
}

/// Write the client token hashes file listing [`CLIENT_TOKEN`].
fn write_client_hashes(work: &Path) -> PathBuf {
    let path = work.join("client-token-hashes");
    std::fs::write(
        &path,
        format!(
            "# throwaway client token\n{} ci\n",
            sha256_hex(CLIENT_TOKEN)
        ),
    )
    .expect("write client hashes");
    path
}

/// Write [`FILE_CLIENT_TOKEN`] to a token file with permission bits `mode`.
#[cfg(unix)]
fn write_client_token_file(work: &Path, mode: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = work.join(format!("client-token-{mode:o}"));
    std::fs::write(&path, format!("{FILE_CLIENT_TOKEN}\n")).expect("write client token");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    path
}

/// One chat completion the recording backend received.
#[derive(Debug, Clone)]
struct Received {
    headers: Vec<(String, String)>,
}

impl Received {
    /// Whether any header value contains `needle`.
    fn carries(&self, needle: &str) -> bool {
        self.headers.iter().any(|(_, value)| value.contains(needle))
    }

    fn has_header(&self, name: &str) -> bool {
        self.headers.iter().any(|(candidate, _)| candidate.eq_ignore_ascii_case(name))
    }
}

/// A local inference backend that serves [`BACKEND_MODEL`] and records every
/// chat completion it receives (see the module's "Mocks").
struct RecordingBackend {
    url: String,
    received: Arc<Mutex<Vec<Received>>>,
}

impl RecordingBackend {
    async fn start() -> Self {
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::{get, post};
        let received = Arc::new(Mutex::new(Vec::new()));
        let recorder = received.clone();
        let app = axum::Router::new()
            .route("/health", get(|| async { StatusCode::OK }))
            .route(
                "/v1/models",
                get(|| async { format!(r#"{{"data":[{{"id":"{BACKEND_MODEL}"}}]}}"#) }),
            )
            .route(
                "/v1/chat/completions",
                post(move |headers: HeaderMap| {
                    let recorder = recorder.clone();
                    async move {
                        let headers = headers
                            .iter()
                            .map(|(name, value)| {
                                (
                                    name.as_str().to_string(),
                                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                                )
                            })
                            .collect();
                        recorder.lock().expect("recorder").push(Received { headers });
                        (
                            StatusCode::OK,
                            [("content-type", "application/json")],
                            serde_json::json!({
                                "id": "chatcmpl-1",
                                "object": "chat.completion",
                                "created": 0,
                                "model": BACKEND_MODEL,
                                "choices": [{
                                    "index": 0,
                                    "message": {"role": "assistant", "content": "hi"},
                                    "finish_reason": "stop",
                                }],
                                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                            })
                            .to_string(),
                        )
                    }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind backend");
        let addr = listener.local_addr().expect("backend addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            url: format!("http://{addr}"),
            received,
        }
    }

    /// Everything received since the last call.
    fn drain(&self) -> Vec<Received> {
        std::mem::take(&mut *self.received.lock().expect("recorder"))
    }
}

/// The real `llm-api-proxy proxy` process.
struct ForwardingProxy {
    child: Child,
    dir: PathBuf,
    port: u16,
}

impl Drop for ForwardingProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A `proxy` command line with the ambient configuration of whoever runs the
/// test removed, holding the throwaway provider key.
fn proxy_command(dir: &Path, extra: &[String]) -> Command {
    let mut command = Command::new(proxy_binary());
    for (name, _) in std::env::vars_os() {
        let ambient = name.to_str().is_some_and(|name| {
            ["AH_", "ANTHROPIC_", "OPENAI_", "OPENROUTER_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        });
        if ambient {
            command.env_remove(name);
        }
    }
    command
        .current_dir(dir)
        .args([
            "proxy",
            "--port",
            "0",
            "--provider",
            "anthropic",
            "--api-key",
            PROVIDER_KEY,
        ])
        .args(extra)
        .env("RUST_LOG", "info,llm_api_proxy=debug")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    command
}

/// `text` without its ANSI SGR sequences (`ESC [ ... m`).
fn strip_ansi(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            plain.push(c);
        }
    }
    plain
}

impl ForwardingProxy {
    /// Start the proxy and wait for its port announcement; `None` when the
    /// process exits first (a refused start), with its log in `dir`.
    async fn try_start(dir: &Path, extra: &[String]) -> Option<Self> {
        let mut command = proxy_command(dir, extra);
        command
            .stdout(std::fs::File::create(dir.join("proxy.stdout")).expect("stdout file"))
            .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("stderr file"));
        let child = command.spawn().expect("spawn llm-api-proxy proxy");
        let mut proxy = Self {
            child,
            dir: dir.to_path_buf(),
            port: 0,
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(port) = proxy.logged().lines().find_map(|line| {
                line.split("[llm-api-proxy] Server listening on port ")
                    .nth(1)
                    .and_then(|port| port.trim().parse::<u16>().ok())
            }) {
                proxy.port = port;
                return Some(proxy);
            }
            if let Ok(Some(_)) = proxy.child.try_wait() {
                return None;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "proxy neither started nor exited within 60s: {}",
                proxy.logged()
            );
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn start(log: &mut TestLog, dir: &Path, extra: &[String]) -> Self {
        match Self::try_start(dir, extra).await {
            Some(proxy) => proxy,
            None => log.fail(format!(
                "proxy {extra:?} exited before it was ready: {}",
                logged_in(dir)
            )),
        }
    }

    /// Everything the process wrote, without colour.
    fn logged(&self) -> String {
        logged_in(&self.dir)
    }

    fn addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], self.port))
    }

    /// Wait until the proxy indexed the backend's models, so a request for
    /// [`BACKEND_MODEL`] is routed to it.
    async fn wait_for_backend(&self, log: &mut TestLog) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !self.logged().contains("Discovered local backend models") {
            if tokio::time::Instant::now() > deadline {
                log.fail(format!(
                    "the backend's models were never indexed:\n{}",
                    self.logged()
                ));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn send(&self, request: &str) -> HttpResponse {
        let mut tcp = TcpStream::connect(self.addr()).await.expect("connect to the proxy");
        exchange(&mut tcp, request.as_bytes()).await
    }
}

fn logged_in(dir: &Path) -> String {
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
    strip_ansi(&format!(
        "{}\n{}",
        read("proxy.stdout"),
        read("proxy.stderr")
    ))
}

/// A request with arbitrary extra header lines and `connection: close`, so
/// [`exchange`] reads to the end of the answer.
fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> String {
    let extra: String =
        headers.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nconnection: close\r\ncontent-type: \
         application/json\r\n{extra}content-length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A chat completion for the backend's model.
fn backend_chat(headers: &[(&str, &str)]) -> String {
    let body = serde_json::json!({
        "model": BACKEND_MODEL,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string();
    request("POST", "/v1/chat/completions", headers, &body)
}

/// A `/prepare-session` body for `api_key`, routed to an unreachable
/// provider (nothing here sends a turn through it).
fn prepare_body(api_key: &str) -> String {
    serde_json::json!({
        "api_key": api_key,
        "providers": [{
            "name": "anthropic",
            "base_url": "http://127.0.0.1:9",
            "headers": {"authorization": "Bearer invented-provider-credential"},
            "auth_mode": "api_key",
        }],
        "model_mappings": [],
        "default_provider": "anthropic",
    })
    .to_string()
}

/// Every route family the proxy serves to clients, with a body each accepts
/// in shape. A refused request must never reach a handler.
fn session_routes() -> Vec<(&'static str, &'static str, String)> {
    let chat = serde_json::json!({
        "model": BACKEND_MODEL,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string();
    let messages = serde_json::json!({
        "model": "claude-sonnet-4-5",
        "max_tokens": 16,
        "messages": [{"role": "user", "content": "hello"}],
    })
    .to_string();
    let responses = serde_json::json!({"model": "gpt-5", "input": "hello"}).to_string();
    let gemini = serde_json::json!({"contents": [{"parts": [{"text": "hello"}]}]}).to_string();
    vec![
        ("POST", "/v1/chat/completions", chat.clone()),
        ("POST", "/chat/completions", chat),
        ("POST", "/v1/messages", messages),
        ("POST", "/v1/responses", responses.clone()),
        ("POST", "/responses", responses),
        ("GET", "/v1/responses/resp_1/events", String::new()),
        (
            "POST",
            "/v1beta/models/gemini-2.5-pro:generateContent",
            gemini,
        ),
        ("GET", "/v1/models", String::new()),
        ("GET", "/models", String::new()),
        ("GET", "/v1/models/claude-sonnet-4-5", String::new()),
        ("GET", "/models/claude-sonnet-4-5", String::new()),
        (
            "POST",
            "/prepare-session",
            prepare_body("ahcl_session_key_refused"),
        ),
        (
            "POST",
            "/end-session",
            serde_json::json!({"api_key": "ahcl_session_key_refused"}).to_string(),
        ),
        (
            "POST",
            "/aiserver.v1.DashboardService/GetMe",
            "{}".to_string(),
        ),
        ("POST", "/v1internal:loadCodeAssist", "{}".to_string()),
        ("GET", "/muse-code/models", String::new()),
        ("GET", "/no-such-route", String::new()),
    ]
}

/// A refusal of the client authentication: `401`, the client realm's
/// challenge, and a JSON code.
fn assert_client_refusal(log: &mut TestLog, label: &str, response: &HttpResponse, code: &str) {
    let head = response.head.to_ascii_lowercase();
    log.line(format!(
        "{label}: {} {}",
        response.status,
        response.body_text()
    ));
    log.check(response.status == 401, format!("{label} is refused 401"));
    log.check(
        head.contains("www-authenticate: bearer realm=\"agent-harbor-llm-proxy\""),
        format!("{label} carries the client realm's challenge"),
    );
    log.check(
        response.body_text().contains(code),
        format!("{label} names {code}"),
    );
}

fn client_auth_args(mode: String) -> Vec<String> {
    vec!["--client-auth".to_string(), mode]
}

/// One way of presenting a credential: what it is, its header lines, and
/// the refusal code it earns.
type Presented<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);

/// With client authentication enabled, a request on any client route without
/// a client token, or with one the proxy does not know, is refused `401`
/// before any handler runs: nothing reaches the backend or a provider, and
/// liveness stays public.
#[tokio::test]
async fn client_auth_refuses_missing_and_unknown_tokens_on_every_client_route() {
    let mut log = TestLog::new("client_auth_refuses_missing_and_unknown_tokens");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend(["--backends".to_string(), backend.url.clone()]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let wrong_bearer = format!("Bearer {WRONG_TOKEN}");
    let presented: Vec<Presented<'_>> = vec![
        ("no credential", vec![], "client_auth_required"),
        (
            "an unknown Authorization bearer",
            vec![("authorization", wrong_bearer.as_str())],
            "client_token_invalid",
        ),
        (
            "an unknown Proxy-Authorization bearer",
            vec![("proxy-authorization", wrong_bearer.as_str())],
            "client_token_invalid",
        ),
        (
            "an unknown x-api-key",
            vec![("x-api-key", WRONG_TOKEN)],
            "client_token_invalid",
        ),
        (
            "the provider key itself",
            vec![("x-api-key", PROVIDER_KEY)],
            "client_token_invalid",
        ),
    ];
    for (method, path, body) in session_routes() {
        for (what, headers, code) in &presented {
            let response = proxy.send(&request(method, path, headers, &body)).await;
            assert_client_refusal(
                &mut log,
                &format!("{method} {path} with {what}"),
                &response,
                code,
            );
        }
    }
    // A Basic credential, a token in the wrong scheme and two
    // Proxy-Authorization headers are malformed, whatever they carry.
    let basic = format!(
        "Basic {}",
        base64_encode(format!("user:{CLIENT_TOKEN}").as_bytes())
    );
    let token_bearer = format!("Bearer {CLIENT_TOKEN}");
    for (what, headers) in [
        (
            "a Basic credential",
            vec![("proxy-authorization", basic.as_str())],
        ),
        (
            "two Proxy-Authorization headers",
            vec![
                ("proxy-authorization", token_bearer.as_str()),
                ("proxy-authorization", token_bearer.as_str()),
            ],
        ),
        (
            "an unknown Proxy-Authorization beside a valid Authorization",
            vec![
                ("proxy-authorization", wrong_bearer.as_str()),
                ("authorization", token_bearer.as_str()),
            ],
        ),
    ] {
        let response = proxy.send(&backend_chat(&headers)).await;
        log.check(
            response.status == 401,
            format!("{what} is refused 401 ({})", response.status),
        );
    }
    log.check(
        backend.drain().is_empty(),
        "no refused request reached the backend",
    );
    let logged = proxy.logged();
    log.check(
        !logged.contains(WRONG_TOKEN) && !logged.contains(CLIENT_TOKEN),
        "no presented token is logged",
    );

    let health = proxy.send(&request("GET", "/health", &[], "")).await;
    log.check(health.status == 200, "liveness stays public");
}

/// A known client token opens the client routes in each header a client can
/// carry it in, and it never travels further: the backend sees neither the
/// token nor a `Proxy-Authorization` header.
#[tokio::test]
async fn a_valid_client_token_is_served_and_never_forwarded_upstream() {
    let mut log = TestLog::new("valid_client_token_is_not_forwarded");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend(["--backends".to_string(), backend.url.clone()]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let bearer = format!("Bearer {CLIENT_TOKEN}");
    let lowercase_bearer = format!("bearer {CLIENT_TOKEN}");
    for (what, headers) in [
        (
            "Authorization: Bearer",
            vec![("authorization", bearer.as_str())],
        ),
        (
            "Authorization: bearer (any case)",
            vec![("authorization", lowercase_bearer.as_str())],
        ),
        (
            "Proxy-Authorization: Bearer",
            vec![("proxy-authorization", bearer.as_str())],
        ),
        ("x-api-key", vec![("x-api-key", CLIENT_TOKEN)]),
        (
            "Proxy-Authorization beside an agent's own Authorization",
            vec![
                ("proxy-authorization", bearer.as_str()),
                ("authorization", "Bearer agent-own-session-key"),
            ],
        ),
        (
            "Proxy-Authorization with copies in Authorization and x-api-key",
            vec![
                ("proxy-authorization", bearer.as_str()),
                ("authorization", bearer.as_str()),
                ("x-api-key", CLIENT_TOKEN),
            ],
        ),
        (
            "Authorization with a copy in api-key",
            vec![
                ("authorization", bearer.as_str()),
                ("api-key", CLIENT_TOKEN),
            ],
        ),
        (
            "x-api-key with a copy in another header",
            vec![
                ("x-api-key", CLIENT_TOKEN),
                ("x-client-token", CLIENT_TOKEN),
            ],
        ),
        (
            "Authorization twice, once with an agent's own key",
            vec![
                ("authorization", bearer.as_str()),
                ("authorization", "Bearer agent-own-session-key"),
            ],
        ),
    ] {
        let response = proxy.send(&backend_chat(&headers)).await;
        log.line(format!(
            "{what}: {} {}",
            response.status,
            response.body_text()
        ));
        log.check(response.status == 200, format!("{what} is served"));
        let received = backend.drain();
        log.check(
            received.len() == 1,
            format!("{what}: the backend received the request once"),
        );
        log.check(
            !received[0].carries(CLIENT_TOKEN),
            format!("{what}: the client token is not forwarded"),
        );
        log.check(
            !received[0].has_header("proxy-authorization"),
            format!("{what}: no Proxy-Authorization is forwarded"),
        );
        if what.contains("agent's own") {
            log.check(
                received[0].carries("agent-own-session-key"),
                "an agent's own Authorization beside the client token is still forwarded",
            );
        }
    }
}

/// A token file opens the client routes too, and must be owner-only: a
/// group-readable one is a start failure, never an open proxy.
#[cfg(unix)]
#[tokio::test]
async fn client_token_file_must_be_owner_only_and_opens_the_client_routes() {
    let mut log = TestLog::new("client_token_file_owner_only");
    let work = tempfile::tempdir().expect("tempdir");
    let readable = write_client_token_file(work.path(), 0o644);
    let refused = proxy_command(
        work.path(),
        &client_auth_args(format!("token-file:{}", readable.display())),
    )
    .reliable_output()
    .expect("run proxy");
    let stderr = String::from_utf8_lossy(&refused.stderr);
    log.line(format!("0644: {stderr}"));
    log.check(
        !refused.status.success(),
        "a group-readable token file is a start failure",
    );
    log.check(
        stderr.contains("client token file") && stderr.contains("chmod 600"),
        "the refusal names the client token file and the fix",
    );

    let backend = RecordingBackend::start().await;
    let private = write_client_token_file(work.path(), 0o600);
    let mut args = client_auth_args(format!("token-file:{}", private.display()));
    args.extend(["--backends".to_string(), backend.url.clone()]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;
    let refused = proxy.send(&backend_chat(&[])).await;
    assert_client_refusal(&mut log, "no credential", &refused, "client_auth_required");
    let bearer = format!("Bearer {FILE_CLIENT_TOKEN}");
    let served = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
    log.check(served.status == 200, "the file's token is served");
    let received = backend.drain();
    log.check(
        received.len() == 1 && !received[0].carries(FILE_CLIENT_TOKEN),
        "exactly the served request reached the backend, without the token",
    );
}

/// `/prepare-session` needs the client token; the session key it prepares
/// then authenticates that session's requests on its own, while a key no
/// authenticated client prepared is refused rather than served with the
/// proxy's own key.
#[tokio::test]
async fn prepared_session_keys_authenticate_only_sessions_an_authenticated_client_prepared() {
    let mut log = TestLog::new("prepared_session_keys_authenticate");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend(["--backends".to_string(), backend.url.clone()]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let session_key = "sk-session-4d1c9e7a2b8f0635e1a9c4d7b2f80e63";
    let session_bearer = format!("Bearer {session_key}");
    let before = proxy.send(&backend_chat(&[("authorization", session_bearer.as_str())])).await;
    assert_client_refusal(
        &mut log,
        "an unprepared session key",
        &before,
        "client_token_invalid",
    );

    let prepare = request("POST", "/prepare-session", &[], &prepare_body(session_key));
    let unauthenticated = proxy.send(&prepare).await;
    assert_client_refusal(
        &mut log,
        "an unauthenticated /prepare-session",
        &unauthenticated,
        "client_auth_required",
    );
    let as_session = request(
        "POST",
        "/prepare-session",
        &[("authorization", session_bearer.as_str())],
        &prepare_body("sk-session-7e2b5a9c1d4f8063b9e2a5c7d1f40b86"),
    );
    let still_refused = proxy.send(&as_session).await;
    log.check(
        still_refused.status == 401,
        "an unprepared key cannot prepare a session either",
    );

    let token_bearer = format!("Bearer {CLIENT_TOKEN}");
    let prepared = proxy
        .send(&request(
            "POST",
            "/prepare-session",
            &[("proxy-authorization", token_bearer.as_str())],
            &prepare_body(session_key),
        ))
        .await;
    log.line(format!(
        "prepare: {} {}",
        prepared.status,
        prepared.body_text()
    ));
    log.check(
        prepared.status == 200,
        "an authenticated client prepares a session",
    );

    let served = proxy.send(&backend_chat(&[("authorization", session_bearer.as_str())])).await;
    log.check(
        served.status == 200,
        format!("the prepared session key is served ({})", served.status),
    );
    let received = backend.drain();
    log.check(
        received.len() == 1 && received[0].carries(session_key),
        "the session's request reaches the backend with its own session key, as before",
    );

    // A prepared session key is not a client token: it cannot prepare or
    // end sessions.
    let end_as_session = request(
        "POST",
        "/end-session",
        &[("authorization", session_bearer.as_str())],
        &serde_json::json!({"api_key": session_key}).to_string(),
    );
    log.check(
        proxy.send(&end_as_session).await.status == 401,
        "a session key cannot end a session",
    );
    let ended = proxy
        .send(&request(
            "POST",
            "/end-session",
            &[("proxy-authorization", token_bearer.as_str())],
            &serde_json::json!({"api_key": session_key}).to_string(),
        ))
        .await;
    log.check(
        ended.status == 200,
        "an authenticated client ends the session",
    );
    let after = proxy.send(&backend_chat(&[("authorization", session_bearer.as_str())])).await;
    log.check(
        after.status == 401,
        "an ended session's key is refused, never served with the proxy's key",
    );
    log.check(
        backend.drain().is_empty(),
        "nothing refused reached the backend",
    );
}

/// A proxy that listens beyond loopback without client authentication would
/// let anyone who reaches it spend its provider key and backends: it does
/// not start, and nothing it could have served reaches the backend.
#[tokio::test]
async fn a_non_loopback_host_without_client_auth_refuses_to_start() {
    let mut log = TestLog::new("non_loopback_host_without_client_auth");
    let backend = RecordingBackend::start().await;
    for host in ["0.0.0.0", "::"] {
        let work = tempfile::tempdir().expect("tempdir");
        let args = vec![
            "--host".to_string(),
            host.to_string(),
            "--backends".to_string(),
            backend.url.clone(),
        ];
        if let Some(proxy) = ForwardingProxy::try_start(work.path(), &args).await {
            // It started: prove the exposure the refusal prevents, through
            // the loopback address every wildcard listener also accepts.
            let _ = tokio::time::timeout(Duration::from_secs(15), proxy.wait_for_backend(&mut log))
                .await;
            let response = proxy.send(&backend_chat(&[])).await;
            log.fail(format!(
                "proxy --host {host} started without client authentication and served an \
                 unauthenticated request with {} ({} request(s) reached the backend)",
                response.status,
                backend.drain().len()
            ));
        }
        let logged = logged_in(work.path());
        log.line(format!("--host {host}: {logged}"));
        log.check(
            logged.contains("--client-auth"),
            format!("the refusal of --host {host} names --client-auth"),
        );
        log.check(
            logged.contains("not a loopback address"),
            format!("the refusal of --host {host} says why"),
        );
        log.check(
            !logged.contains("--client-auth none"),
            format!("the refusal of --host {host} never suggests --client-auth none"),
        );
    }
    log.check(backend.drain().is_empty(), "nothing reached the backend");
}

/// `--client-auth none` is loopback-only: on any non-loopback `--host` it
/// refuses to start exactly as a missing `--client-auth` does, so the
/// proxy's key and backends are never served unauthenticated to a network.
/// On `127.0.0.1` it starts and serves local callers without credentials.
#[tokio::test]
async fn explicit_none_is_refused_beyond_loopback_and_serves_loopback() {
    let mut log = TestLog::new("explicit_none_loopback_only");
    let backend = RecordingBackend::start().await;
    // `192.0.2.1` (TEST-NET-1, RFC 5737) stands for a LAN address: the
    // listener is judged before any bind, so the host need not own it.
    for host in ["0.0.0.0", "::", "192.0.2.1", "::ffff:127.0.0.1"] {
        let work = tempfile::tempdir().expect("tempdir");
        let mut args = client_auth_args("none".to_string());
        args.extend([
            "--host".to_string(),
            host.to_string(),
            "--backends".to_string(),
            backend.url.clone(),
        ]);
        if let Some(proxy) = ForwardingProxy::try_start(work.path(), &args).await {
            let _ = tokio::time::timeout(Duration::from_secs(15), proxy.wait_for_backend(&mut log))
                .await;
            let response = proxy.send(&backend_chat(&[])).await;
            log.fail(format!(
                "proxy --host {host} --client-auth none started and served an unauthenticated \
                 request with {} ({} request(s) reached the backend)",
                response.status,
                backend.drain().len()
            ));
        }
        let logged = logged_in(work.path());
        log.line(format!("--host {host} --client-auth none: {logged}"));
        log.check(
            logged.contains("not a loopback address") && logged.contains("token-hashes"),
            format!("the refusal of --host {host} says why and names a token mode"),
        );
        log.check(
            !logged.contains("--client-auth none"),
            format!("the refusal of --host {host} never suggests --client-auth none"),
        );
        log.check(
            !logged.contains(PROVIDER_KEY),
            "the provider key is not logged",
        );
    }
    log.check(backend.drain().is_empty(), "nothing reached the backend");

    let work = tempfile::tempdir().expect("tempdir");
    let mut args = client_auth_args("none".to_string());
    args.extend([
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--backends".to_string(),
        backend.url.clone(),
    ]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;
    let served = proxy.send(&backend_chat(&[])).await;
    log.check(
        served.status == 200,
        format!(
            "--client-auth none on loopback serves a local caller ({})",
            served.status
        ),
    );
    log.check(
        backend.drain().len() == 1,
        "the loopback request reached the backend",
    );
    log.check(
        !proxy.logged().contains("llm_proxy_exposed"),
        "a loopback proxy is not reported exposed",
    );
}

/// A loopback proxy without `--client-auth` keeps serving its local
/// callers without credentials, as every in-repo caller expects.
#[tokio::test]
async fn the_loopback_default_serves_local_callers_without_credentials() {
    let mut log = TestLog::new("loopback_default_serves_local_callers");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let args = vec!["--backends".to_string(), backend.url.clone()];
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;
    let served = proxy.send(&backend_chat(&[])).await;
    log.check(
        served.status == 200,
        format!(
            "a local unauthenticated caller is served ({})",
            served.status
        ),
    );
    let with_key = proxy.send(&backend_chat(&[("authorization", "Bearer agent-key")])).await;
    log.check(with_key.status == 200, "a local caller's own key is served");
    let received = backend.drain();
    log.check(
        received.len() == 2 && received[1].carries("agent-key"),
        "both reached the backend, the second with the agent's own key as before",
    );
    log.check(
        !proxy.logged().contains("llm_proxy_exposed"),
        "a loopback listener is not reported exposed",
    );
}

/// An unusable `--client-auth` value is a usage error, never an open proxy.
#[tokio::test]
async fn an_unusable_client_auth_mode_is_refused() {
    let mut log = TestLog::new("unusable_client_auth_mode");
    let work = tempfile::tempdir().expect("tempdir");
    for mode in [
        "token-file:".to_string(),
        "open".to_string(),
        "disabled".to_string(),
        format!("token-hashes:{}", work.path().join("missing").display()),
    ] {
        let output = proxy_command(work.path(), &client_auth_args(mode.clone()))
            .reliable_output()
            .expect("run proxy");
        let stderr = String::from_utf8_lossy(&output.stderr);
        log.line(format!("{mode}: {stderr}"));
        log.check(
            !output.status.success(),
            format!("--client-auth {mode} does not start"),
        );
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// An admin token for the `/status` reads below, listed by digest.
const ADMIN_TOKEN: &str = "ahad_test_admin_token_for_status_0006";

/// Write the admin token hashes file listing [`ADMIN_TOKEN`].
fn write_admin_hashes(work: &Path) -> PathBuf {
    let path = work.join("admin-token-hashes");
    std::fs::write(&path, format!("{} ops\n", sha256_hex(ADMIN_TOKEN)))
        .expect("write admin hashes");
    path
}

/// `POST /prepare-session` for `session_key`, authenticated by
/// [`CLIENT_TOKEN`].
fn authenticated_prepare(session_key: &str) -> String {
    let token_bearer = format!("Bearer {CLIENT_TOKEN}");
    request(
        "POST",
        "/prepare-session",
        &[("proxy-authorization", token_bearer.as_str())],
        &prepare_body(session_key),
    )
}

/// How many prepared sessions the proxy's admin `/status` reports.
async fn prepared_sessions(proxy: &ForwardingProxy, log: &mut TestLog) -> Option<u64> {
    let admin_bearer = format!("Bearer {ADMIN_TOKEN}");
    let status = proxy
        .send(&request(
            "GET",
            "/.well-known/agent-harbor/status",
            &[("authorization", admin_bearer.as_str())],
            "",
        ))
        .await;
    log.line(format!("status: {} {}", status.status, status.body_text()));
    let json: serde_json::Value = serde_json::from_slice(&status.body).ok()?;
    json["sessions"]["prepared"].as_u64()
}

/// Under client authentication a session key is a credential, so
/// `/prepare-session` refuses one too weak to be one (short, of a small
/// alphabet, or repetitive) with `400` `session_key_too_weak`, and the refused
/// key opens nothing. A key of the launcher's form is still prepared.
#[tokio::test]
async fn prepare_session_refuses_a_weak_session_key_under_client_auth() {
    let mut log = TestLog::new("prepare_session_refuses_weak_keys");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend(["--backends".to_string(), backend.url.clone()]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let repeated = "a".repeat(48);
    for weak in [
        "abc",
        "test-session-key",
        repeated.as_str(),
        "abababababababababababababababababab",
        "0123456789",
    ] {
        let prepared = proxy.send(&authenticated_prepare(weak)).await;
        log.line(format!(
            "prepare {weak:?}: {} {}",
            prepared.status,
            prepared.body_text()
        ));
        log.check(
            prepared.status == 400 && prepared.body_text().contains("session_key_too_weak"),
            format!("a weak session key {weak:?} is refused 400 session_key_too_weak"),
        );
        let bearer = format!("Bearer {weak}");
        let used = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
        log.check(
            used.status == 401,
            format!("the refused key {weak:?} opens nothing ({})", used.status),
        );
    }
    log.check(backend.drain().is_empty(), "nothing reached the backend");

    let launcher_form = "sk-session-3f9c2a7be14d4c0e9a51d2b6f08e7c3a";
    let prepared = proxy.send(&authenticated_prepare(launcher_form)).await;
    log.check(
        prepared.status == 200,
        format!(
            "a key of the launcher's form is prepared ({} {})",
            prepared.status,
            prepared.body_text()
        ),
    );
    let bearer = format!("Bearer {launcher_form}");
    let served = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
    log.check(served.status == 200, "the prepared strong key is served");
}

/// A prepared session that stays idle past `--session-idle-timeout` expires:
/// the proxy removes it without being asked (its `/status` stops counting
/// it) and its key opens nothing any more, while a session in use stays,
/// even one sharing the idle session's routing configuration.
#[tokio::test]
async fn an_idle_prepared_session_expires_and_is_removed() {
    let mut log = TestLog::new("idle_session_expires");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let admin = write_admin_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend([
        "--backends".to_string(),
        backend.url.clone(),
        "--admin-auth".to_string(),
        format!("token-hashes:{}", admin.display()),
        "--session-idle-timeout".to_string(),
        "2".to_string(),
    ]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let busy = "sk-session-a3f81c6e9b2d4075f1c8e3a6b9d2047e";
    let idle = "sk-session-6b9e2d5a8c1f4703e6b9d2a5c8f1047b";
    for key in [busy, idle] {
        let prepared = proxy.send(&authenticated_prepare(key)).await;
        log.check(prepared.status == 200, format!("{key} is prepared"));
    }
    let busy_bearer = format!("Bearer {busy}");
    let idle_bearer = format!("Bearer {idle}");
    let first = proxy.send(&backend_chat(&[("authorization", idle_bearer.as_str())])).await;
    log.check(
        first.status == 200,
        "the idle session is served while fresh",
    );
    let prepared = prepared_sessions(&proxy, &mut log).await;
    log.check(
        prepared == Some(2),
        format!("both sessions are counted while fresh ({prepared:?})"),
    );

    // Five seconds, the busy session used every quarter second: the idle one
    // is past its two-second idle timeout, the busy one never is.
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < until {
        let used = proxy.send(&backend_chat(&[("authorization", busy_bearer.as_str())])).await;
        log.check(used.status == 200, "the busy session stays served");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let prepared = prepared_sessions(&proxy, &mut log).await;
    log.check(
        prepared == Some(1),
        format!("the idle session is removed without being looked up ({prepared:?})"),
    );
    let expired = proxy.send(&backend_chat(&[("authorization", idle_bearer.as_str())])).await;
    assert_client_refusal(
        &mut log,
        "the expired session's key",
        &expired,
        "client_token_invalid",
    );
    let busy_again = proxy.send(&backend_chat(&[("authorization", busy_bearer.as_str())])).await;
    log.check(busy_again.status == 200, "the busy session is still served");
}

/// A prepared session lives at most `--session-max-lifetime` from when it
/// was prepared, however busy: its `/prepare-session` answer gives that bound
/// as `expires_at`, and past it its key opens nothing and the proxy no longer
/// holds it.
#[tokio::test]
async fn a_busy_prepared_session_ends_at_its_maximum_lifetime() {
    let mut log = TestLog::new("busy_session_max_lifetime");
    let work = tempfile::tempdir().expect("tempdir");
    let backend = RecordingBackend::start().await;
    let hashes = write_client_hashes(work.path());
    let admin = write_admin_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend([
        "--backends".to_string(),
        backend.url.clone(),
        "--admin-auth".to_string(),
        format!("token-hashes:{}", admin.display()),
        "--session-idle-timeout".to_string(),
        "60".to_string(),
        "--session-max-lifetime".to_string(),
        "2".to_string(),
    ]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;

    let key = "sk-session-c4e7a1d9b3f6082e5c8a1d4b7e9f0362";
    let prepared_at = chrono::Utc::now();
    let prepared = proxy.send(&authenticated_prepare(key)).await;
    log.line(format!(
        "prepare: {} {}",
        prepared.status,
        prepared.body_text()
    ));
    log.check(prepared.status == 200, "the session is prepared");
    let answer: serde_json::Value = serde_json::from_slice(&prepared.body).unwrap_or_default();
    let expires_at = answer["expires_at"]
        .as_str()
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&chrono::Utc));
    let bound = expires_at.map(|at| (at - prepared_at).num_milliseconds());
    log.check(
        bound.is_some_and(|ms| (1_000..=4_000).contains(&ms)),
        format!("expires_at is the maximum lifetime from now ({bound:?} ms)"),
    );

    let bearer = format!("Bearer {key}");
    let first = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
    log.check(first.status == 200, "the fresh session is served");
    // Used every quarter second for four seconds: never idle, yet past its
    // two-second lifetime.
    let until = std::time::Instant::now() + Duration::from_secs(4);
    while std::time::Instant::now() < until {
        let _ = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let late = proxy.send(&backend_chat(&[("authorization", bearer.as_str())])).await;
    assert_client_refusal(
        &mut log,
        "the session's key past its maximum lifetime",
        &late,
        "client_token_invalid",
    );
    let held = prepared_sessions(&proxy, &mut log).await;
    log.check(
        held == Some(0),
        format!("the session is no longer held ({held:?})"),
    );
}

/// A session lifetime or idle timeout beyond any date the proxy can name is
/// refused at start, naming the flag; the longest one accepted (a hundred
/// years) prepares sessions whose `expires_at` lies that far ahead.
#[tokio::test]
async fn an_unrepresentable_session_lifetime_is_refused_and_the_longest_is_served() {
    let mut log = TestLog::new("unrepresentable_session_lifetime");
    let backend = RecordingBackend::start().await;
    for flag in ["--session-max-lifetime", "--session-idle-timeout"] {
        let work = tempfile::tempdir().expect("tempdir");
        let hashes = write_client_hashes(work.path());
        let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
        args.extend([
            "--backends".to_string(),
            backend.url.clone(),
            flag.to_string(),
            "10000000000000".to_string(),
        ]);
        if let Some(proxy) = ForwardingProxy::try_start(work.path(), &args).await {
            let prepared = proxy
                .send(&authenticated_prepare(
                    "sk-session-9d2e6b1f4a8c0735e2b9d6f1a4c8e037",
                ))
                .await;
            log.fail(format!(
                "{flag} 10000000000000 started; /prepare-session answered {} {}",
                prepared.status,
                prepared.body_text()
            ));
        }
        let logged = logged_in(work.path());
        log.line(format!("{flag}: {logged}"));
        log.check(logged.contains(flag), format!("the refusal names {flag}"));
    }

    let work = tempfile::tempdir().expect("tempdir");
    let hashes = write_client_hashes(work.path());
    let mut args = client_auth_args(format!("token-hashes:{}", hashes.display()));
    args.extend([
        "--backends".to_string(),
        backend.url.clone(),
        "--session-max-lifetime".to_string(),
        "3155760000".to_string(),
    ]);
    let proxy = ForwardingProxy::start(&mut log, work.path(), &args).await;
    proxy.wait_for_backend(&mut log).await;
    let prepared = proxy
        .send(&authenticated_prepare(
            "sk-session-5a8d1c4f7b2e0963a5d8c1f4b7e20a96",
        ))
        .await;
    log.line(format!(
        "prepare: {} {}",
        prepared.status,
        prepared.body_text()
    ));
    log.check(
        prepared.status == 200,
        "the longest lifetime prepares a session",
    );
    let answer: serde_json::Value = serde_json::from_slice(&prepared.body).unwrap_or_default();
    let years = answer["expires_at"]
        .as_str()
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map(|at| (at.with_timezone(&chrono::Utc) - chrono::Utc::now()).num_days() / 365);
    log.check(
        years.is_some_and(|years| (99..=100).contains(&years)),
        format!("expires_at lies a hundred years ahead ({years:?} years)"),
    );
}
