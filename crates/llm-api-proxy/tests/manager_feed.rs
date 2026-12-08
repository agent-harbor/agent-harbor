// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager proxy-fed baseline's **feed stage**, end to end through the
//! real transparent-capture MITM (`specs/Active-Proxy.md` § "Journal-feed
//! turns (Manager proxy-fed baseline)", `specs/Manager-Agent.md`
//! `FM-AREQ36`).
//!
//! What these tests drive is the production path a Claude Code session takes
//! with request capture: the agent speaks TLS to the MITM (`TlsMitmProxy`,
//! the listener `llm-api-proxy raw-tls-mitm-launch` runs), over HTTP/1.1 and
//! over HTTP/2, and the MITM forwards to the provider. Each test runs every
//! case on both transports.
//!
//! # Mocks
//!
//! - **Fake upstream provider.** A plain-HTTP loopback server stands in for
//!   `api.anthropic.com`. It records every request it receives, head and raw
//!   body bytes, and answers with a one-text-block Messages reply (or a
//!   chosen status). Justification: the properties under test are what the
//!   proxy sends upstream and what it does not; "the upstream received
//!   nothing" and "forwarded byte for byte" are observed counts and bytes
//!   only a recording upstream can give, and no metered call is made to a
//!   real provider. Everything between the client and that server (TLS
//!   termination, both HTTP stacks, the stage, the ledger and the shared
//!   cache record on disk) is the production code.
//!
//! @tag llm-api-proxy
//! @tag manager
//! @spec specs/Active-Proxy.md

use std::collections::HashMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::manager_feed::{
    FEED_MESSAGE_ID_PREFIX, FEED_REPLY_TEXT, HostSession, ManagerFeedRole, ManagerFeedSpec,
    SYNTHESIZED_MANAGER_FEED, register_host_session,
};
use ah_domain_types::monitor_bootstrap::SYNTHESIZED_RESPONSE_HEADER;
use llm_api_proxy::manager_feed::FeedStage;
use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
use llm_api_proxy::monitor_bootstrap::SynthesizedTurnLedger;
use llm_api_proxy::notification_socket::ExpectedEventRequest;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The provider host the agent believes it is talking to.
const PROVIDER_HOST: &str = "api.anthropic.test";

/// The baseline's conversation (`--session-id`, chosen by the Manager host).
const BASELINE: &str = "3c7a9f12-5b6e-4d8a-9c01-2e3f4a5b6c7d";

/// A fork's own new conversation id (`--fork-session` gives it one).
const FORK: &str = "8a2b6e40-5d1f-4e93-b0c7-3c9d4a1e2f58";

/// Claude Code's conversation header.
const CONVERSATION_HEADER: &str = "x-claude-code-session-id";

/// The header only a Claude Code sub-agent's request carries.
const SUBAGENT_HEADER: &str = "x-claude-code-agent-id";

/// What the fake provider answers every forwarded request with.
const UPSTREAM_TEXT: &str = "upstream model reply";

/// The provider request id the fake provider answers with (`request-id`).
const UPSTREAM_REQUEST_ID: &str = "req_fake_upstream_0001";

// ---------------------------------------------------------------------------
// Test log (one file per test; path printed only on failure)
// ---------------------------------------------------------------------------

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("llm-api-proxy-manager-feed-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("{name}-{}-{unique}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The fake provider
// ---------------------------------------------------------------------------

/// One request the fake provider received.
#[derive(Debug, Clone)]
struct UpstreamRequest {
    head: String,
    raw: Vec<u8>,
    body: Value,
}

/// A plain-HTTP fake Anthropic Messages provider that records every request.
struct FakeUpstream {
    addr: SocketAddr,
    received: Arc<Mutex<Vec<UpstreamRequest>>>,
    /// The status it answers with (200 unless a test sets another).
    status: Arc<AtomicU16>,
}

impl FakeUpstream {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind the fake upstream");
        let addr = listener.local_addr().expect("fake upstream address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let status = Arc::new(AtomicU16::new(200));
        let (sink, answer_status) = (received.clone(), status.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let (sink, answer_status) = (sink.clone(), answer_status.clone());
                tokio::spawn(async move {
                    let Some((head, raw)) = read_http_request(&mut socket).await else {
                        return;
                    };
                    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
                    let streaming = body.get("stream").and_then(Value::as_bool).unwrap_or(false);
                    sink.lock().expect("upstream log").push(UpstreamRequest { head, raw, body });
                    let status = answer_status.load(Ordering::SeqCst);
                    let (content_type, payload) = if status == 200 {
                        upstream_reply(streaming)
                    } else {
                        (
                            "application/json",
                            json!({"type": "error", "error": {"type": "api_error", "message": "x"}})
                                .to_string(),
                        )
                    };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
                         request-id: {UPSTREAM_REQUEST_ID}\r\n\
                         connection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self {
            addr,
            received,
            status,
        }
    }

    fn requests(&self) -> Vec<UpstreamRequest> {
        self.received.lock().expect("upstream log").clone()
    }

    fn take(&self) -> Vec<UpstreamRequest> {
        std::mem::take(&mut *self.received.lock().expect("upstream log"))
    }
}

/// Read one HTTP/1.1 request (headers and a `content-length` body).
async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse().ok())?
        })
        .unwrap_or(0usize);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some((head, body))
}

fn upstream_reply(streaming: bool) -> (&'static str, String) {
    let message = json!({
        "id": "msg_upstream", "type": "message", "role": "assistant", "model": "claude-opus-4-7",
        "content": [{"type": "text", "text": UPSTREAM_TEXT}],
        "stop_reason": "end_turn", "stop_sequence": null,
        "usage": {"input_tokens": 10, "output_tokens": 3}
    });
    if !streaming {
        return ("application/json", message.to_string());
    }
    let events = [
        (
            "message_start",
            json!({"type": "message_start", "message": {
            "id": "msg_upstream", "type": "message", "role": "assistant", "model": "claude-opus-4-7",
            "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {"input_tokens": 10, "output_tokens": 0}}}),
        ),
        (
            "content_block_start",
            json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        ),
        (
            "content_block_delta",
            json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": UPSTREAM_TEXT}}),
        ),
        (
            "content_block_stop",
            json!({"type": "content_block_stop", "index": 0}),
        ),
        (
            "message_delta",
            json!({"type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": 3}}),
        ),
        ("message_stop", json!({"type": "message_stop"})),
    ];
    let sse = events
        .iter()
        .map(|(name, data)| format!("event: {name}\ndata: {data}\n\n"))
        .collect::<String>();
    ("text/event-stream", sse)
}

// ---------------------------------------------------------------------------
// The MITM under test
// ---------------------------------------------------------------------------

/// Which HTTP stack the agent speaks to the MITM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Http1,
    Http2,
}

/// A running MITM in front of a fake upstream, and a client that trusts it.
struct ProxiedSession {
    upstream: FakeUpstream,
    client: reqwest::Client,
    transport: Transport,
    /// The MITM's address and CA, for a raw client ([`Self::raw_http11`]).
    addr: SocketAddr,
    ca_pem: String,
    /// What the MITM reported (LLM API calls, tool events).
    events: Mutex<tokio::sync::broadcast::Receiver<ExpectedEventRequest>>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl ProxiedSession {
    async fn start(
        dir: &Path,
        upstream: FakeUpstream,
        transport: Transport,
        stage: Option<Arc<FeedStage>>,
    ) -> Self {
        let ca = generate_ca("agent-harbor-manager-feed-test-ca").expect("generate CA");
        let ca_dir = dir.join(format!("ca-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&ca_dir).expect("CA directory");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, &ca_dir).expect("write CA");
        let (event_tx, events) = tokio::sync::broadcast::channel(256);
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen address"),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                PROVIDER_HOST.to_string(),
                MitmRoute {
                    upstream_base_url: format!("http://{}", upstream.addr),
                    custom_backend_base_url: None,
                },
            )]),
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: Some(event_tx),
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        .expect("bind the MITM");
        let mitm = match stage {
            Some(stage) => mitm.with_manager_feed(stage),
            None => mitm,
        };
        let addr = mitm.local_addr().expect("MITM address");
        let task = tokio::spawn(mitm.run());
        let root = reqwest::Certificate::from_pem(ca.cert_pem.as_bytes()).expect("CA cert");
        let builder = reqwest::Client::builder()
            // Connect straight to the local listener: an ambient HTTPS_PROXY
            // must not intercept the client.
            .no_proxy()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(root)
            .resolve(PROVIDER_HOST, addr)
            .timeout(Duration::from_secs(60));
        let client = match transport {
            Transport::Http1 => builder.http1_only(),
            Transport::Http2 => builder,
        }
        .build()
        .expect("client");
        Self {
            upstream,
            client,
            transport,
            addr,
            ca_pem: ca.cert_pem.clone(),
            events: Mutex::new(events),
            task,
        }
    }

    /// The provider request ids of the LLM API calls the MITM reported
    /// since the last call, one per call.
    fn llm_api_calls(&self) -> Vec<String> {
        let mut events = self.events.lock().expect("events");
        let mut calls = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let ExpectedEventRequest::LlmApiCall(call) = event {
                calls.push(String::from_utf8_lossy(&call.usage_facts.request_id).into_owned());
            }
        }
        calls
    }

    /// Send `request` (a whole HTTP/1.1 request, head and body) over TLS as
    /// written, bypassing the HTTP client's URL normalization; the status.
    async fn raw_http11(&self, request: &[u8]) -> u16 {
        use tokio_rustls::rustls;
        let mut roots = rustls::RootCertStore::empty();
        for cert in rustls_pemfile::certs(&mut self.ca_pem.as_bytes()) {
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
        let tcp = tokio::net::TcpStream::connect(self.addr).await.expect("connect the MITM");
        let mut tls = tokio_rustls::TlsConnector::from(Arc::new(config))
            .connect(
                rustls::pki_types::ServerName::try_from(PROVIDER_HOST.to_string())
                    .expect("server name"),
                tcp,
            )
            .await
            .expect("TLS to the MITM");
        tls.write_all(request).await.expect("write the request");
        let mut answer = Vec::new();
        let mut chunk = [0u8; 4096];
        while !answer.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = tls.read(&mut chunk).await.expect("read the answer");
            if read == 0 {
                break;
            }
            answer.extend_from_slice(&chunk[..read]);
        }
        let head = String::from_utf8_lossy(&answer).into_owned();
        head.split_whitespace().nth(1).and_then(|code| code.parse().ok()).unwrap_or(0)
    }

    /// POST `body` (exactly these bytes) to `path` with `headers`.
    async fn post(&self, path: &str, body: &[u8], headers: &[(&str, &str)]) -> Answer {
        let mut request = self
            .client
            .post(format!("https://{PROVIDER_HOST}{path}"))
            .header("x-api-key", "sk-ant-test")
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.body(body.to_vec()).send().await.expect("send through the MITM");
        let expected = match self.transport {
            Transport::Http1 => reqwest::Version::HTTP_11,
            Transport::Http2 => reqwest::Version::HTTP_2,
        };
        assert_eq!(response.version(), expected, "the transport under test");
        let status = response.status().as_u16();
        let marker = response
            .headers()
            .get(SYNTHESIZED_RESPONSE_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.text().await.expect("response body");
        Answer {
            status,
            marker,
            body,
        }
    }

    /// POST a Messages request as the conversation `conversation`'s own
    /// top-level Claude Code turn.
    async fn turn(&self, conversation: &str, body: &Value) -> Answer {
        self.post(
            "/v1/messages?beta=true",
            &serde_json::to_vec(body).expect("encode"),
            &[
                ("user-agent", "claude-cli/2.1.272 (external, cli)"),
                (CONVERSATION_HEADER, conversation),
            ],
        )
        .await
    }
}

impl Drop for ProxiedSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// One answer the agent got.
#[derive(Debug)]
struct Answer {
    status: u16,
    marker: Option<String>,
    body: String,
}

impl Answer {
    /// The assistant message the answer carries, assembled as Claude Code
    /// assembles a stream (the text deltas into one text block) and replays
    /// it in its next request: `{role, content}`.
    fn replayed_message(&self) -> Value {
        if !self.body.starts_with("event:") {
            let message: Value = serde_json::from_str(&self.body).expect("a JSON message");
            return json!({"role": "assistant", "content": message["content"]});
        }
        let mut text = String::new();
        for line in self.body.lines() {
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            let data: Value = serde_json::from_str(data).expect("an SSE data line");
            if let Some(delta) = data.pointer("/delta/text").and_then(Value::as_str) {
                text.push_str(delta);
            }
        }
        json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
    }

    /// The message id the answer names.
    fn message_id(&self) -> String {
        if !self.body.starts_with("event:") {
            let message: Value = serde_json::from_str(&self.body).expect("a JSON message");
            return message["id"].as_str().unwrap_or_default().to_string();
        }
        self.body
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .find_map(|data| data.pointer("/message/id").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Stages and Claude Code's request shape
// ---------------------------------------------------------------------------

fn feed_spec(role: ManagerFeedRole, state_dir: &Path) -> ManagerFeedSpec {
    ManagerFeedSpec {
        role,
        baseline_conversation: BASELINE.to_string(),
        fork_conversation: None,
        state_dir: state_dir.to_path_buf(),
        fork_margin_blocks: ah_domain_types::manager_feed::DEFAULT_FORK_MARGIN_BLOCKS,
        never_warm: false,
        seed: None,
    }
}

/// A baseline's stage, its ledger in `dir`, its record in `dir/feed`.
fn baseline_stage(dir: &Path) -> Arc<FeedStage> {
    let ledger = SynthesizedTurnLedger::open(&ledger_path(dir)).expect("open the ledger");
    Arc::new(
        FeedStage::new(
            feed_spec(ManagerFeedRole::Baseline, &dir.join("feed")),
            Some(Arc::new(ledger)),
        )
        .expect("baseline stage"),
    )
}

/// A fork's stage of the same baseline (same record directory).
fn fork_stage(dir: &Path) -> Arc<FeedStage> {
    Arc::new(
        FeedStage::new(feed_spec(ManagerFeedRole::Fork, &dir.join("feed")), None)
            .expect("fork stage"),
    )
}

fn ledger_path(dir: &Path) -> PathBuf {
    dir.join(ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE)
}

fn ledger_records(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(ledger_path(dir))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a ledger record"))
        .collect()
}

/// The journal entry `index` as the Manager host delivers it: one user turn.
fn entry(index: usize) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": format!("journal entry {index}: task t{index} finished")}]})
}

/// The fixed reply as Claude Code replays it in its next request.
fn replayed_reply() -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": FEED_REPLY_TEXT}]})
}

/// A Claude Code main-loop request of `messages`.
fn request(messages: Vec<Value>, stream: bool) -> Value {
    json!({
        "model": "claude-opus-4-7",
        "max_tokens": 64000,
        "stream": stream,
        "thinking": {"type": "adaptive"},
        "system": [{"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude.",
                    "cache_control": {"type": "ephemeral"}}],
        "tools": [{"name": "Bash", "description": "Run a command",
                   "input_schema": {"type": "object", "properties": {"command": {"type": "string"}}}}],
        "messages": messages
    })
}

/// The baseline's feed request after `fed` entries were answered: those
/// entries, each followed by the fixed reply, and the new entry. Its blocks
/// are `2 * fed + 1`.
fn feed_request(fed: usize, stream: bool) -> Value {
    let mut messages = Vec::new();
    for index in 0..fed {
        messages.push(entry(index));
        messages.push(replayed_reply());
    }
    messages.push(entry(fed));
    request(messages, stream)
}

fn assert_feed_answer(answer: &Answer, what: &str) {
    assert_eq!(answer.status, 200, "{what}: {}", answer.body);
    assert_eq!(
        answer.marker.as_deref(),
        Some(SYNTHESIZED_MANAGER_FEED),
        "{what}"
    );
    assert_eq!(answer.replayed_message(), replayed_reply(), "{what}");
    assert!(
        answer.message_id().starts_with(FEED_MESSAGE_ID_PREFIX),
        "{what}"
    );
    assert!(!answer.body.contains(UPSTREAM_TEXT), "{what}");
}

fn assert_forwarded(answer: &Answer, what: &str) {
    assert_eq!(answer.status, 200, "{what}: {}", answer.body);
    assert_eq!(answer.marker, None, "{what}");
    assert!(
        answer.body.contains(UPSTREAM_TEXT),
        "{what}: {}",
        answer.body
    );
}

// ---------------------------------------------------------------------------
// The baseline's feed turns are answered and never forwarded
// ---------------------------------------------------------------------------

async fn baseline_feed_turns_are_answered(transport: Transport) {
    let mut log = TestLog::new(&format!("baseline_feed_turns_are_answered_{transport:?}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let session = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(baseline_stage(dir.path())),
    )
    .await;
    // Three entries, streamed and not (Claude Code streams; a JSON answer
    // is the other wire form), well under the warm-up budget.
    for (fed, stream) in [(0, true), (1, false), (2, true)] {
        let answer = session.turn(BASELINE, &feed_request(fed, stream)).await;
        log.record(format!("feed {fed}: {answer:?}"));
        assert_feed_answer(&answer, &format!("feed turn {fed}"));
        // Read as the Manager's host reads it, once the turn has ended: the
        // stage writes the record before it answers (specs/Manager-Agent.md,
        // "An entry counts as fed").
        assert_eq!(
            ledger_records(dir.path()).len(),
            fed + 1,
            "feed turn {fed}'s record is in the ledger when its answer arrives"
        );
    }
    // The canonical spelling: an uppercase id names the same conversation.
    let answer = session.turn(&BASELINE.to_ascii_uppercase(), &feed_request(3, true)).await;
    assert_feed_answer(&answer, "an uppercase session id");
    assert!(
        session.upstream.requests().is_empty(),
        "no feed turn reaches the provider: {:?}",
        session.upstream.requests()
    );
    let records = ledger_records(dir.path());
    assert_eq!(
        records.len(),
        4,
        "one ledger record per answered turn: {records:?}"
    );
    for (index, record) in records.iter().enumerate() {
        assert_eq!(record["kind"], "manager_feed_turn");
        assert_eq!(record["origin"], "agent_harbor_synthesized");
        assert_eq!(record["reply"], FEED_REPLY_TEXT);
        assert_eq!(record["blocks"], 2 * index + 1);
        assert_eq!(record["warm"], false);
        for absent in ["headers", "messages", "body", "request"] {
            assert!(
                record.get(absent).is_none(),
                "the ledger holds no {absent}: {record}"
            );
        }
    }
    let text = std::fs::read_to_string(ledger_path(dir.path())).expect("ledger");
    assert!(
        !text.contains("journal entry") && !text.contains("sk-ant-test"),
        "the ledger holds no request content"
    );
}

#[tokio::test]
async fn baseline_feed_turns_are_answered_over_http1() {
    baseline_feed_turns_are_answered(Transport::Http1).await;
}

#[tokio::test]
async fn baseline_feed_turns_are_answered_over_http2() {
    baseline_feed_turns_are_answered(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// A real turn is always forwarded
// ---------------------------------------------------------------------------

/// One real turn: what it is, its path and its headers.
type RealTurn = (
    &'static str,
    &'static str,
    Vec<(&'static str, &'static str)>,
);

async fn a_real_turn_is_always_forwarded(transport: Transport) {
    let mut log = TestLog::new(&format!("a_real_turn_is_always_forwarded_{transport:?}"));
    let dir = tempfile::tempdir().expect("tempdir");
    // The body of a feed turn: what the baseline would be answered for. The
    // decision must not come from it.
    let body = serde_json::to_vec(&feed_request(2, true)).expect("encode");
    let user_agent = ("user-agent", "claude-cli/2.1.272 (external, cli)");

    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(baseline_stage(dir.path())),
    )
    .await;
    let cases: [RealTurn; 5] = [
        (
            "another conversation",
            "/v1/messages?beta=true",
            vec![user_agent, (CONVERSATION_HEADER, FORK)],
        ),
        (
            "a sub-agent of the baseline",
            "/v1/messages?beta=true",
            vec![
                user_agent,
                (CONVERSATION_HEADER, BASELINE),
                (SUBAGENT_HEADER, "agent-1"),
            ],
        ),
        (
            "a garbage session id",
            "/v1/messages?beta=true",
            vec![user_agent, (CONVERSATION_HEADER, "baseline")],
        ),
        (
            "no session header",
            "/v1/messages?beta=true",
            vec![user_agent],
        ),
        (
            "token counting",
            "/v1/messages/count_tokens?beta=true",
            vec![user_agent, (CONVERSATION_HEADER, BASELINE)],
        ),
    ];
    for (what, path, headers) in &cases {
        let answer = baseline.post(path, &body, headers).await;
        log.record(format!("{what}: {answer:?}"));
        assert_forwarded(&answer, what);
        let received = baseline.upstream.take();
        assert_eq!(received.len(), 1, "{what}: forwarded once");
        assert_eq!(received[0].raw, body, "{what}: forwarded byte for byte");
    }
    assert!(
        ledger_records(dir.path()).is_empty(),
        "nothing was answered"
    );

    // A fork-role session forwards even a request naming the baseline.
    let fork = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(fork_stage(dir.path())),
    )
    .await;
    let answer = fork.turn(BASELINE, &feed_request(2, true)).await;
    assert_forwarded(&answer, "a fork-role session");
    let received = fork.upstream.take();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].raw, body, "the fork forwards byte for byte");

    // A session without a feed stage forwards everything.
    let plain =
        ProxiedSession::start(dir.path(), FakeUpstream::start().await, transport, None).await;
    let answer = plain.turn(BASELINE, &feed_request(2, true)).await;
    assert_forwarded(&answer, "a session without a feed stage");
    let received = plain.upstream.take();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].raw, body, "forwarded byte for byte");
}

#[tokio::test]
async fn a_real_turn_is_always_forwarded_over_http1() {
    a_real_turn_is_always_forwarded(Transport::Http1).await;
}

#[tokio::test]
async fn a_real_turn_is_always_forwarded_over_http2() {
    a_real_turn_is_always_forwarded(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// Warm-up at the lookback
// ---------------------------------------------------------------------------

/// Feed entries `range` to the baseline; the warm calls each one caused.
async fn feed(
    session: &ProxiedSession,
    range: std::ops::Range<usize>,
    log: &mut TestLog,
) -> Vec<(usize, Vec<UpstreamRequest>)> {
    let mut warmed = Vec::new();
    for fed in range {
        let answer = session.turn(BASELINE, &feed_request(fed, true)).await;
        log.record(format!("feed {fed}: status {}", answer.status));
        assert_feed_answer(&answer, &format!("feed turn {fed}"));
        let received = session.upstream.take();
        if !received.is_empty() {
            warmed.push((fed, received));
        }
    }
    warmed
}

async fn the_baseline_is_warmed_at_the_lookback(transport: Transport) {
    let mut log = TestLog::new(&format!(
        "the_baseline_is_warmed_at_the_lookback_{transport:?}"
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let stage = baseline_stage(dir.path());
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(stage.clone()),
    )
    .await;

    // Feed turn `n` carries 2n + 1 blocks; nothing is cached, and the budget
    // is 20 - 5 = 15, so turn 8 (17 blocks) is the first over it.
    let warmed = feed(&baseline, 0..9, &mut log).await;
    let at: Vec<usize> = warmed.iter().map(|(fed, _)| *fed).collect();
    assert_eq!(
        at,
        vec![8],
        "exactly one warm call, at the first turn over the budget"
    );
    let warm = &warmed[0].1;
    assert_eq!(warm.len(), 1, "one upstream request");
    let sent = feed_request(8, true);
    assert_eq!(warm[0].body["max_tokens"], 1);
    assert_eq!(warm[0].body["stream"], false);
    for field in ["messages", "system", "tools", "thinking", "model"] {
        assert_eq!(
            warm[0].body[field], sent[field],
            "the warm call keeps {field}"
        );
    }
    assert!(
        warm[0].head.to_ascii_lowercase().contains("x-api-key: sk-ant-test"),
        "the warm call goes through the session's credential path"
    );
    let content_types = warm[0]
        .head
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("content-type:"))
        .count();
    assert_eq!(
        content_types, 1,
        "exactly one content-type: {}",
        warm[0].head
    );
    let calls = baseline.llm_api_calls();
    assert_eq!(
        calls.len(),
        1,
        "the warm call is reported as an LLM API call, and no answered feed turn is"
    );
    assert_eq!(stage.read_record().cached_blocks, 17);
    let records = ledger_records(dir.path());
    assert_eq!(records.len(), 9);
    assert_eq!(records[8]["warm"], true);
    assert_eq!(records[8]["warm_call"]["status"], 200);
    // The ledger links the feed turn to the exchange its warm call published.
    assert_eq!(calls[0], UPSTREAM_REQUEST_ID);
    assert_eq!(
        records[8]["warm_call"]["request_id"], calls[0],
        "the ledger names the warm call's published request id"
    );

    // Without a fork the next warm call would be at turn 17 (35 - 17 > 15).
    // Feed to turn 12, then a fork asks its question on the baseline after
    // turn 12 (25 blocks and the reply: 26 cached).
    assert!(feed(&baseline, 9..13, &mut log).await.is_empty());
    let fork = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(fork_stage(dir.path())),
    )
    .await;
    let mut history = feed_request(12, true)["messages"].as_array().expect("messages").clone();
    history.push(replayed_reply());
    history.push(json!({"role": "user", "content": [{"type": "text", "text": "What changed?"}]}));
    assert_forwarded(
        &fork.turn(FORK, &request(history, true)).await,
        "the fork's question",
    );
    assert_eq!(
        stage.read_record().cached_blocks,
        26,
        "the fork advanced the record"
    );

    // Next warm: 2n + 1 - 26 > 15, so turn 21; none from 13 to 20.
    let warmed = feed(&baseline, 13..22, &mut log).await;
    let at: Vec<usize> = warmed.iter().map(|(fed, _)| *fed).collect();
    assert_eq!(at, vec![21], "the fork's cache moved the next warm call");
}

#[tokio::test]
async fn the_baseline_is_warmed_at_the_lookback_over_http1() {
    the_baseline_is_warmed_at_the_lookback(Transport::Http1).await;
}

#[tokio::test]
async fn the_baseline_is_warmed_at_the_lookback_over_http2() {
    the_baseline_is_warmed_at_the_lookback(Transport::Http2).await;
}

async fn a_failing_warm_call_still_answers_and_does_not_advance(transport: Transport) {
    let mut log = TestLog::new(&format!("a_failing_warm_call_{transport:?}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let stage = baseline_stage(dir.path());
    let upstream = FakeUpstream::start().await;
    upstream.status.store(500, Ordering::SeqCst);
    let baseline =
        ProxiedSession::start(dir.path(), upstream, transport, Some(stage.clone())).await;
    let warmed = feed(&baseline, 0..10, &mut log).await;
    let at: Vec<usize> = warmed.iter().map(|(fed, _)| *fed).collect();
    // The failed warm at turn 8 advanced nothing, so turn 9 warms again.
    assert_eq!(
        at,
        vec![8, 9],
        "a failed warm call is retried on the next turn"
    );
    assert_eq!(
        stage.read_record().cached_blocks,
        0,
        "a failed warm advances nothing"
    );
    let records = ledger_records(dir.path());
    assert_eq!(records[8]["warm_call"]["status"], 500);
    assert_eq!(records[8]["warm_call"]["error_type"], "api_error");
}

#[tokio::test]
async fn a_failing_warm_call_still_answers_and_does_not_advance_over_http1() {
    a_failing_warm_call_still_answers_and_does_not_advance(Transport::Http1).await;
}

#[tokio::test]
async fn a_failing_warm_call_still_answers_and_does_not_advance_over_http2() {
    a_failing_warm_call_still_answers_and_does_not_advance(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// A fork's forwarded request carries the baseline as its prefix
// ---------------------------------------------------------------------------

async fn a_fork_carries_the_baseline_prefix(transport: Transport) {
    let mut log = TestLog::new(&format!("a_fork_carries_the_baseline_prefix_{transport:?}"));
    let dir = tempfile::tempdir().expect("tempdir");
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(baseline_stage(dir.path())),
    )
    .await;
    // Feed four entries as Claude Code would: each request replays the
    // previous ones with the reply the proxy actually sent.
    let mut messages: Vec<Value> = Vec::new();
    let mut last_feed = Vec::new();
    for index in 0..4 {
        messages.push(entry(index));
        last_feed = messages.clone();
        let answer = baseline.turn(BASELINE, &request(messages.clone(), true)).await;
        log.record(format!("feed {index}: {answer:?}"));
        assert_feed_answer(&answer, "feed turn");
        messages.push(answer.replayed_message());
    }
    assert!(baseline.upstream.requests().is_empty());

    // The fork (`--resume BASELINE --fork-session`): the baseline's history,
    // then its question, under its own conversation id.
    let fork = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(fork_stage(dir.path())),
    )
    .await;
    let mut fork_messages = messages.clone();
    fork_messages
        .push(json!({"role": "user", "content": [{"type": "text", "text": "Summarize."}]}));
    assert_forwarded(
        &fork.turn(FORK, &request(fork_messages, true)).await,
        "the fork",
    );
    let received = fork.upstream.requests();
    assert_eq!(received.len(), 1);
    let forwarded = received[0].body["messages"].as_array().expect("messages");
    let mut expected_prefix = last_feed;
    expected_prefix.push(replayed_reply());
    assert!(forwarded.len() > expected_prefix.len());
    assert_eq!(
        &forwarded[..expected_prefix.len()],
        expected_prefix.as_slice(),
        "the fork's request starts with the baseline's last answered feed request and the fixed reply"
    );
}

#[tokio::test]
async fn a_fork_carries_the_baseline_prefix_over_http1() {
    a_fork_carries_the_baseline_prefix(Transport::Http1).await;
}

#[tokio::test]
async fn a_fork_carries_the_baseline_prefix_over_http2() {
    a_fork_carries_the_baseline_prefix(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// A feed turn that cannot be read is refused
// ---------------------------------------------------------------------------

async fn an_unreadable_feed_turn_is_refused(transport: Transport) {
    let dir = tempfile::tempdir().expect("tempdir");
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(baseline_stage(dir.path())),
    )
    .await;
    let answer = baseline
        .post(
            "/v1/messages",
            b"{not json",
            &[(CONVERSATION_HEADER, BASELINE)],
        )
        .await;
    assert_eq!(answer.status, 400, "{answer:?}");
    assert!(
        baseline.upstream.requests().is_empty(),
        "an unreadable feed turn is not forwarded"
    );
    assert!(ledger_records(dir.path()).is_empty());
}

/// A feed turn the ledger cannot record is refused with `500` and not
/// forwarded. The ledger is `/dev/full`, where every write fails (`ENOSPC`),
/// the one real file whose writes fail for any user.
#[cfg(target_os = "linux")]
async fn an_unrecordable_feed_turn_is_refused(transport: Transport) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = SynthesizedTurnLedger::open(Path::new("/dev/full")).expect("open /dev/full");
    let stage = FeedStage::new(
        feed_spec(ManagerFeedRole::Baseline, &dir.path().join("feed")),
        Some(Arc::new(ledger)),
    )
    .expect("stage");
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(Arc::new(stage)),
    )
    .await;
    let answer = baseline.turn(BASELINE, &feed_request(0, true)).await;
    assert_eq!(answer.status, 500, "{answer:?}");
    assert!(
        baseline.upstream.requests().is_empty(),
        "nothing is forwarded"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unrecordable_feed_turn_is_refused_over_http1() {
    an_unrecordable_feed_turn_is_refused(Transport::Http1).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_unrecordable_feed_turn_is_refused_over_http2() {
    an_unrecordable_feed_turn_is_refused(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// The endpoint is the one the provider would see
// ---------------------------------------------------------------------------

/// A target with a dot segment (`/v1/messages/.`) is resolved to
/// `/v1/messages/` before it is sent upstream (WHATWG URL parsing,
/// <https://url.spec.whatwg.org/#single-dot-path-segment>), so it is a
/// Messages request to the provider and a feed turn here. An HTTP client
/// normalizes the target itself, so the request is written raw.
#[tokio::test]
async fn a_dot_segment_target_is_judged_as_the_provider_sees_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        Transport::Http1,
        Some(baseline_stage(dir.path())),
    )
    .await;
    let body = serde_json::to_vec(&feed_request(0, false)).expect("encode");
    let mut request = format!(
        "POST /v1/messages/. HTTP/1.1\r\nHost: {PROVIDER_HOST}\r\ncontent-type: application/json\r\n\
         x-api-key: sk-ant-test\r\n{CONVERSATION_HEADER}: {BASELINE}\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(&body);
    let status = baseline.raw_http11(&request).await;
    assert_eq!(status, 200);
    assert!(
        baseline.upstream.requests().is_empty(),
        "the feed turn is answered, not forwarded to /v1/messages/"
    );
    assert_eq!(ledger_records(dir.path()).len(), 1);
}

/// HTTP/2 allows header values that are not UTF-8. A sub-agent header with
/// such a value still marks a sub-agent's request: its presence decides,
/// whatever it holds.
#[tokio::test]
async fn a_sub_agent_header_that_is_not_utf8_still_marks_a_sub_agent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let baseline = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        Transport::Http2,
        Some(baseline_stage(dir.path())),
    )
    .await;
    let response = baseline
        .client
        .post(format!("https://{PROVIDER_HOST}/v1/messages"))
        .header("x-api-key", "sk-ant-test")
        .header("content-type", "application/json")
        .header(CONVERSATION_HEADER, BASELINE)
        .header(
            SUBAGENT_HEADER,
            reqwest::header::HeaderValue::from_bytes(b"agent-\xff").expect("an obs-text value"),
        )
        .body(serde_json::to_vec(&feed_request(0, true)).expect("encode"))
        .send()
        .await
        .expect("send");
    assert_eq!(response.version(), reqwest::Version::HTTP_2);
    assert_eq!(response.status().as_u16(), 200);
    assert!(response.headers().get(SYNTHESIZED_RESPONSE_HEADER).is_none());
    assert_eq!(
        baseline.upstream.requests().len(),
        1,
        "the sub-agent's turn is forwarded"
    );
}

#[tokio::test]
async fn an_unreadable_feed_turn_is_refused_over_http1() {
    an_unreadable_feed_turn_is_refused(Transport::Http1).await;
}

#[tokio::test]
async fn an_unreadable_feed_turn_is_refused_over_http2() {
    an_unreadable_feed_turn_is_refused(Transport::Http2).await;
}

// ---------------------------------------------------------------------------
// A long-lived host: several sessions behind one proxy, registered by file
// ---------------------------------------------------------------------------

/// A second baseline of the same host process.
const SECOND_BASELINE: &str = "5e4d3c2b-1a09-4f8e-a7d6-c5b4a3928170";
/// A session the host never registers.
const UNREGISTERED: &str = "9f8e7d6c-5b4a-4392-8170-6f5e4d3c2b1a";

/// A host's stage (role `host`), its ledger in `dir`, its state in `dir/feed`.
fn host_stage(dir: &Path) -> Arc<FeedStage> {
    let ledger = SynthesizedTurnLedger::open(&ledger_path(dir)).expect("open the ledger");
    let spec = ManagerFeedSpec::from_json(
        &json!({"role": "host", "state_dir": dir.join("feed")}).to_string(),
    )
    .expect("a host spec");
    Arc::new(FeedStage::new(spec, Some(Arc::new(ledger))).expect("host stage"))
}

/// `specs/Active-Proxy.md` § "Journal-feed turns", long-lived host: one
/// proxy, one stage of role `host`, and the sessions the host registers.
/// A request sent before its session is registered is forwarded; the feed
/// turns of two registered baselines are answered, each under its own
/// conversation; a registered fork is forwarded and its first turn advances
/// its own baseline's record; an unregistered session is forwarded.
async fn a_host_answers_its_registered_baselines(transport: Transport) {
    let mut log = TestLog::new(&format!(
        "a_host_answers_its_registered_baselines_{transport:?}"
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join("feed");
    let session = ProxiedSession::start(
        dir.path(),
        FakeUpstream::start().await,
        transport,
        Some(host_stage(dir.path())),
    )
    .await;
    // claude-code-acp's first request, sent before the host registered it.
    assert_forwarded(
        &session.turn(BASELINE, &feed_request(0, true)).await,
        "before the registration",
    );
    assert_eq!(session.upstream.take().len(), 1);
    for baseline in [BASELINE, SECOND_BASELINE] {
        register_host_session(
            &state,
            &HostSession::Baseline {
                conversation: baseline.into(),
            },
        )
        .expect("register");
    }
    let mut messages: Vec<Value> = Vec::new();
    for index in 0..3 {
        messages.push(entry(index));
        let answer = session.turn(BASELINE, &request(messages.clone(), true)).await;
        log.record(format!("feed {index}: {answer:?}"));
        assert_feed_answer(&answer, "the first baseline's feed");
        messages.push(answer.replayed_message());
    }
    assert_feed_answer(
        &session.turn(SECOND_BASELINE, &feed_request(0, false)).await,
        "the second baseline's feed",
    );
    assert!(
        session.upstream.requests().is_empty(),
        "no feed turn reaches the provider: {:?}",
        session.upstream.requests()
    );
    let conversations: Vec<Value> = ledger_records(dir.path())
        .iter()
        .map(|record| record["conversation"].clone())
        .collect();
    assert_eq!(
        conversations,
        [
            json!(BASELINE),
            json!(BASELINE),
            json!(BASELINE),
            json!(SECOND_BASELINE)
        ]
    );

    // The fork (`session/fork`): its own id, registered as forking BASELINE.
    register_host_session(
        &state,
        &HostSession::Fork {
            conversation: FORK.into(),
            baseline: BASELINE.into(),
        },
    )
    .expect("register the fork");
    let mut fork_messages = messages.clone();
    fork_messages
        .push(json!({"role": "user", "content": [{"type": "text", "text": "Summarize."}]}));
    assert_forwarded(
        &session.turn(FORK, &request(fork_messages, true)).await,
        "the fork",
    );
    assert_forwarded(
        &session.turn(UNREGISTERED, &feed_request(1, true)).await,
        "an unregistered session",
    );
    let received = session.upstream.take();
    assert_eq!(received.len(), 2, "the fork and the unregistered session");
    let stage = host_stage(dir.path());
    assert_eq!(
        stage.read_record_of(BASELINE).cached_blocks,
        6,
        "the fork's first turn cached its baseline's 6 fed blocks"
    );
    assert_eq!(stage.read_record_of(SECOND_BASELINE).cached_blocks, 0);
    log.record(format!("records: {:?}", ledger_records(dir.path())));
}

#[tokio::test]
async fn a_host_answers_its_registered_baselines_over_http1() {
    a_host_answers_its_registered_baselines(Transport::Http1).await;
}

#[tokio::test]
async fn a_host_answers_its_registered_baselines_over_http2() {
    a_host_answers_its_registered_baselines(Transport::Http2).await;
}
