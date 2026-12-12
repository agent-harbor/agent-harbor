// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM traffic visualizer's REST routes
//! (`specs/LLM-Traffic-Visualizer.md` § "REST API").
//!
//! The real server runs on a loopback port over the real (in-memory SQLite)
//! database through [`RestHarness`]. Captured traffic reaches it the way the
//! executor stores what a session's recorder sends: `add_session_event` on the
//! session store, which also broadcasts it live; one test writes a real AHR
//! recording with the server's own writer instead. The bodies are mock-LLM
//! traffic written here. No mock objects. The "secrets" are fabricated strings
//! in the formats the redaction detectors recognise, planted to prove they
//! never leave the server.

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    LlmTrafficHead, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionLlmTrafficEvent,
};
use ah_rest_server::models::SessionStore as _;
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::mpsc;

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(20);

/// Fabricated, detector-shaped values (not real credentials).
const FAKE_ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
const FAKE_BEARER_TOKEN: &str = "q8Zr2Lk9Wm4Xp7Tn3Vb6Yc1Df5Gh0Js";

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-llm-traffic-rest-{name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log");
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

fn chunk(id: &str, part: &str, head: &LlmTrafficHead, body: &str) -> SessionEvent {
    SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
        exchange_id: id.as_bytes().to_vec(),
        part: part.as_bytes().to_vec(),
        chunk_index: 0,
        chunk_count: 1,
        head: serde_json::to_vec(head).expect("head"),
        body: body.as_bytes().to_vec(),
        timestamp: 1_762_246_800,
    })
}

/// The events of one captured Anthropic exchange: its request, its streamed
/// response, and its `LlmRequest`.
fn exchange(
    id: &str,
    started_ms: u64,
    system: &str,
    user: &str,
    answer: &str,
) -> Vec<SessionEvent> {
    let request_head = LlmTrafficHead {
        transport: "http".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        headers: vec![
            ("content-type".to_string(), "application/json".to_string()),
            // As an older recording could hold it.
            (
                "authorization".to_string(),
                format!("Bearer {FAKE_BEARER_TOKEN}"),
            ),
        ],
        inference: true,
        started_at_ms: Some(started_ms),
        ended_at_ms: Some(started_ms + 400),
        ..LlmTrafficHead::default()
    };
    let response_head = LlmTrafficHead {
        status: Some(200),
        headers: vec![("content-type".to_string(), "text/event-stream".to_string())],
        responded_at_ms: Some(started_ms + 100),
        ..request_head.clone()
    };
    let request = serde_json::json!({
        "model": "claude-sonnet-x", "max_tokens": 64, "stream": true,
        "system": system,
        "messages": [{"role": "user", "content": user}],
    })
    .to_string();
    let response = [
        serde_json::json!({"type":"message_start","message":{"id":format!("msg_{id}"),"usage":{"input_tokens":10}}}),
        serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":answer}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}),
    ]
    .iter()
    .map(|event| format!("data: {event}\n\n"))
    .collect::<String>();
    vec![
        chunk(id, "request", &request_head, &request),
        chunk(id, "response", &response_head, &response),
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"claude-sonnet-x".to_vec(),
            message_count: 1,
            response_summary: Vec::new(),
            has_tool_calls: false,
            usage: None,
            serving_credential_account: Some(b"work-account".to_vec()),
            is_session_tied: true,
            timestamp: 1_762_246_800,
            capture: Some(Arc::new(SessionLlmRequestCapture {
                exchange_id: Some(id.as_bytes().to_vec()),
                ..SessionLlmRequestCapture::default()
            })),
        }),
    ]
}

async fn store_all(harness: &RestHarness, session_id: &str, events: Vec<SessionEvent>) {
    for event in events {
        harness
            .session_store
            .add_session_event(session_id, event)
            .await
            .expect("store a session event");
    }
}

fn assert_no_planted_secret(what: &str, text: &str) {
    assert!(
        !text.contains(FAKE_ANTHROPIC_KEY),
        "{what} carries the Anthropic key: {text}"
    );
    assert!(
        !text.contains(FAKE_BEARER_TOKEN),
        "{what} carries the bearer token: {text}"
    );
}

/// The list, a detail, the 404 of an unknown exchange, and both exports,
/// none of which carries a credential the stored traffic still held.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#rest-api
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_lists_details_and_exports_redacted() {
    let mut log = TestLog::new("list-detail-export");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    log.record(format!("server {} session {session_id}", harness.rest_url));
    let t0 = 1_762_246_800_000;
    let mut events = exchange(
        "x-1",
        t0,
        "You are the agent.",
        &format!("use {FAKE_ANTHROPIC_KEY}"),
        "OK",
    );
    events.extend(exchange(
        "x-2",
        t0 + 500,
        "You are a sub-agent.",
        "search",
        "Found it",
    ));
    store_all(&harness, &session_id, events).await;

    let http = Client::new();
    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.rest_url
    );

    let response = http.get(&base).send().await.expect("GET list");
    assert_eq!(response.status(), StatusCode::OK);
    let text = response.text().await.expect("list body");
    log.record(format!("list: {text}"));
    assert_no_planted_secret("the list", &text);
    let list: Value = serde_json::from_str(&text).expect("list JSON");
    assert_eq!(list["sessionId"], session_id.as_str());
    assert_eq!(list["captured"], true);
    let exchanges = list["exchanges"].as_array().expect("exchanges");
    assert_eq!(exchanges.len(), 2);
    assert_eq!(exchanges[0]["id"], "x-1");
    assert_eq!(exchanges[0]["model"], "claude-sonnet-x");
    assert_eq!(exchanges[0]["account"], "work-account");
    assert_eq!(exchanges[0]["durationMs"], 400);
    assert_eq!(exchanges[1]["preview"], "Found it");
    assert_eq!(list["threads"].as_array().expect("threads").len(), 2);
    let web = list["links"]["web"].as_str().expect("web link");
    assert!(web.ends_with(&format!("/traffic/{session_id}")), "{web}");
    let timeline = list["links"]["timeline"].as_str().expect("timeline link");
    assert!(
        timeline.ends_with(&format!("/tasks/{session_id}")),
        "{timeline}"
    );

    let filtered: Value = http
        .get(format!("{base}?q=FOUND"))
        .send()
        .await
        .expect("GET filtered")
        .json()
        .await
        .expect("filtered JSON");
    let ids: Vec<&str> = filtered["exchanges"]
        .as_array()
        .expect("exchanges")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(ids, ["x-2"], "the query filters");

    let response = http.get(format!("{base}/exchanges/x-1")).send().await.expect("GET detail");
    assert_eq!(response.status(), StatusCode::OK);
    let text = response.text().await.expect("detail body");
    log.record(format!("detail: {text}"));
    assert_no_planted_secret("the detail", &text);
    let detail: Value = serde_json::from_str(&text).expect("detail JSON");
    assert_eq!(
        detail["conversation"]["system"][0]["text"],
        "You are the agent."
    );
    assert_eq!(detail["responseContent"]["blocks"][0]["text"], "OK");
    assert!(
        detail["request"]["headers"].to_string().contains("[REDACTED"),
        "the authorization header is shown redacted: {}",
        detail["request"]["headers"]
    );

    let missing = http.get(format!("{base}/exchanges/x-nope")).send().await.expect("GET missing");
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let har = http.get(format!("{base}/export?format=har")).send().await.expect("GET har");
    assert_eq!(har.status(), StatusCode::OK);
    let disposition = har.headers()["content-disposition"].to_str().expect("ascii").to_string();
    assert!(disposition.contains(".har"), "{disposition}");
    let text = har.text().await.expect("har body");
    assert_no_planted_secret("the HAR export", &text);
    let har: Value = serde_json::from_str(&text).expect("HAR JSON");
    assert_eq!(har["log"]["version"], "1.2");
    assert_eq!(har["log"]["entries"].as_array().expect("entries").len(), 2);

    let jsonl = http.get(format!("{base}/export?format=jsonl")).send().await.expect("GET jsonl");
    assert_eq!(jsonl.status(), StatusCode::OK);
    let text = jsonl.text().await.expect("jsonl body");
    assert_no_planted_secret("the JSONL export", &text);
    assert_eq!(text.lines().count(), 2);
    for line in text.lines() {
        let pair: Value = serde_json::from_str(line).expect("JSONL line");
        assert!(
            pair["request"]["url"]
                .as_str()
                .expect("url")
                .starts_with("https://api.anthropic.com")
        );
    }

    let bad = http
        .get(format!("{base}/export?format=pcap"))
        .send()
        .await
        .expect("GET bad format");
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
}

/// A shared-viewer scope gets no traffic at all, and an unknown session is a
/// 404.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#rest-api
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_refuses_shared_scopes() {
    let mut log = TestLog::new("shared-scope");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    store_all(&harness, &session_id, exchange("x-1", 1, "s", "u", "a")).await;
    let http = Client::new();
    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.rest_url
    );
    for path in [
        format!("{base}?view=shared"),
        format!("{base}?st=some-token"),
        format!("{base}/exchanges/x-1?view=shared"),
        format!("{base}/export?format=har&st=some-token"),
        format!("{base}/stream?view=shared"),
    ] {
        let response = http.get(&path).send().await.expect("GET");
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
        let body: Value = response.json().await.expect("problem JSON");
        log.record(format!("{path}: {body}"));
        assert_eq!(body["code"], "llm_traffic_owner_only", "{path}: {body}");
        assert!(
            !body.to_string().contains("x-1"),
            "nothing of the traffic: {body}"
        );
    }
    let unknown = http
        .get(format!(
            "{}/api/v1/sessions/no-such-session/llm-traffic",
            harness.rest_url
        ))
        .send()
        .await
        .expect("GET unknown");
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

/// One SSE frame: its event type and data.
#[derive(Debug, Clone)]
struct Frame {
    event: String,
    data: Value,
}

async fn subscribe(http: &Client, url: &str) -> mpsc::UnboundedReceiver<Frame> {
    let response = http.get(url).send().await.expect("open SSE");
    assert_eq!(response.status(), StatusCode::OK, "SSE subscription opens");
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        while let Some(Ok(chunk)) = stream.next().await {
            buffer.extend_from_slice(&chunk);
            while let Some(end) = buffer.windows(2).position(|window| window == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..end + 2).collect();
                let mut event = "message".to_string();
                let mut data = String::new();
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        data.push_str(payload.trim_start());
                    }
                }
                if let Ok(data) = serde_json::from_str::<Value>(&data) {
                    if tx.send(Frame { event, data }).is_err() {
                        return;
                    }
                }
            }
        }
    });
    rx
}

async fn next_frame(sse: &mut mpsc::UnboundedReceiver<Frame>, log: &mut TestLog) -> Frame {
    let frame = tokio::time::timeout(WAIT, sse.recv())
        .await
        .expect("an SSE frame within the wait")
        .expect("the SSE stream is open");
    log.record(format!("SSE {}: {}", frame.event, frame.data));
    frame
}

/// The stream opens with a snapshot of the history, then sends each live
/// exchange as an upsert and the thread list when it changes.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#rest-api
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_stream_sends_snapshot_then_live_exchanges() {
    let mut log = TestLog::new("stream");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    store_all(
        &harness,
        &session_id,
        exchange("x-1", 1_000, "main", "go", "first"),
    )
    .await;

    let http = Client::new();
    let mut sse = subscribe(
        &http,
        &format!(
            "{}/api/v1/sessions/{session_id}/llm-traffic/stream",
            harness.rest_url
        ),
    )
    .await;
    let snapshot = next_frame(&mut sse, &mut log).await;
    assert_eq!(snapshot.event, "snapshot");
    assert_eq!(
        snapshot.data["exchanges"].as_array().expect("exchanges").len(),
        1
    );

    store_all(
        &harness,
        &session_id,
        exchange("x-2", 2_000, "a sub-agent", "look", "live one"),
    )
    .await;
    let mut live_exchange = None;
    let mut saw_threads = false;
    while live_exchange.is_none() || !saw_threads {
        let frame = next_frame(&mut sse, &mut log).await;
        match frame.event.as_str() {
            "exchange" if frame.data["id"] == "x-2" && frame.data["preview"] == "live one" => {
                live_exchange = Some(frame.data)
            }
            "exchange" => {}
            "threads" => {
                saw_threads = frame.data.as_array().is_some_and(|threads| threads.len() == 2)
            }
            other => panic!("unexpected frame {other}: {}", frame.data),
        }
    }
    let live = live_exchange.expect("the live exchange");
    assert_eq!(
        live["threadId"].as_str().map(|id| id.starts_with("t-")),
        Some(true)
    );
}

/// A session whose events are only in its AHR recording (written by the
/// server's own AHR writer) is read from it.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#the-record-it-reads
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_reads_the_ahr_recording() {
    let mut log = TestLog::new("ahr");
    let recordings = tempfile::tempdir().expect("recordings dir");
    let config = ah_rest_server::config::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..ah_rest_server::config::ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let session_id = harness.create_session().await;
    let writer = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    for (index, event) in exchange("x-ahr", 5_000, "s", "from the recording", "recorded")
        .into_iter()
        .enumerate()
    {
        writer.write_event(&session_id, &event, index as u32).expect("write AHR event");
    }
    let list: Value = Client::new()
        .get(format!(
            "{}/api/v1/sessions/{session_id}/llm-traffic",
            harness.rest_url
        ))
        .send()
        .await
        .expect("GET list")
        .json()
        .await
        .expect("list JSON");
    log.record(format!("list: {list}"));
    assert_eq!(list["exchanges"][0]["id"], "x-ahr");
    assert_eq!(list["exchanges"][0]["preview"], "recorded");
}

fn recording_config(recordings: &std::path::Path) -> ah_rest_server::config::ServerConfig {
    ah_rest_server::config::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        api_key: None,
        acp: ah_rest_server::config::AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..ah_rest_server::config::AcpConfig::default()
        },
        recordings_dir: Some(recordings.to_path_buf()),
        ..ah_rest_server::config::ServerConfig::default()
    }
}

/// The recorder writes captured traffic to the AHR recording only, so while
/// the session runs the stream follows the recording even though the store
/// has a broadcaster for the session.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#rest-api
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_stream_follows_the_recording_beside_the_broadcaster() {
    let mut log = TestLog::new("stream-recording");
    let recordings = tempfile::tempdir().expect("recordings dir");
    let harness = RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        recording_config(recordings.path()),
    )
    .await;
    let session_id = harness.create_session().await;
    let writer = ah_rest_server::ahr_events::AhrEventWriterRegistry::new(
        recordings.path().to_path_buf(),
        ah_core::EventStoragePolicy::AhrOnly,
    );
    let mut index = 0_u32;
    let mut write = |events: Vec<SessionEvent>| {
        for event in events {
            writer.write_event(&session_id, &event, index).expect("write AHR event");
            index += 1;
        }
    };
    write(exchange("x-old", 1_000, "main", "first", "recorded before"));

    let http = Client::new();
    let mut sse = subscribe(
        &http,
        &format!(
            "{}/api/v1/sessions/{session_id}/llm-traffic/stream",
            harness.rest_url
        ),
    )
    .await;
    let snapshot = next_frame(&mut sse, &mut log).await;
    assert_eq!(snapshot.event, "snapshot");
    assert_eq!(snapshot.data["exchanges"][0]["id"], "x-old");

    write(exchange("x-new", 2_000, "main", "second", "recorded live"));
    loop {
        let frame = next_frame(&mut sse, &mut log).await;
        assert_ne!(
            frame.event, "end",
            "the running session's stream must not end"
        );
        if frame.event == "exchange"
            && frame.data["id"] == "x-new"
            && frame.data["preview"] == "recorded live"
        {
            break;
        }
        // The already-sent exchange is never resent from the recording.
        assert_ne!(
            frame.data["id"], "x-old",
            "a history event was replayed: {}",
            frame.data
        );
    }
}

/// An ended session's stream sends its snapshot, then `end`, so a client
/// stops instead of reconnecting.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Visualizer.md#rest-api
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_stream_of_an_ended_session_ends() {
    let mut log = TestLog::new("stream-ended");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    let mut events = exchange("x-1", 1_000, "main", "go", "done");
    events.push(SessionEvent::status(
        ah_rest_api_contract::SessionStatus::Completed,
        1_762_246_900,
    ));
    store_all(&harness, &session_id, events).await;
    let http = Client::new();
    let mut sse = subscribe(
        &http,
        &format!(
            "{}/api/v1/sessions/{session_id}/llm-traffic/stream",
            harness.rest_url
        ),
    )
    .await;
    assert_eq!(next_frame(&mut sse, &mut log).await.event, "snapshot");
    assert_eq!(next_frame(&mut sse, &mut log).await.event, "end");
}

/// The events a remote-relay launch's device delivers
/// (`specs/LLM-Traffic-Sources.md` § "Sources"): its declaration, a batch of
/// the remote proxy's request records and a batch of the relay's tunnel
/// records. One proxy path keeps a planted key in its query, as an older
/// proxy line could.
fn remote_relay_events() -> Vec<SessionEvent> {
    use ah_rest_api_contract::llm_traffic_sources::{
        ProxyCaptureSource, ProxyRequestRecord, ProxyRequestsBatch, RelayTunnelRecord,
        RelayTunnelsBatch, RelayTunnelsSource, SOURCES_SCHEMA, SessionEventsSource,
        SourcesDeclaration, TrafficSourceEvent,
    };
    let record = |seq: u64, path: String| ProxyRequestRecord {
        seq,
        at: "2026-11-06T10:00:01.000Z".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path,
        status: 200,
        request_bytes: 10,
        response_bytes: 20,
        latency_ms: 300,
        account: "work".to_string(),
        login_rejected: false,
    };
    [
        TrafficSourceEvent::Sources(SourcesDeclaration {
            schema: SOURCES_SCHEMA,
            recording: "on".to_string(),
            session_events: SessionEventsSource {
                capture: "remote-relay".to_string(),
                bodies: false,
            },
            proxy_capture: Some(ProxyCaptureSource {
                origin: "https://proxy.test:8443".to_string(),
                capture_session_id: "cs-9".to_string(),
            }),
            relay_tunnels: Some(RelayTunnelsSource { declared: true }),
            off_reason: None,
        }),
        TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
            capture_session_id: "cs-9".to_string(),
            records: vec![
                record(1, "/v1/messages".to_string()),
                record(2, format!("/v1/messages?key={FAKE_ANTHROPIC_KEY}")),
            ],
            is_final: true,
        }),
        TrafficSourceEvent::RelayTunnels(RelayTunnelsBatch {
            capture_session_id: "cs-9".to_string(),
            is_final: true,
            records: vec![RelayTunnelRecord {
                seq: 1,
                time: "2026-11-06T10:00:00.000Z".to_string(),
                method: "CONNECT".to_string(),
                target: "api.anthropic.com:443".to_string(),
                host: Some("api.anthropic.com".to_string()),
                route: "remote_proxy".to_string(),
                outcome: "tunnelled".to_string(),
                status: 200,
                ..RelayTunnelRecord::default()
            }],
        }),
    ]
    .iter()
    .map(|source| source.to_event(None, 1_762_423_200))
    .collect()
}

/// LTS-AREQ1 and LTS-AREQ3: a session whose traffic only the remote proxy and
/// the device relay hold is listed by a server that has no access to any
/// proxy host's files, with `availability` `metadata`, and with the planted
/// key in a proxy path redacted.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Sources.md#availability
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_lists_proxy_records_without_proxy_files() {
    let mut log = TestLog::new("proxy-records");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    store_all(&harness, &session_id, remote_relay_events()).await;

    let http = Client::new();
    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.rest_url
    );
    let text = http
        .get(format!("{base}?inference=false"))
        .send()
        .await
        .expect("GET list")
        .text()
        .await
        .expect("list body");
    log.record(format!("list: {text}"));
    assert_no_planted_secret("the list", &text);
    let list: Value = serde_json::from_str(&text).expect("list JSON");
    let ids: Vec<&str> = list["exchanges"]
        .as_array()
        .expect("exchanges")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .collect();
    assert_eq!(ids, ["proxy-cs-9-1", "proxy-cs-9-2"]);
    assert_eq!(list["exchanges"][0]["origin"], "remote-proxy");
    assert_eq!(list["exchanges"][0]["bodies"], "absent");
    assert_eq!(list["availability"]["state"], "metadata");
    assert_eq!(list["availability"]["reason"], "proxy_metadata_only");
    assert_eq!(list["tunnels"].as_array().expect("tunnels").len(), 1);

    let availability: Value = http
        .get(format!("{base}/availability"))
        .send()
        .await
        .expect("GET availability")
        .json()
        .await
        .expect("availability JSON");
    log.record(format!("availability: {availability}"));
    assert_eq!(availability["state"], "metadata");
    let proxy = availability["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["kind"] == "proxy-capture")
        .expect("the proxy source is reported");
    assert_eq!(proxy["state"], "read");
    assert_eq!(proxy["records"], 2);

    let detail = http
        .get(format!("{base}/exchanges/proxy-cs-9-2"))
        .send()
        .await
        .expect("GET detail")
        .text()
        .await
        .expect("detail body");
    assert_no_planted_secret("the proxy record's detail", &detail);
}

/// LTS-AREQ2's server half: the availability route answers `none` with
/// `recording_off` for a recording whose monitoring was disabled, and refuses
/// a shared-viewer scope like the other traffic routes.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Sources.md#availability
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_availability_reports_recording_off() {
    use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
    let mut log = TestLog::new("availability-off");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.rest_url
    );
    let http = Client::new();

    // Nothing recorded and nothing to settle it: unknown, never none.
    let before: Value = http
        .get(format!("{base}/availability"))
        .send()
        .await
        .expect("GET availability")
        .json()
        .await
        .expect("availability JSON");
    log.record(format!("before: {before}"));
    assert_eq!(before["state"], "unknown");
    assert_eq!(before["reason"], "sources_not_declared");

    // The recorder's monitoring record, as it writes it with monitoring off.
    let monitoring = TrafficSourceEvent::Monitoring(serde_json::json!({
        "enabled": false, "transport": "none", "llm_request_capture": false,
    }));
    store_all(
        &harness,
        &session_id,
        vec![monitoring.to_event(None, 1_762_423_200)],
    )
    .await;
    let after: Value = http
        .get(format!("{base}/availability"))
        .send()
        .await
        .expect("GET availability")
        .json()
        .await
        .expect("availability JSON");
    log.record(format!("after: {after}"));
    assert_eq!(after["state"], "none");
    assert_eq!(after["reason"], "recording_off");
    assert!(
        after["detail"].as_str().expect("detail").contains("Monitoring was disabled"),
        "{after}"
    );

    let shared = http
        .get(format!("{base}/availability?view=shared"))
        .send()
        .await
        .expect("GET shared");
    assert_eq!(shared.status(), StatusCode::FORBIDDEN);
}

/// The live stream carries a proxy batch the device delivers while the
/// session runs as `exchange` upserts, and its snapshot's availability
/// agrees with the list route's.
///
/// @tag llm-traffic
/// @tag rest
/// @spec specs/LLM-Traffic-Sources.md#the-view
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn llm_traffic_rest_stream_sends_proxy_records_live() {
    use ah_rest_api_contract::llm_traffic_sources::{
        ProxyRequestRecord, ProxyRequestsBatch, TrafficSourceEvent,
    };
    let mut log = TestLog::new("stream-proxy");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let session_id = harness.create_session().await;
    let mut events = remote_relay_events();
    // Only the declaration up front: the records arrive live.
    events.truncate(1);
    store_all(&harness, &session_id, events).await;

    let http = Client::new();
    let base = format!(
        "{}/api/v1/sessions/{session_id}/llm-traffic",
        harness.rest_url
    );
    let mut sse = subscribe(&http, &format!("{base}/stream")).await;
    let snapshot = next_frame(&mut sse, &mut log).await;
    assert_eq!(snapshot.event, "snapshot");
    let listed: Value =
        http.get(&base).send().await.expect("GET list").json().await.expect("list JSON");
    assert_eq!(snapshot.data["availability"], listed["availability"]);
    assert_eq!(snapshot.data["availability"]["reason"], "source_pending");

    let batch = TrafficSourceEvent::ProxyRequests(ProxyRequestsBatch {
        capture_session_id: "cs-9".to_string(),
        records: vec![ProxyRequestRecord {
            seq: 1,
            at: "2026-11-06T10:00:01.000Z".to_string(),
            method: "POST".to_string(),
            host: "api.anthropic.com".to_string(),
            path: "/v1/messages".to_string(),
            status: 200,
            ..ProxyRequestRecord::default()
        }],
        is_final: false,
    });
    store_all(
        &harness,
        &session_id,
        vec![batch.to_event(None, 1_793_959_201)],
    )
    .await;
    loop {
        let frame = next_frame(&mut sse, &mut log).await;
        if frame.event == "exchange" && frame.data["id"] == "proxy-cs-9-1" {
            assert_eq!(frame.data["origin"], "remote-proxy");
            break;
        }
    }
}
