// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt-cache warmth estimate over REST (`specs/Inbox-Prioritization.md`
//! § "Where it lives", § "Stake"; milestone M2 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! The real server runs on a loopback port over the real (in-memory SQLite)
//! database through [`RestHarness`], whose cache-warmth tracker is wired to
//! the session store as in production. The only stand-in is the tracker's
//! clock: a [`ManualWarmthClock`], the server's injectable clock, so a
//! 5-minute cache expires without waiting five minutes. A captured LLM
//! request is pushed through the session store exactly as the executor
//! stores one it receives from a session's recorder.

mod common;

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{
    SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent, TokenUsage, TokenUsageSource,
};
use ah_rest_server::cache_warmth::ManualWarmthClock;
use ah_rest_server::models::SessionStore as _;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use common::rest_harness::RestHarness;
use common::test_controller::TestTaskController;
use futures::StreamExt;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::sync::mpsc;

/// How long any one wait on the server may take before the test fails.
const WAIT: Duration = Duration::from_secs(20);

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-cache-warmth-rest-{name}-{}.log",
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

/// One SSE frame: its event type (`session` or `cache_warmth`) and data.
#[derive(Debug, Clone)]
struct Frame {
    event: String,
    data: Value,
}

/// Open `GET /sessions/{id}/events` and forward every frame with a JSON
/// payload, with its event type.
async fn subscribe(
    http: &Client,
    rest_url: &str,
    session_id: &str,
) -> mpsc::UnboundedReceiver<Frame> {
    let response = http
        .get(format!("{rest_url}/api/v1/sessions/{session_id}/events"))
        .send()
        .await
        .expect("open SSE");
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
                let mut data = None;
                for line in String::from_utf8_lossy(&frame).lines() {
                    if let Some(name) = line.strip_prefix("event:") {
                        event = name.trim().to_string();
                    } else if let Some(payload) = line.strip_prefix("data:") {
                        data = serde_json::from_str::<Value>(payload.trim()).ok();
                    }
                }
                if let Some(data) = data {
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

/// Read frames until the next `cache_warmth` one.
async fn next_warmth(sse: &mut mpsc::UnboundedReceiver<Frame>, log: &mut TestLog) -> Value {
    loop {
        let frame = next_frame(sse, log).await;
        if frame.event == "cache_warmth" {
            return frame.data;
        }
    }
}

/// Every object key in `value`, recursively, lower-cased.
fn keys(value: &Value, into: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                into.push(key.to_ascii_lowercase());
                keys(child, into);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys(item, into)),
        _ => {}
    }
}

/// Fail when `value` has a stake, cost or price field anywhere.
fn assert_no_stake(what: &str, value: &Value) {
    let mut found = Vec::new();
    keys(value, &mut found);
    let money: Vec<&String> = found
        .iter()
        .filter(|key| {
            key.contains("stake")
                || key.contains("cost")
                || key.contains("price")
                || key.contains("usd")
                || key.contains("equivalent")
                || key.contains("prefill")
        })
        .collect();
    assert!(money.is_empty(), "{what} carries {money:?}: {value}");
}

/// A captured, session-tied Claude API request at `at` that wrote a
/// 150,000-token prefix with the API's 5-minute default.
fn captured_request(at: DateTime<Utc>) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-sonnet-4-5".to_vec(),
        message_count: 3,
        response_summary: b"done".to_vec(),
        has_tool_calls: false,
        usage: Some(Arc::new(TokenUsage {
            source: TokenUsageSource::ProxyResponse,
            input_tokens: Some(20),
            output_tokens: Some(400),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(150_000),
            ..TokenUsage::default()
        })),
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: u64::try_from(at.timestamp_millis()).expect("positive time"),
        capture: Some(Arc::new(SessionLlmRequestCapture {
            session_id: None,
            task_id: None,
            provider_host: Some(b"api.anthropic.com".to_vec()),
            cache_observation: None,
            exchange_id: None,
        })),
    })
}

/// Session list and detail JSON, and the `cache_warmth` SSE payload, carry no
/// stake or cost field, while the server's own estimate of the same session
/// has a stake (so the absence is the conversion's, not a missing estimate).
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#stake
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_rest_session_json_has_no_stake() {
    let mut log = TestLog::new("no-stake");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let anchor = DateTime::from_timestamp(Utc::now().timestamp(), 0).expect("now");
    let clock = Arc::new(ManualWarmthClock::new(anchor));
    harness.cache_warmth.use_clock(clock.clone());

    // An OpenCode session on the Claude API: a priced, token-billed surface.
    let mut request = RestHarness::sample_task_request();
    request.agents[0].agent.software = ah_domain_types::AgentSoftware::Opencode;
    request.agents[0].model = "claude-sonnet-4-5".to_string();
    let session_id = harness
        .session_store
        .create_session(&request)
        .await
        .expect("create session")
        .into_iter()
        .next()
        .expect("one session");
    log.record(format!("server {} session {session_id}", harness.rest_url));

    let http = Client::new();
    let mut sse = subscribe(&http, &harness.rest_url, &session_id).await;
    // The history replay proves the live subscription exists.
    let first = next_frame(&mut sse, &mut log).await;
    assert_eq!(first.event, "session", "vacuity: history replay arrived");

    harness
        .session_store
        .add_session_event(&session_id, captured_request(anchor))
        .await
        .expect("store the captured request");
    let warm = next_warmth(&mut sse, &mut log).await;
    assert_eq!(warm["sessionId"], session_id.as_str());
    assert_eq!(warm["cacheWarmth"]["state"], "warm");
    assert_eq!(warm["cacheWarmth"]["surface"], "claude-api");
    assert_eq!(warm["cacheWarmth"]["prefixTokens"], 150_020);
    assert_no_stake("the warm cache_warmth SSE payload", &warm);

    // Vacuity guard: the server's estimate of this session has a stake.
    let internal = harness.cache_warmth.estimate(&session_id).expect("an internal estimate");
    assert!(
        matches!(internal.stake, Some(ah_llm_cost::Stake::TokenEquivalents(tokens)) if tokens > 0),
        "the internal estimate has a stake: {internal:?}"
    );

    let get = |path: String| {
        let http = http.clone();
        async move {
            let response = http.get(path).send().await.expect("GET");
            assert_eq!(response.status(), StatusCode::OK);
            response.json::<Value>().await.expect("JSON")
        }
    };
    let detail = get(format!("{}/api/v1/sessions/{session_id}", harness.rest_url)).await;
    log.record(format!("detail: {detail}"));
    assert_eq!(
        detail["cacheWarmth"]["state"], "warm",
        "detail carries cacheWarmth"
    );
    assert_no_stake("the session detail", &detail);
    let list = get(format!("{}/api/v1/sessions", harness.rest_url)).await;
    log.record(format!("list: {list}"));
    let listed = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == session_id.as_str())
        .cloned()
        .expect("the session is listed");
    assert_eq!(
        listed["cacheWarmth"], detail["cacheWarmth"],
        "list and detail agree"
    );
    assert_no_stake("the session list", &list);

    // The timed transition's payload is as free of it.
    clock.set(anchor + ChronoDuration::seconds(301));
    let cold = next_warmth(&mut sse, &mut log).await;
    assert_eq!(cold["cacheWarmth"]["state"], "cold");
    assert_no_stake("the cold cache_warmth SSE payload", &cold);
}
