// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fixture the usage-summary tests share (`usage_summary.rs`,
//! `usage_summary_stream.rs`): a real `ah-rest-server` on a loopback port with
//! its real database and a real temporary recordings directory, the usage
//! records of the TUI's replayed session
//! (`crates/ah-tui/tests/cost_meter.rs`, `resumed_session`) and a small SSE
//! reader.
//!
//! # Mocks
//!
//! None. The server is `DefaultServerDependencies::new_read_only` (the real
//! stack without the task executor, so no queued work runs), reached over
//! real HTTP with `reqwest`. Records reach it the two ways the product's do:
//! as the remote proxy posts them (`POST /api/v1/llm-proxy/usage` with a
//! service token scoped `llm-usage:write`, naming a device token), and as a
//! device's recorder uploads them to the session's `events.ahr`
//! (`POST /api/v1/sessions/{id}/recording/append`). The one direct database
//! write is the session's launcher row (`tasks.created_by_user_id`), which
//! the task route would write for a session launched through it.
//!
//! # The figures
//!
//! The `EXPECTED_*` constants are literals. They were computed outside the
//! code under test, from the price table's rows
//! (`crates/ah-llm-cost/data/price-table.toml`) and the records' token
//! fields below, in exact rational arithmetic (rows `claude-opus-5-5` input
//! 4 and output 20 USD per million tokens, cache read 0.05 of input, 5-minute
//! writes 1.25 and 1-hour writes 2.0 of input; `claude-sonnet-5-5` 2 and 10;
//! `claude-haiku-4-5` 1 and 5, read 0.1), and the same literals are asserted
//! against the TUI's session cost in `cost_meter.rs`
//! (`the_figures_equal_the_rest_servers_literals`), so the browser and the TUI
//! show equal figures for equal records.

#![allow(dead_code)]

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ah_local_db::Database;
use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, SessionStatus, TokenUsage};
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use base64::Engine as _;
use futures::StreamExt as _;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::sync::mpsc;

/// `[input, cache read, 5-minute write, 1-hour write, output]` tokens.
pub type Tokens = [u64; 5];

/// The replayed session's distinct requests: id, role, model, tokens. A
/// `/clear` (req_04), a compaction (req_05), an auxiliary title call (req_06)
/// and a resume (req_07, req_08), as in the TUI's fixture.
pub const REQUESTS: [(&str, &str, &str, Tokens); 8] = [
    (
        "req_01",
        "main",
        "claude-opus-5-5",
        [1_200, 0, 18_000, 0, 900],
    ),
    (
        "req_02",
        "subagent",
        "claude-sonnet-5-5",
        [3_000, 0, 9_000, 0, 2_000],
    ),
    (
        "req_03",
        "main",
        "claude-opus-5-5",
        [400, 18_000, 3_000, 0, 1_500],
    ),
    (
        "req_04",
        "main",
        "claude-opus-5-5",
        [900, 0, 0, 12_000, 300],
    ),
    (
        "req_05",
        "compaction",
        "claude-opus-5-5",
        [200, 12_000, 0, 0, 4_000],
    ),
    (
        "req_06",
        "auxiliary",
        "claude-haiku-4-5",
        [600, 0, 0, 0, 20],
    ),
    (
        "req_07",
        "main",
        "claude-opus-5-5",
        [1_000, 0, 30_000, 0, 700],
    ),
    (
        "req_08",
        "main",
        "claude-opus-5-5",
        [300, 30_000, 2_000, 0, 1_100],
    ),
];

/// The sum of the eight requests, millionths of a dollar: 112_800 + 48_500 +
/// 50_200 + 105_600 + 83_200 + 700 + 168_000 + 39_200.
pub const EXPECTED_TOTAL_MICRO_USD: u64 = 608_200;
/// The cost of req_01, req_03, req_04, req_07 and req_08.
pub const EXPECTED_MAIN_MICRO_USD: u64 = 475_800;
/// req_02, the sonnet subagent call.
pub const EXPECTED_SUBAGENT_MICRO_USD: u64 = 48_500;
/// req_05, the compaction.
pub const EXPECTED_COMPACTION_MICRO_USD: u64 = 83_200;
/// req_06, the haiku title call.
pub const EXPECTED_AUXILIARY_MICRO_USD: u64 = 700;
/// The opus requests.
pub const EXPECTED_OPUS_MICRO_USD: u64 = 559_000;
/// By token kind: uncached input, cache reads, 5-minute and 1-hour writes,
/// output.
pub const EXPECTED_BY_KIND_MICRO_USD: [u64; 5] = [22_600, 12_000, 287_500, 96_000, 190_100];
/// The rate when the replayed session's last three requests (req_06, req_07
/// and req_08, each wholly inside the 5-minute window) are all the window
/// holds: (700 + 168_000 + 39_200) micro-dollars over 5 minutes, per hour.
pub const EXPECTED_RATE_MICRO_USD_PER_HOUR: u64 = 2_494_800;
/// req_08, the last main request: 300 + 30_000 + 2_000 + 1_100 tokens.
pub const EXPECTED_CONTEXT_TOKENS: u64 = 33_400;
/// 33_400 of the 1_000_000-token window of `claude-opus-5-5`, rounded.
pub const EXPECTED_CONTEXT_PERCENT: u64 = 3;
/// `claude-opus-5-5`'s window in the price table.
pub const EXPECTED_WINDOW_TOKENS: u64 = 1_000_000;
/// The occupancy of req_04 (13_200 tokens), the last main request before the
/// compaction, and of req_07 (31_700 tokens), the first after it, in percent.
pub const EXPECTED_COMPACTION_BEFORE_PERCENT: u64 = 1;
pub const EXPECTED_COMPACTION_AFTER_PERCENT: u64 = 3;

/// The wire usage record of one Anthropic request served by the remote proxy
/// on an API key (no plan windows), from `started` to `completed` ms.
pub fn usage_event(
    id: &str,
    role: &str,
    model: &str,
    [input, read, w5, w1, output]: Tokens,
    (started, completed): (u64, u64),
) -> SessionLlmUsageEvent {
    let raw = json!({
        "input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read,
        "cache_creation_input_tokens": w5 + w1,
        "cache_creation": {"ephemeral_5m_input_tokens": w5, "ephemeral_1h_input_tokens": w1},
    });
    SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: role.as_bytes().to_vec(),
        model: model.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(w5 + w1),
            cache_creation_ephemeral_5m_input_tokens: Some(w5),
            cache_creation_ephemeral_1h_input_tokens: Some(w1),
            output_tokens: Some(output),
            raw_provider_usage_json: Some(serde_json::to_vec(&raw).expect("json")),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work-api".to_vec()),
        started_at_ms: started,
        completed_at_ms: completed,
        ..Default::default()
    }
}

/// The replayed session's records as the proxy and the recorder see them,
/// request `i` completing `(i + 1)` minutes after `anchor_ms - 10 minutes`
/// (each running 20 seconds), then the resumed agent's transcript copy of
/// req_07 and req_08 reported a second time (a retry): ten records, eight
/// requests.
pub fn resumed_session(anchor_ms: u64) -> Vec<SessionLlmUsageEvent> {
    let start = anchor_ms - 10 * 60_000;
    let mut events: Vec<SessionLlmUsageEvent> = REQUESTS
        .iter()
        .enumerate()
        .map(|(index, &(id, role, model, tokens))| {
            let completed = start + (index as u64 + 1) * 60_000;
            usage_event(id, role, model, tokens, (completed - 20_000, completed))
        })
        .collect();
    let mut transcript = events[6].clone();
    transcript.source = b"transcript".to_vec();
    events.push(transcript);
    events.push(events[7].clone());
    events
}

/// A subscription request (its response carried the plan's usage windows):
/// no real cost yet.
pub fn subscription_request(anchor_ms: u64) -> SessionLlmUsageEvent {
    let mut event = usage_event(
        "req_plan",
        "main",
        "claude-opus-5-5",
        [0, 0, 0, 0, 100_000],
        (anchor_ms - 30_000, anchor_ms - 10_000),
    );
    event.account = Some(b"max-plan".to_vec());
    event.window_headers =
        Some(br#"{"anthropic-ratelimit-unified-5h-utilization":"0.4"}"#.to_vec());
    event
}

/// The wall clock, Unix milliseconds.
pub fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("ms")
}

/// The price table's `version`, read as plain TOML.
pub fn price_table_version() -> String {
    let document: toml::Value =
        toml::from_str(include_str!("../../../ah-llm-cost/data/price-table.toml")).expect("table");
    document["version"].as_str().expect("version").to_string()
}

/// A per-test log file; its path is printed only when the test fails.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-usage-summary-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    pub fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn random_secret(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// The tenant single-user servers run in.
const DEFAULT_TENANT: &str = "00000000-0000-0000-0000-000000000000";

/// A running server and the credentials it accepts: a shared owner key and
/// two per-user keys (`alice`, `bob`), as the proxy tests configure.
pub struct Env {
    pub base: String,
    pub client: reqwest::Client,
    pub state: AppState,
    pub db: Arc<Database>,
    pub recordings: tempfile::TempDir,
    pub owner_key: String,
    pub alice_key: String,
    pub bob_key: String,
    service_token: String,
    alice_device: String,
    alice_token: String,
    seq: AtomicU32,
    _server: tokio::task::JoinHandle<()>,
}

impl Env {
    /// The server with the stream's keep-alive period set to `keep_alive`
    /// (`None`: the server's default).
    pub async fn start(keep_alive: Option<Duration>) -> Self {
        let recordings = tempfile::tempdir().expect("recordings dir");
        let owner_key = random_secret("owner-key");
        let alice_key = random_secret("alice-key");
        let bob_key = random_secret("bob-key");
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = probe.local_addr().expect("addr");
        drop(probe);
        let mut config = ServerConfig {
            bind_addr: addr,
            recordings_dir: Some(recordings.path().to_path_buf()),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::from([
                (alice_key.clone(), "alice".to_string()),
                (bob_key.clone(), "bob".to_string()),
            ])),
            jwt_secret: Some(random_secret("session-secret")),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        if let Some(keep_alive) = keep_alive {
            config.usage_summary_keep_alive_millis =
                u32::try_from(keep_alive.as_millis()).expect("a short keep-alive");
            config.watch_keep_alive_millis =
                u32::try_from(keep_alive.as_millis()).expect("a short keep-alive");
        }
        let deps = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server dependencies");
        let (state, mut aborts) = deps.into_state_with_abort_handles();
        let db = state.db.clone();
        let server = Server::with_state(config, state.clone()).await.expect("server");
        let base = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            server.run().await.expect("server run");
            for abort in aborts.drain(..) {
                abort.abort();
            }
        });
        let client = reqwest::Client::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Ok(response) = client.get(format!("{base}/api/v1/healthz")).send().await {
                if response.status().is_success() {
                    break;
                }
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the server did not start"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let mut env = Self {
            base,
            client,
            state,
            db,
            recordings,
            owner_key,
            alice_key,
            bob_key,
            service_token: String::new(),
            alice_device: String::new(),
            alice_token: String::new(),
            // Past the sequence numbers the session's own creation records (its
            // `queued` status is event 1 of the recording), so no uploaded frame
            // is taken for one the server already holds.
            seq: AtomicU32::new(100),
            _server: handle,
        };
        env.mint_proxy_credentials().await;
        env
    }

    /// The `Authorization` header value of an API key.
    pub fn auth(key: &str) -> String {
        format!("ApiKey {key}")
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// The proxy's service token (`llm-usage:write`) and Alice's device token
    /// the capture sessions run on.
    async fn mint_proxy_credentials(&mut self) {
        let response = self
            .client
            .post(self.url("/api/v1/llm-proxy/service-tokens"))
            .header("authorization", Self::auth(&self.owner_key))
            .json(&json!({"name": "proxy-usage", "scopes": ["llm-usage:write"]}))
            .send()
            .await
            .expect("mint the service token");
        assert_eq!(response.status(), StatusCode::CREATED, "service token");
        let body: Value = response.json().await.expect("service token JSON");
        self.service_token = body["token"].as_str().expect("token").to_string();
        self.alice_device = uuid::Uuid::new_v4().simple().to_string();
        let response = self
            .client
            .post(self.url("/api/v1/llm-proxy/device-tokens"))
            .header("authorization", Self::auth(&self.alice_key))
            .json(&json!({"device_id": self.alice_device, "label": "test device"}))
            .send()
            .await
            .expect("issue the device token");
        assert_eq!(response.status(), StatusCode::CREATED, "device token");
        let body: Value = response.json().await.expect("device token JSON");
        self.alice_token = body["token"].as_str().expect("token").to_string();
    }

    /// Post `records` of `session` to the hub as the remote proxy posts them:
    /// first the announcement of the capture session (an item with no
    /// record), then one item per record. Returns how many items the hub
    /// accepted (the announcement included).
    pub async fn post_usage(&self, session: &str, records: &[SessionLlmUsageEvent]) -> u64 {
        let item = |record: Option<&SessionLlmUsageEvent>| {
            let mut item = json!({
                "capture_session_id": "cs-1",
                "ah_session_id": session,
                "device_id": self.alice_device,
                "token_sha256": sha256_hex(&self.alice_token),
            });
            if let Some(record) = record {
                let mut record = serde_json::to_value(record).expect("record JSON");
                record["sessionId"] = json!(session);
                item["record"] = record;
            }
            item
        };
        let mut items = vec![item(None)];
        items.extend(records.iter().map(|record| item(Some(record))));
        let response = self
            .client
            .post(self.url("/api/v1/llm-proxy/usage"))
            .header("authorization", format!("Bearer {}", self.service_token))
            .json(&json!({ "items": items }))
            .send()
            .await
            .expect("post usage");
        let status = response.status();
        let body = response.text().await.expect("body");
        assert_eq!(status, StatusCode::OK, "the proxy's batch: {body}");
        let answer: Value = serde_json::from_str(&body).expect("answer JSON");
        assert_eq!(answer["refused"], json!(0), "nothing refused: {body}");
        answer["accepted"].as_u64().expect("accepted")
    }

    /// A session with a row on this server, launched by `launcher` (the
    /// creator of its task, `tasks.created_by_user_id`, which is whom the
    /// proxy's records of a session with a row are pinned to).
    pub async fn create_session(&self, launcher: &str) -> String {
        let request =
            ah_rest_server::test_harness::rest_harness::RestHarness::sample_task_request();
        let session = self
            .state
            .session_store
            .create_session(&request)
            .await
            .expect("create the session")
            .into_iter()
            .next()
            .expect("a session");
        let task = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO tasks (id, prompt, status, org_id, created_by_user_id) \
             VALUES (?, 'usage summary test', 'running', ?, ?)",
        )
        .bind(&task)
        .bind(DEFAULT_TENANT)
        .bind(launcher)
        .execute(self.db.pool())
        .await
        .expect("record the session's task");
        let linked = sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(&task)
            .bind(&session)
            .execute(self.db.pool())
            .await
            .expect("link the session to its task");
        assert_eq!(linked.rows_affected(), 1, "the session has a row");
        session
    }

    /// The session's `events.ahr` path.
    pub fn events_ahr(&self, session: &str) -> PathBuf {
        ah_rest_server::ahr_events::events_ahr_path(self.recordings.path(), session)
    }

    /// Upload `events` to the session's `events.ahr` as a device's recorder
    /// does (`POST /api/v1/sessions/{id}/recording/append`).
    pub async fn append_events(&self, session: &str, events: &[SessionEvent]) {
        let payloads: Vec<(u8, Vec<u8>)> = events
            .iter()
            .map(|event| {
                (
                    session_event_kind_tag(event),
                    serde_json::to_vec(event).expect("event JSON"),
                )
            })
            .collect();
        self.append_payloads(session, payloads).await;
    }

    /// Upload one `AgentEvent` record with an arbitrary JSON `payload`.
    pub async fn append_raw_payload(&self, session: &str, payload: Vec<u8>) {
        self.append_payloads(
            session,
            vec![(ah_recorder::format::EVENT_TAG_AGENT_MESSAGE, payload)],
        )
        .await;
    }

    async fn append_payloads(&self, session: &str, payloads: Vec<(u8, Vec<u8>)>) {
        let mut frames = Vec::new();
        let mut last = 0;
        for (tag, payload) in payloads {
            last = self.seq.fetch_add(1, Ordering::SeqCst) + 1;
            let record = Record::AgentEvent(RecAgentEvent::new(
                1_000_000 + u64::from(last),
                last,
                tag,
                payload,
            ));
            let mut body = Vec::new();
            record.write_to(&mut body).expect("serialize the record");
            frames.extend_from_slice(&(body.len() as u32).to_le_bytes());
            frames.extend_from_slice(&body);
        }
        let response = self
            .client
            .post(self.url(&format!("/api/v1/sessions/{session}/recording/append")))
            .header("authorization", Self::auth(&self.owner_key))
            .json(&json!({
                "frames": base64::engine::general_purpose::STANDARD.encode(&frames),
                "lastEventSeq": last,
            }))
            .send()
            .await
            .expect("append");
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        assert_eq!(status, StatusCode::OK, "append: {body}");
    }

    /// Upload `records` as usage events.
    pub async fn append_usage(&self, session: &str, records: &[SessionLlmUsageEvent]) {
        let events: Vec<SessionEvent> =
            records.iter().cloned().map(SessionEvent::LlmUsage).collect();
        self.append_events(session, &events).await;
    }

    /// The session ended: a terminal status event in its recording.
    pub async fn append_completed(&self, session: &str) {
        self.append_events(
            session,
            &[SessionEvent::status(SessionStatus::Completed, now_ms())],
        )
        .await;
    }

    /// `GET /api/v1/sessions/{id}/usage-summary` as `authorization` (none:
    /// no credential).
    pub async fn summary(&self, session: &str, authorization: Option<&str>) -> (StatusCode, Value) {
        let mut request =
            self.client.get(self.url(&format!("/api/v1/sessions/{session}/usage-summary")));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        let response = request.send().await.expect("summary request");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// The summary as its owner (Alice) reads it, which must be `200`.
    pub async fn summary_ok(&self, session: &str) -> Value {
        let (status, body) = self.summary(session, Some(&Self::auth(&self.alice_key))).await;
        assert_eq!(status, StatusCode::OK, "summary: {body}");
        body
    }

    /// Open any SSE route.
    pub async fn open_sse(
        &self,
        path: &str,
        authorization: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<SseReader, StatusCode> {
        let mut request = self.client.get(self.url(path));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.expect("stream request");
        if response.status() != StatusCode::OK {
            return Err(response.status());
        }
        Ok(SseReader::spawn(response))
    }

    /// Open the session's watch at its detail level, where the usage-summary
    /// stream's frames now are (`snapshot` first, then `change`).
    pub async fn open_stream(
        &self,
        session: &str,
        authorization: Option<&str>,
        headers: &[(&str, &str)],
    ) -> Result<SseReader, StatusCode> {
        self.open_sse(
            &format!("/api/v1/sessions/{session}/watch?level=detail"),
            authorization,
            headers,
        )
        .await
    }
}

/// One thing an SSE response sent.
#[derive(Debug, Clone)]
pub enum Sse {
    /// An event with data (`summary`, `end`, `session`, ...), and the raw block.
    Event {
        name: String,
        data: Value,
        raw: String,
        at: Instant,
    },
    /// A `: keep-alive` comment.
    KeepAlive { at: Instant },
}

impl Sse {
    pub fn at(&self) -> Instant {
        match self {
            Self::Event { at, .. } | Self::KeepAlive { at } => *at,
        }
    }

    /// The data of a `summary` event.
    pub fn summary(&self) -> Option<&Value> {
        match self {
            Self::Event { name, data, .. } if name == "summary" => Some(data),
            _ => None,
        }
    }
}

/// Reads an SSE response in a task and hands its blocks over a channel; the
/// channel closes when the response does.
pub struct SseReader {
    rx: mpsc::UnboundedReceiver<Sse>,
    /// Every raw block read so far.
    pub raw: String,
}

impl SseReader {
    fn spawn(response: reqwest::Response) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut stream = response.bytes_stream();
            let mut buffer = String::new();
            while let Some(Ok(chunk)) = stream.next().await {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(end) = buffer.find("\n\n") {
                    let block: String = buffer.drain(..end + 2).collect();
                    let at = Instant::now();
                    let mut name = "message".to_string();
                    let mut data = String::new();
                    let mut comment = false;
                    for line in block.lines() {
                        if line.starts_with(':') {
                            comment = true;
                        } else if let Some(value) = line.strip_prefix("event:") {
                            name = value.trim().to_string();
                        } else if let Some(value) = line.strip_prefix("data:") {
                            data.push_str(value.trim());
                        }
                    }
                    let item = if comment && data.is_empty() {
                        Sse::KeepAlive { at }
                    } else {
                        Sse::Event {
                            name,
                            data: serde_json::from_str(&data).unwrap_or(Value::String(data)),
                            raw: block,
                            at,
                        }
                    };
                    if tx.send(item).is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            rx,
            raw: String::new(),
        }
    }

    /// The next block within `wait`: `Ok(None)` when the response closed,
    /// `Err(())` when nothing came in time.
    pub async fn next(&mut self, wait: Duration) -> Result<Option<Sse>, ()> {
        match tokio::time::timeout(wait, self.rx.recv()).await {
            Ok(item) => {
                if let Some(Sse::Event { raw, .. }) = &item {
                    self.raw.push_str(raw);
                }
                Ok(item)
            }
            Err(_) => Err(()),
        }
    }

    /// The next `summary` frame within `wait` (keep-alives skipped).
    pub async fn next_summary(&mut self, wait: Duration) -> Value {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next(left).await {
                // The detail snapshot carries the usage summary under `summary`.
                Ok(Some(Sse::Event { name, data, .. })) if name == "snapshot" => {
                    return data["summary"].clone();
                }
                // Other frames (a keep-alive, a change) are skipped until the snapshot.
                Ok(Some(_)) => continue,
                other => panic!("no snapshot frame within {wait:?}: {other:?}"),
            }
        }
    }

    /// Everything that arrives within `window`.
    pub async fn collect_for(&mut self, window: Duration) -> Vec<Sse> {
        let deadline = tokio::time::Instant::now() + window;
        let mut items = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.next(left).await {
                Ok(Some(item)) => items.push(item),
                Ok(None) | Err(()) => return items,
            }
        }
    }
}

/// `summary["cost"][field]` as an integer.
pub fn cost_of(summary: &Value, field: &str) -> u64 {
    summary["cost"][field]
        .as_u64()
        .unwrap_or_else(|| panic!("cost.{field} in {summary}"))
}

/// The `summary` frames among `items`.
pub fn summaries(items: &[Sse]) -> Vec<&Value> {
    items.iter().filter_map(Sse::summary).collect()
}

/// The JSON payload of every `AgentEvent` record of the `events.ahr` at
/// `path`, in file order (the raw records, not the decoded events).
pub fn ahr_agent_payloads(path: &std::path::Path) -> Vec<String> {
    let mut reader = ah_recorder::AhrReader::new(path).expect("open events.ahr");
    reader
        .read_all_records()
        .expect("read events.ahr")
        .into_iter()
        .filter_map(|record| match record {
            Record::AgentEvent(event) => Some(String::from_utf8_lossy(&event.payload).into_owned()),
            _ => None,
        })
        .collect()
}

/// Whether a recorded payload (or any text) is a usage summary: it carries
/// the fields only a `SessionUsageSummary` has.
pub fn looks_like_a_summary(text: &str) -> bool {
    ["\"usageSource\"", "\"asOfMs\"", "\"priceTableVersion\""]
        .iter()
        .any(|key| text.contains(key))
}

/// What a session's `events.ahr` holds: the number of `llm_usage` records and
/// the payloads that look like usage summaries. This is the persistence check
/// of the stream: it must find the posted records and no summary.
pub fn persisted_usage_and_summaries(path: &std::path::Path) -> (usize, Vec<String>) {
    let payloads = ahr_agent_payloads(path);
    let usage = payloads
        .iter()
        .filter(|payload| {
            serde_json::from_str::<SessionEvent>(payload)
                .is_ok_and(|event| matches!(event, SessionEvent::LlmUsage(_)))
        })
        .count();
    let summaries = payloads.into_iter().filter(|payload| looks_like_a_summary(payload)).collect();
    (usage, summaries)
}
