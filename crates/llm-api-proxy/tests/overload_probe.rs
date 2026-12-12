// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The provider probe a recorder asks for before it resumes a session the
//! provider's overload stopped (HD-AREQ6, `specs/Halt-Discovery.md` → "Probe
//! before prompting"), through each proxy path: the request-rewriting proxy
//! (`llm-api-proxy proxy`), and the TLS MITM (`llm-api-proxy raw-tls-mitm`)
//! with a session over HTTP and one over the Responses WebSocket.
//!
//! Each test sends one agent turn the provider overloads, which the proxy
//! (with a zero retry budget) hands back at once, opening a held sequence;
//! then it acts as the recorder: it connects to the proxy's notification
//! socket with the recorder's own client
//! (`ah_core::expected_events_client::ExpectedEventsClient`), reads the
//! hand-off notice, and probes the sequence
//! (`ExpectedEventsClient::overload_prober`).
//!
//! ## Mocks, justified
//!
//! The provider is the scenario LLM mock (`llm-api-proxy test-server`):
//! provider overloads cannot be produced on demand from a live provider, and
//! the mock scripts exactly the shapes the probe classifies, an overload
//! that lasts a set time (`repeatForMs`), then an answer, or another error.
//! The agent's turn is sent by the test, with the request shape Codex sends:
//! the probe concerns the proxy and the recorder's client, which are the
//! production code (the proxy binary, its notification socket, the
//! recorder's client), not the agent.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::expected_events_client::{
    ExpectedEventRequest, ExpectedEventsClient, OverloadProbeOutcome, OverloadProbeReply,
    OverloadProber, overload_hold_phases,
};
use futures::{SinkExt, StreamExt};
use llm_api_proxy::notification_socket::NOTIFICATION_OVERLOAD_HOLD_ENV as OVERLOAD_HOLD_READERS_ENV;
use serde_json::{Value, json};
use tokio::process::Command;

/// The request-rewriting proxy routes this session key to the mock.
const SESSION_KEY: &str = "test-key-main_agent";
/// The model the request-rewriting proxy's session routes to the mock. The
/// proxy forwards the agent's payload as it is (the mapping chooses the
/// provider), so the provider sees the agent's model.
const MAPPED_MODEL: &str = "gpt-5.1-codex";
/// The model of the agent's turns.
const AGENT_MODEL: &str = "gpt-5.5";
/// How long the scripted overload lasts after the agent's turn first meets
/// it: long enough for a probe sent right after the hand-off to meet it too.
const OVERLOAD_WINDOW_MS: u64 = 3_000;
/// The recorder's wait for a probe's answer in these tests.
const PROBE_WAIT: Duration = Duration::from_secs(20);

/// The proxy path under test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProxyPath {
    Rewriting,
    MitmHttp,
    MitmWebSocket,
}

/// A scripted overload lasting `window_ms` (none: answered once), then
/// `then`.
fn overload_then(window_ms: Option<u64>, then: &str) -> String {
    let repeat = window_ms.map(|ms| format!("          repeatForMs: {ms}\n")).unwrap_or_default();
    format!(
        r#"name: "overload_probe"
timeline:
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity. Please try a different model."
{repeat}{then}"#
    )
}

const PONG: &str = r#"  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;

const SERVER_ERROR: &str = r#"  - llmResponse:
      - error:
          errorType: server_error
          code: internal_error
          statusCode: 500
          message: "The server had an error processing the request."
"#;

fn proxy_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_llm-api-proxy"))
}

/// Poll `file` until it contains `needle` followed by a port number.
async fn wait_for_port(file: &Path, needle: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            if let Some(port) = text.split(needle).nth(1).and_then(|rest| {
                rest.trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|digits| digits.parse().ok())
            }) {
                return port;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{} never reported its port ({needle})",
            file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Spawn `llm-api-proxy <args>` with `env`, its output in `log`.
fn spawn_proxy_process(
    args: &[String],
    env: &[(&str, &std::ffi::OsStr)],
    log: &Path,
) -> tokio::process::Child {
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(proxy_bin())
        .args(args)
        .envs(env.iter().copied())
        .env("RUST_LOG", "info")
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true)
        .spawn()
        .expect("spawn llm-api-proxy")
}

/// A Codex Responses request of the main conversation.
fn agent_request(model: &str) -> Value {
    json!({
        "model": model,
        "instructions": "You are Codex, a coding agent.",
        "input": [{"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": "fix the failing test"}]}],
        "tools": [{"type": "function", "name": "shell", "parameters": {"type": "object"}}],
        "tool_choice": "auto",
        "previous_response_id": "resp_earlier",
        "prompt_cache_key": "conversation-1",
        "include": ["reasoning.encrypted_content"],
        "store": false,
        "stream": true,
        "reasoning": {"effort": "medium", "summary": "auto"}
    })
}

/// The recorder: the notices read from the proxy's socket, and the prober
/// of the same connection.
struct Recorder {
    notices: Arc<Mutex<Vec<ExpectedEventRequest>>>,
    prober: OverloadProber,
    reader: tokio::task::JoinHandle<()>,
}

impl Recorder {
    async fn connect(socket: &Path) -> Self {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut client = loop {
            match ExpectedEventsClient::connect(socket).await {
                Ok(client) => break client,
                Err(error) => {
                    assert!(
                        Instant::now() < deadline,
                        "notification socket {}: {error}",
                        socket.display()
                    );
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        let prober = client.overload_prober();
        let notices: Arc<Mutex<Vec<ExpectedEventRequest>>> = Arc::default();
        let sink = notices.clone();
        let reader = tokio::spawn(async move {
            while let Ok(request) = client.recv_request().await {
                sink.lock().expect("notices").push(request);
            }
        });
        Self {
            notices,
            prober,
            reader,
        }
    }

    /// The held sequence a hand-off notice opened, within 30 s.
    async fn handed_off_sequence(&self) -> String {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(id) =
                self.notices.lock().expect("notices").iter().find_map(|notice| match notice {
                    ExpectedEventRequest::OverloadHold(hold)
                        if hold.phase == overload_hold_phases::HANDED_OFF =>
                    {
                        Some(String::from_utf8_lossy(&hold.sequence_id).into_owned())
                    }
                    _ => None,
                })
            {
                return id;
            }
            assert!(Instant::now() < deadline, "no hand-off notice");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The notices that would make the probe the session's traffic: an LLM
    /// request or its captured traffic, or a change to the held sequence.
    fn traffic_and_sequence_notices(&self) -> Vec<String> {
        self.notices
            .lock()
            .expect("notices")
            .iter()
            .filter_map(|notice| match notice {
                ExpectedEventRequest::LlmApiCall(call) => Some(format!(
                    "LlmApiCall {}",
                    String::from_utf8_lossy(&call.model)
                )),
                ExpectedEventRequest::LlmTraffic(_) => Some("LlmTraffic".to_string()),
                ExpectedEventRequest::OverloadHold(hold) => Some(format!(
                    "OverloadHold phase {} handoffs {}",
                    hold.phase, hold.handoffs
                )),
                _ => None,
            })
            .collect()
    }

    async fn probe(&self, sequence_id: &str, probe_id: u64) -> OverloadProbeReply {
        self.prober.probe(sequence_id, probe_id, PROBE_WAIT).await
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

/// The scenario mock and a proxy of `path` in front of it, with the
/// recorder connected to the proxy's notification socket.
struct Rig {
    path: ProxyPath,
    dir: tempfile::TempDir,
    _socket_dir: tempfile::TempDir,
    _mock: tokio::process::Child,
    _proxy: tokio::process::Child,
    proxy_port: u16,
    ca_pem: Option<String>,
    request_log: PathBuf,
    recorder: Recorder,
}

impl Rig {
    async fn start(path: ProxyPath, scenario: &str) -> Self {
        let dir = tempfile::Builder::new().prefix("overload-probe-").tempdir().expect("dir");
        let scenario_file = dir.path().join("scenario.yaml");
        std::fs::write(&scenario_file, scenario).expect("write scenario");
        let request_log = dir.path().join("upstream-requests.jsonl");
        let mock_log = dir.path().join("scenario-mock.log");
        let mock = spawn_proxy_process(
            &[
                "test-server".to_string(),
                "--port".to_string(),
                "0".to_string(),
                "--scenario-file".to_string(),
                scenario_file.display().to_string(),
                "--agent-type".to_string(),
                "codex".to_string(),
                "--request-log".to_string(),
                request_log.display().to_string(),
                "--log-body".to_string(),
                // The probe's headers are checked too.
                "--log-headers".to_string(),
                // One JSON record per line.
                "--minimize-logs".to_string(),
            ],
            &[],
            &mock_log,
        );
        let mock_port = wait_for_port(&mock_log, "listening on port").await;
        let mock_url = format!("http://127.0.0.1:{mock_port}");
        // A Unix socket path is limited to ~104 bytes.
        let socket_dir = tempfile::Builder::new().prefix("op-").tempdir_in("/tmp").expect("dir");
        let socket = socket_dir.path().join("n.sock");
        let proxy_log = dir.path().join("proxy.log");
        let readers = [(OVERLOAD_HOLD_READERS_ENV, socket.as_os_str())];
        let (proxy, proxy_port, ca_pem) = match path {
            ProxyPath::Rewriting => {
                let proxy = spawn_proxy_process(
                    &[
                        "proxy".to_string(),
                        "--port".to_string(),
                        "0".to_string(),
                        "--api-key".to_string(),
                        "placeholder".to_string(),
                        "--notification-socket".to_string(),
                        socket.display().to_string(),
                        "--overload-retry-budget-ms".to_string(),
                        "0".to_string(),
                    ],
                    &readers,
                    &proxy_log,
                );
                let port = wait_for_port(&proxy_log, "listening on port").await;
                let prepared = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .expect("http client")
                    .post(format!("http://127.0.0.1:{port}/prepare-session"))
                    .json(&json!({
                        "api_key": SESSION_KEY,
                        "providers": [{
                            "name": "openai",
                            "base_url": format!("{mock_url}/v1"),
                            "headers": {"authorization": "Bearer upstream-placeholder"},
                        }],
                        "model_mappings": [{
                            "source_pattern": "gpt",
                            "provider": "openai",
                            "model": MAPPED_MODEL,
                        }],
                        "default_provider": "openai",
                        "auto_switch_enabled": false,
                    }))
                    .send()
                    .await
                    .expect("prepare-session");
                assert!(
                    prepared.status().is_success(),
                    "prepare-session: {prepared:?}"
                );
                (proxy, port, None)
            }
            ProxyPath::MitmHttp | ProxyPath::MitmWebSocket => {
                let ca = llm_api_proxy::mitm::generate_ca("overload probe test CA").expect("CA");
                let (cert, key) = llm_api_proxy::mitm::write_ca_to_dir(&ca, &dir.path().join("ca"))
                    .expect("CA files");
                let route = format!("api.openai.com={mock_url},backend={mock_url}");
                let proxy = spawn_proxy_process(
                    &[
                        "raw-tls-mitm".to_string(),
                        "--port".to_string(),
                        "0".to_string(),
                        "--ca-cert".to_string(),
                        cert.display().to_string(),
                        "--ca-key".to_string(),
                        key.display().to_string(),
                        "--route".to_string(),
                        route,
                        "--disable-http2".to_string(),
                        "--notification-socket".to_string(),
                        socket.display().to_string(),
                        "--overload-retry-budget-ms".to_string(),
                        "0".to_string(),
                    ],
                    &readers,
                    &proxy_log,
                );
                let port = wait_for_port(&proxy_log, "Raw TLS MITM listening on 127.0.0.1:").await;
                (proxy, port, Some(ca.cert_pem))
            }
        };
        let recorder = Recorder::connect(&socket).await;
        Self {
            path,
            dir,
            _socket_dir: socket_dir,
            _mock: mock,
            _proxy: proxy,
            proxy_port,
            ca_pem,
            request_log,
            recorder,
        }
    }

    /// Send one agent turn through the proxy and read its answer to the
    /// end: with a zero retry budget, the provider's overload is handed back
    /// at once. Returns what the agent read.
    async fn send_agent_turn(&self) -> String {
        match self.path {
            ProxyPath::Rewriting => {
                let response = reqwest::Client::builder()
                    .no_proxy()
                    .build()
                    .expect("client")
                    .post(format!("http://127.0.0.1:{}/v1/responses", self.proxy_port))
                    .bearer_auth(SESSION_KEY)
                    .json(&agent_request(AGENT_MODEL))
                    .send()
                    .await
                    .expect("agent turn");
                format!(
                    "{} {}",
                    response.status(),
                    response.text().await.unwrap_or_default()
                )
            }
            ProxyPath::MitmHttp => {
                let response = self
                    .mitm_http_client()
                    .post(format!(
                        "https://api.openai.com:{}/v1/responses",
                        self.proxy_port
                    ))
                    .bearer_auth("agent-session-token")
                    .json(&agent_request(AGENT_MODEL))
                    .send()
                    .await
                    .expect("agent turn");
                format!(
                    "{} {}",
                    response.status(),
                    response.text().await.unwrap_or_default()
                )
            }
            ProxyPath::MitmWebSocket => self.send_websocket_turn().await,
        }
    }

    fn mitm_http_client(&self) -> reqwest::Client {
        let ca = self.ca_pem.as_deref().expect("the MITM's CA");
        reqwest::Client::builder()
            .no_proxy()
            .resolve("api.openai.com", ([127, 0, 0, 1], self.proxy_port).into())
            .add_root_certificate(reqwest::Certificate::from_pem(ca.as_bytes()).expect("CA"))
            .build()
            .expect("client")
    }

    /// A Responses WebSocket turn through the MITM, read until the turn's
    /// error frame (the hand-off).
    async fn send_websocket_turn(&self) -> String {
        use tokio_rustls::rustls;
        let ca = self.ca_pem.as_deref().expect("the MITM's CA");
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut ca.as_bytes()) {
            roots.add(cert.expect("CA cert")).expect("add the CA");
        }
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("client TLS versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", self.proxy_port))
            .await
            .expect("connect the MITM");
        let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(
                rustls::pki_types::ServerName::try_from("api.openai.com".to_string())
                    .expect("server name"),
                tcp,
            )
            .await
            .expect("TLS to the MITM");
        let request = tokio_tungstenite::tungstenite::http::Request::builder()
            .uri("wss://api.openai.com/v1/responses")
            .header("host", "api.openai.com")
            .header("authorization", "Bearer agent-session-token")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            // Codex's Responses WebSocket handshake names the beta it
            // speaks (`OpenAI-Beta: responses_websockets=2026-02-06`,
            // `codex-rs/core/src/client.rs`); it says nothing of an HTTP
            // request.
            .header("openai-beta", "responses_websockets=2026-02-06")
            .header(
                "sec-websocket-key",
                tokio_tungstenite::tungstenite::handshake::client::generate_key(),
            )
            .body(())
            .expect("upgrade request");
        let (mut ws, _) = tokio_tungstenite::client_async(request, tls)
            .await
            .expect("upgrade through the MITM");
        let mut create = agent_request(AGENT_MODEL);
        create["type"] = json!("response.create");
        create.as_object_mut().expect("object").remove("stream");
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            create.to_string(),
        ))
        .await
        .expect("send the turn");
        let mut read = String::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            let Ok(Some(Ok(message))) =
                tokio::time::timeout(Duration::from_secs(30), ws.next()).await
            else {
                break;
            };
            let text = message.to_text().unwrap_or_default().to_string();
            read.push_str(&text);
            read.push('\n');
            let kind = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| value["type"].as_str().map(str::to_owned));
            if matches!(
                kind.as_deref(),
                Some("error" | "response.failed" | "response.completed")
            ) {
                break;
            }
        }
        let _ = ws.close(None).await;
        read
    }

    /// The bodies of the requests the provider received whose input is the
    /// probe's, one per request (the mock may record a request more than
    /// once, under its one request id).
    fn probe_requests(&self) -> Vec<Value> {
        self.probe_entries().into_iter().map(|entry| entry["body"].clone()).collect()
    }

    /// The headers of those requests, as the provider received them.
    fn probe_request_headers(&self) -> Vec<Value> {
        self.probe_entries().into_iter().map(|entry| entry["headers"].clone()).collect()
    }

    fn probe_entries(&self) -> Vec<Value> {
        let mut seen = std::collections::HashSet::new();
        std::fs::read_to_string(&self.request_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["type"] == "request")
            .filter(|entry| entry["body"]["input"][0]["content"][0]["text"] == "ping")
            .filter(|entry| seen.insert(entry["request_id"].to_string()))
            .collect()
    }

    fn logs(&self) -> String {
        format!("logs in {}", self.dir.path().display())
    }
}

/// The probe of a sequence the provider still overloads is `overloaded`;
/// once the overload is over it is `recovered`. The probe is the
/// handed-back request reduced to the session's model and mode with one
/// `ping` input. It is not the session's traffic: no LLM request or traffic
/// notice is published for it, and it neither ends nor extends the held
/// sequence, which a later probe still finds open.
async fn assert_overloaded_then_recovered(path: ProxyPath) {
    let rig = Rig::start(path, &overload_then(Some(OVERLOAD_WINDOW_MS), PONG)).await;
    let first_overload = Instant::now();
    let answer = rig.send_agent_turn().await;
    // The provider's overload window opened when the turn first reached it:
    // after `first_overload`, and before the agent read the hand-off. Each
    // bound below takes the side that holds however long the proxy took to
    // forward the turn (the MITM's first TLS handshake and leaf certificate
    // among it): the first probe must run inside the window counted from
    // `first_overload`, and the recovery probe after it counted from here.
    let handed_back = Instant::now();
    assert!(
        answer.contains("server_error") || answer.contains("503"),
        "{path:?}: the agent got the hand-off: {answer}; {}",
        rig.logs()
    );
    let sequence = rig.recorder.handed_off_sequence().await;
    // Let the turn's own notices arrive before the baseline is taken.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = rig.recorder.traffic_and_sequence_notices();

    let overloaded = rig.recorder.probe(&sequence, 1).await;
    assert!(
        first_overload.elapsed() < Duration::from_millis(OVERLOAD_WINDOW_MS),
        "{path:?}: the first probe ran inside the overload window; {}",
        rig.logs()
    );
    assert_eq!(
        overloaded.outcome,
        OverloadProbeOutcome::Overloaded,
        "{path:?}: {overloaded:?}; {}",
        rig.logs()
    );

    let window_end = handed_back + Duration::from_millis(OVERLOAD_WINDOW_MS + 300);
    tokio::time::sleep_until(window_end.into()).await;
    let recovered = rig.recorder.probe(&sequence, 2).await;
    assert_eq!(
        recovered,
        OverloadProbeReply {
            outcome: OverloadProbeOutcome::Recovered,
            status: 200,
            detail: String::new(),
        },
        "{path:?}: {}",
        rig.logs()
    );

    let probes = rig.probe_requests();
    assert_eq!(
        probes.len(),
        2,
        "{path:?}: one request per probe; {}",
        rig.logs()
    );
    for probe in &probes {
        assert_eq!(
            probe["model"], AGENT_MODEL,
            "{path:?}: the model the session's request went upstream with"
        );
        assert_eq!(probe["instructions"], "You are Codex, a coding agent.");
        assert_eq!(probe["reasoning"]["effort"], "medium");
        assert_eq!(probe["stream"], true);
        for dropped in [
            "tools",
            "tool_choice",
            "previous_response_id",
            "prompt_cache_key",
            "include",
            "type",
        ] {
            assert!(
                probe.get(dropped).is_none(),
                "{path:?}: {dropped} dropped: {probe}"
            );
        }
    }

    // The probe is an HTTPS request on every path: it carries none of a
    // WebSocket handshake's own headers, the Responses WebSocket's beta
    // among them, and it does carry the session's credential.
    for headers in rig.probe_request_headers() {
        let headers = headers.as_object().cloned().unwrap_or_else(|| {
            panic!(
                "{path:?}: the mock logged the probe's headers; {}",
                rig.logs()
            )
        });
        for (name, value) in &headers {
            let name = name.to_ascii_lowercase();
            let from_the_handshake = name.starts_with("sec-websocket-")
                || (name == "openai-beta"
                    && value.as_str().unwrap_or_default().contains("responses_websockets"));
            assert!(
                !from_the_handshake,
                "{path:?}: the probe sent the handshake's {name}: {value}; {}",
                rig.logs()
            );
        }
        assert!(
            headers.keys().any(|name| name.eq_ignore_ascii_case("authorization")),
            "{path:?}: the probe carries the session's credential: {headers:?}"
        );
    }

    // A probe of the same sequence still finds it open.
    let again = rig.recorder.probe(&sequence, 3).await;
    assert_ne!(
        again.outcome,
        OverloadProbeOutcome::NoSequence,
        "{path:?}: the probes did not end the sequence: {again:?}"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        rig.recorder.traffic_and_sequence_notices(),
        before,
        "{path:?}: the probes published no LLM request, no traffic and no sequence change; {}",
        rig.logs()
    );
}

/// A probe the provider answers with another error is `failed`, with the
/// status and what the provider said; a probe of a sequence that is not open
/// is `no_sequence` and sends nothing.
async fn assert_failed_and_no_sequence(path: ProxyPath) {
    let rig = Rig::start(path, &overload_then(None, SERVER_ERROR)).await;
    let answer = rig.send_agent_turn().await;
    let sequence = rig.recorder.handed_off_sequence().await;
    let failed = rig.recorder.probe(&sequence, 1).await;
    assert_eq!(
        (failed.outcome, failed.status),
        (OverloadProbeOutcome::Failed, 500),
        "{path:?}: {failed:?} (the turn read {answer}); {}",
        rig.logs()
    );
    assert!(
        failed.detail.contains("internal_error") || failed.detail.contains("server had an error"),
        "{path:?}: the provider's words: {}",
        failed.detail
    );
    let unknown = rig.recorder.probe("no-such-sequence", 2).await;
    assert_eq!(
        unknown.outcome,
        OverloadProbeOutcome::NoSequence,
        "{path:?}"
    );
    assert_eq!(
        rig.probe_requests().len(),
        1,
        "{path:?}: nothing sent for no_sequence"
    );
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_overloaded_then_recovered_rewriting() {
    assert_overloaded_then_recovered(ProxyPath::Rewriting).await;
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_overloaded_then_recovered_mitm_http() {
    assert_overloaded_then_recovered(ProxyPath::MitmHttp).await;
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_overloaded_then_recovered_mitm_websocket() {
    assert_overloaded_then_recovered(ProxyPath::MitmWebSocket).await;
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_failed_and_no_sequence_rewriting() {
    assert_failed_and_no_sequence(ProxyPath::Rewriting).await;
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_failed_and_no_sequence_mitm_http() {
    assert_failed_and_no_sequence(ProxyPath::MitmHttp).await;
}

/// @tag halt-discovery
/// @spec specs/Halt-Discovery.md#resuming-after-an-overload-the-proxy-could-not-absorb
#[tokio::test(flavor = "multi_thread")]
async fn probe_failed_and_no_sequence_mitm_websocket() {
    assert_failed_and_no_sequence(ProxyPath::MitmWebSocket).await;
}
