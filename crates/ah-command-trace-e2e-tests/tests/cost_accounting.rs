// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cost and cache accounting, end to end (Enabled Practices EP14;
//! `specs/LLM-Request-Capture.md` § "Planned Changes: Cost and Cache
//! Accounting").
//!
//! Every test drives the production capture path with real processes:
//!
//! ```text
//! https_origin_client (provider-shaped requests, process-scoped CA trust)
//!   -> command-trace connect redirection
//!   -> llm-api-proxy raw-tls-mitm-launch (TLS MITM, usage normaliser,
//!      cache observation, attribution)
//!   -> llm-api-proxy test-server (the scenario LLM mock)
//!   -> notification socket -> ah agent record -> AHR file
//!   -> ah_analytics aggregation and `ah session cost`
//! ```
//!
//! ## Mocks and synthetic inputs, justified
//!
//! - **The LLM is the scenario mock** (`llm-api-proxy test-server`). Its
//!   `usage` directive scripts each turn's input, output, cache reads and
//!   cache writes by lifetime tier in every provider format; that is the
//!   whole point of these tests, and live providers are neither free nor
//!   deterministic. The opt-in `live_cost_predicted_hit_billed_as_hit` (in
//!   `ah-llm-cost`) covers the real providers.
//! - **The client is `https_origin_client`, not an agent CLI.** The tests need
//!   exact control of request bodies — streaming flags, `cache_control`
//!   breakpoints and their TTLs, one prompt growing past Anthropic's lookback
//!   window — which no agent CLI exposes. Everything after the client is the
//!   production path.
//! - **One timestamp is synthesized**, in
//!   `e2e_cost_cache_miss_classification`: the expired-lifetime case shifts a
//!   recorded request an hour later, past the lifetimes its breakpoints asked
//!   for (5 minutes and 1 hour), because a test cannot wait that long. The
//!   request, its cache observation and its usage are the recorded ones.

#![cfg(unix)]

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::{Command as StdCommand, Output, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use ah_analytics::processor::{MetricProcessor, SessionContext};
use ah_analytics::store::{AnalyticsStore, Metric, Scope};
use ah_llm_cost::{CacheOutcome, MissReason, PriceTable};
use ah_recorder::{AhrEvent, replay_ahr_file};
use ah_rest_api_contract::types::{SessionEvent, SessionLlmRequestEvent};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{net::TcpListener, process::Command, time::timeout};

const RECORD_TIMEOUT: Duration = Duration::from_secs(180);
static NEXT_TEST_LOG_ID: AtomicU64 = AtomicU64::new(0);

/// The scripted turn every request is answered with. `inputTokens` is the
/// UNCACHED input; the mock folds reads and writes into each dialect's own
/// convention (`specs/Scenario-Format.md` § "Token usage").
const CACHED_TURN: &str = r#"
name: ep14_cached_turn
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Reuse the cached repository summary"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Mostly cached."
      - usage:
          inputTokens: 1000
          outputTokens: 2000
          cacheReadTokens: 100000
          cacheWrite5mTokens: 20000
          cacheWrite1hTokens: 10000
"#;

/// A turn that reads nothing from the cache and writes its prefix: every
/// request answered with it is a cache MISS, whose reason the classifier
/// must explain.
const MISSING_TURN: &str = r#"
name: ep14_missing_turn
timeline:
  - userInputs:
      - relativeTime: 0
        input: "Reuse the cached repository summary"
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: "Written, not read."
      - usage:
          inputTokens: 50
          outputTokens: 5
          cacheWrite5mTokens: 4000
"#;

const PROMPT: &str = "Reuse the cached repository summary";

struct TestLog {
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/cost-accounting");
        std::fs::create_dir_all(&dir).expect("create cost accounting log dir");
        let id = NEXT_TEST_LOG_ID.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{test_name}-{}-{id}.log", std::process::id()));
        std::fs::write(&path, format!("test={test_name}\n")).expect("create test log");
        Self { path }
    }

    fn append(&self, text: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open test log");
        file.write_all(text.as_bytes()).expect("append test log");
        file.write_all(b"\n").expect("append test log");
    }

    fn output(&self, label: &str, output: &Output) {
        self.append(&format!(
            "--- {label} status={} ---\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// The scenario mock, running as its own process for one test.
struct ScenarioMock {
    child: std::process::Child,
    port: u16,
}

impl Drop for ScenarioMock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start_scenario_mock(dir: &Path, scenario: &str, log: &TestLog) -> ScenarioMock {
    let scenario_path = dir.join("scenario.yaml");
    std::fs::write(&scenario_path, scenario).expect("write scenario");
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("probe port");
        probe.local_addr().expect("probe addr").port()
    };
    let mock_log = std::fs::File::create(dir.join("scenario-mock.log")).expect("mock log");
    let child = StdCommand::new(llm_api_proxy_path())
        .arg("test-server")
        .arg("--port")
        .arg(port.to_string())
        .arg("--scenario-file")
        .arg(&scenario_path)
        .stdout(Stdio::null())
        .stderr(mock_log)
        .spawn()
        .expect("spawn scenario mock");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "scenario mock did not listen on {port}; {}",
            log.hint()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    log.append(&format!("scenario mock on port {port}"));
    ScenarioMock { child, port }
}

/// One provider-shaped request of a capture run.
fn scripted(path: &str, api_key: &str, body: Value) -> Value {
    json!({
        "path": path,
        "headers": {
            "authorization": format!("Bearer {api_key}"),
            "x-api-key": api_key,
            "x-goog-api-key": api_key,
        },
        "body": body,
    })
}

/// What a capture run attributes its requests to.
struct Attribution<'a> {
    session_id: &'a str,
    task_id: &'a str,
    credential_account: Option<&'a str>,
}

/// Run one capture: `requests` through the MITM to the scenario mock, recorded
/// by `ah agent record`. Returns the AHR path.
async fn capture(
    temp: &TempDir,
    name: &str,
    origin_host: &str,
    mock: &ScenarioMock,
    requests: &[Value],
    attribution: &Attribution<'_>,
    log: &TestLog,
) -> PathBuf {
    let dir = temp.path().join(name);
    std::fs::create_dir_all(&dir).expect("capture dir");
    let requests_file = dir.join("requests.json");
    std::fs::write(
        &requests_file,
        serde_json::to_vec(requests).expect("requests json"),
    )
    .expect("write requests");
    let ahr_path = dir.join(format!("{name}.ahr"));
    let socket_path = dir.join("notify.sock");
    // The address the client connects to; the shim redirects it to the MITM.
    let origin = TcpListener::bind("127.0.0.1:0").await.expect("origin sentinel");
    let origin_addr = origin.local_addr().expect("origin addr");
    let route = format!(
        "{origin_host}=https://127.0.0.1:9,backend=http://127.0.0.1:{}",
        mock.port
    );

    let mut cmd = Command::new(ah_path());
    cmd.arg("agent")
        .arg("record")
        .arg("--headless")
        .arg("--out-file")
        .arg(&ahr_path)
        .arg("--notification-socket")
        .arg(&socket_path)
        .arg("--env")
        .arg("AH_HTTPS_ORIGIN_CLIENT_INITIAL_DELAY_MS=1000")
        .arg("--env")
        .arg(format!(
            "AH_HTTPS_ORIGIN_CLIENT_REQUESTS_FILE={}",
            requests_file.display()
        ))
        .arg("--session-id")
        .arg(attribution.session_id)
        .arg("--cols")
        .arg("120")
        .arg("--rows")
        .arg("40")
        .arg("--")
        .arg(llm_api_proxy_path())
        .arg("raw-tls-mitm-launch")
        .arg("--origin")
        .arg(origin_addr.to_string())
        .arg("--out-dir")
        .arg(dir.join("mitm"))
        .arg("--route")
        .arg(route)
        .arg("--notification-socket")
        .arg(&socket_path)
        .arg("--shim")
        .arg(ah_command_trace_e2e_tests::find_shim_path())
        .arg("--inject-curl-ca")
        .arg("--ah-session-id")
        .arg(attribution.session_id)
        .arg("--ah-task-id")
        .arg(attribution.task_id);
    if let Some(account) = attribution.credential_account {
        cmd.arg("--credential-account").arg(account);
    }
    cmd.arg("--")
        .arg(https_origin_client_path())
        .arg(origin_addr.to_string())
        .arg(origin_host)
        .arg("-")
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .env("_AH_TEST_HOME", dir.join("home"))
        .env("AH_HOME", dir.join("ah-home"))
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_TASK_ID")
        .env_remove("AH_CREDENTIAL_ACCOUNT");
    let output = timeout(RECORD_TIMEOUT, cmd.output())
        .await
        .unwrap_or_else(|_| panic!("capture {name} timed out; {}", log.hint()))
        .unwrap_or_else(|error| panic!("run capture {name}: {error}"));
    log.output(&format!("capture {name}"), &output);
    if let Ok(mock_log) = std::fs::read_to_string(temp.path().join("scenario-mock.log")) {
        log.append(&format!("--- scenario mock log ---\n{mock_log}"));
    }
    assert!(
        output.status.success(),
        "capture {name} failed; {}",
        log.hint()
    );
    drop(origin);
    ahr_path
}

fn session_events(path: &Path) -> Vec<SessionEvent> {
    replay_ahr_file(path)
        .unwrap_or_else(|error| panic!("replay AHR {}: {error}", path.display()))
        .events
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::AgentEvent { payload, .. } => serde_json::from_slice(&payload).ok(),
            _ => None,
        })
        .collect()
}

fn llm_requests(events: &[SessionEvent]) -> Vec<&SessionLlmRequestEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LlmRequest(request) => Some(request),
            _ => None,
        })
        .collect()
}

/// Run `ah session cost --json` on a recording.
fn cost_report(ahr: &Path, extra: &[&str], log: &TestLog) -> Value {
    let output = StdCommand::new(ah_path())
        .arg("--json")
        .arg("session")
        .arg("cost")
        .arg(ahr)
        .args(extra)
        .env("AH_HOME", ahr.parent().expect("dir").join("ah-home"))
        .output()
        .expect("run ah session cost");
    log.output("ah session cost", &output);
    assert!(
        output.status.success(),
        "ah session cost failed; {}",
        log.hint()
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("cost report is not JSON ({error}); {}", log.hint()))
}

fn anthropic_body(
    model: &str,
    stream: bool,
    system: &str,
    extra_blocks: usize,
    system_breakpoint: bool,
) -> Value {
    let mut content = vec![json!({"type": "text", "text": PROMPT})];
    for index in 0..extra_blocks {
        content.push(json!({"type": "text", "text": format!("note {index}")}));
    }
    if let Some(last) = content.last_mut() {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    let mut system_block = json!({"type": "text", "text": system});
    if system_breakpoint {
        system_block["cache_control"] = json!({"type": "ephemeral", "ttl": "1h"});
    }
    json!({
        "model": model,
        "max_tokens": 1024,
        "stream": stream,
        "system": [system_block],
        "messages": [{"role": "user", "content": content}],
    })
}

fn chat_body(model: &str, stream: bool) -> Value {
    let mut body = json!({
        "model": model,
        "stream": stream,
        "prompt_cache_key": "ep14-chat",
        "messages": [
            {"role": "system", "content": "You are terse."},
            {"role": "user", "content": PROMPT},
        ],
    });
    if stream {
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

fn responses_body(model: &str, stream: bool) -> Value {
    json!({
        "model": model,
        "stream": stream,
        "instructions": "You are terse.",
        "prompt_cache_key": "ep14-responses",
        "prompt_cache_options": {"ttl": "30m"},
        "input": [{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": PROMPT}],
        }],
    })
}

fn gemini_body() -> Value {
    json!({
        "systemInstruction": {"parts": [{"text": "You are terse."}]},
        "contents": [{"role": "user", "parts": [{"text": PROMPT}]}],
    })
}

/// EP14: the scenario mock returns Anthropic, OpenAI Chat, OpenAI Responses
/// and Gemini usage, streaming and not; every cache field reaches the typed
/// usage of the recorded `LlmRequest` and the per-session aggregation by
/// lifetime tier, and every request is attributed to its session and task.
#[tokio::test]
async fn e2e_cost_usage_fields_per_provider_format() {
    let log = TestLog::new("e2e_cost_usage_fields_per_provider_format");
    let temp = tempfile::tempdir().expect("tempdir");
    let mock = start_scenario_mock(temp.path(), CACHED_TURN, &log).await;
    let attribution = Attribution {
        session_id: "ep14-usage-session",
        task_id: "ep14-usage-task",
        credential_account: None,
    };

    let anthropic = capture(
        &temp,
        "anthropic",
        "api.anthropic.com",
        &mock,
        &[
            scripted(
                "/v1/messages",
                "k-anth-json",
                anthropic_body("claude-opus-5-5", false, "sys", 0, true),
            ),
            scripted(
                "/v1/messages",
                "k-anth-sse",
                anthropic_body("claude-opus-5-5", true, "sys", 0, true),
            ),
        ],
        &attribution,
        &log,
    )
    .await;
    let openai = capture(
        &temp,
        "openai",
        "api.openai.com",
        &mock,
        &[
            scripted(
                "/v1/chat/completions",
                "k-chat-json",
                chat_body("gpt-5.6-sol", false),
            ),
            scripted(
                "/v1/chat/completions",
                "k-chat-sse",
                chat_body("gpt-5.6-sol", true),
            ),
            scripted(
                "/v1/responses",
                "k-resp-json",
                responses_body("gpt-5.6-sol", false),
            ),
            scripted(
                "/v1/responses",
                "k-resp-sse",
                responses_body("gpt-5.6-sol", true),
            ),
        ],
        &attribution,
        &log,
    )
    .await;
    let gemini = capture(
        &temp,
        "gemini",
        "generativelanguage.googleapis.com",
        &mock,
        &[
            scripted(
                "/v1beta/models/gemini-2.5-flash:generateContent",
                "k-gem-json",
                gemini_body(),
            ),
            scripted(
                "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
                "k-gem-sse",
                gemini_body(),
            ),
        ],
        &attribution,
        &log,
    )
    .await;

    let mut all_events = Vec::new();
    for (ahr, expected) in [(&anthropic, 2usize), (&openai, 4), (&gemini, 2)] {
        let events = session_events(ahr);
        let requests = llm_requests(&events);
        log.append(&format!("{}: {requests:#?}", ahr.display()));
        assert_eq!(
            requests.len(),
            expected,
            "{}; {}",
            ahr.display(),
            log.hint()
        );
        for request in &requests {
            // Attribution: the AH session and task, the provider host apart.
            let request = request
                .capture
                .as_deref()
                .unwrap_or_else(|| panic!("unattributed; {}", log.hint()));
            assert_eq!(
                request.session_id.as_deref(),
                Some(&b"ep14-usage-session"[..]),
                "{}",
                log.hint()
            );
            assert_eq!(
                request.task_id.as_deref(),
                Some(&b"ep14-usage-task"[..]),
                "{}",
                log.hint()
            );
            assert!(request.provider_host.is_some(), "{}", log.hint());
            assert!(
                request.cache_observation.is_some(),
                "the request's cache directives and prefix fingerprints are recorded; {}",
                log.hint()
            );
        }
        all_events.extend(events);
    }

    let requests = llm_requests(&all_events);
    // Typed storage, in each provider's own convention.
    for request in &requests {
        let usage = request.usage.as_ref().expect("usage");
        let host = String::from_utf8_lossy(
            request
                .capture
                .as_deref()
                .and_then(|capture| capture.provider_host.as_deref())
                .unwrap_or_default(),
        )
        .to_string();
        let context = format!("{host} {usage:?}; {}", log.hint());
        assert_eq!(usage.output_tokens, Some(2000), "{context}");
        match host.as_str() {
            "api.anthropic.com" => {
                assert_eq!(usage.input_tokens, Some(1000), "{context}");
                assert_eq!(usage.cache_read_input_tokens, Some(100_000), "{context}");
                assert_eq!(usage.cache_creation_input_tokens, Some(30_000), "{context}");
                assert_eq!(
                    usage.cache_creation_ephemeral_5m_input_tokens,
                    Some(20_000),
                    "{context}"
                );
                assert_eq!(
                    usage.cache_creation_ephemeral_1h_input_tokens,
                    Some(10_000),
                    "{context}"
                );
            }
            "api.openai.com" => {
                assert_eq!(usage.input_tokens, Some(131_000), "{context}");
                assert_eq!(usage.input_cached_tokens, Some(100_000), "{context}");
                assert_eq!(usage.cache_write_tokens, Some(30_000), "{context}");
            }
            "generativelanguage.googleapis.com" => {
                assert_eq!(usage.input_tokens, Some(131_000), "{context}");
                assert_eq!(usage.cached_content_tokens, Some(100_000), "{context}");
            }
            other => panic!("unexpected provider host {other}; {}", log.hint()),
        }
    }

    // Aggregation: the analytics processor sums cache reads and writes by
    // lifetime tier per session.
    let processor = MetricProcessor::with_default_generic_derivations();
    let mut store = AnalyticsStore::new();
    processor.process(
        &SessionContext::new("ep14-usage-session"),
        &all_events,
        &mut store,
    );
    let scope = Scope::Session("ep14-usage-session".to_string());
    let counter = |bucket: &str| store.counter(&scope, &Metric::Tokens, bucket);
    assert_eq!(counter("cache_read"), 8 * 100_000, "{}", log.hint());
    assert_eq!(counter("cache_write_5m"), 2 * 20_000, "{}", log.hint());
    assert_eq!(counter("cache_write_1h"), 2 * 10_000, "{}", log.hint());
    // OpenAI reports one write count; Gemini reports none.
    assert_eq!(counter("cache_write_default"), 4 * 30_000, "{}", log.hint());
}

/// EP14: a prefix change, an expired lifetime and a lookback overflow are each
/// classified as a miss with the reason.
#[tokio::test]
async fn e2e_cost_cache_miss_classification() {
    let log = TestLog::new("e2e_cost_cache_miss_classification");
    let temp = tempfile::tempdir().expect("tempdir");
    let mock = start_scenario_mock(temp.path(), MISSING_TURN, &log).await;
    let model = "claude-opus-5-5";
    let ahr = capture(
        &temp,
        "misses",
        "api.anthropic.com",
        &mock,
        &[
            // 1: the first write — a cold start, not an avoidable miss.
            scripted(
                "/v1/messages",
                "k-1",
                anthropic_body(model, false, "system A", 0, true),
            ),
            // 2: the system prompt changed — the prefix diverges at block 0.
            scripted(
                "/v1/messages",
                "k-2",
                anthropic_body(model, false, "system B", 0, true),
            ),
            // 3: request 1's prefix, grown by 25 blocks with the only
            //    breakpoint at the end: request 1's entry is alive but 25
            //    blocks back, past Anthropic's 20-block lookback.
            scripted(
                "/v1/messages",
                "k-3",
                anthropic_body(model, false, "system A", 25, false),
            ),
            // 4: request 1 again, verbatim. Recorded within seconds, its
            //    prefix is live; shifted an hour later, both of its
            //    breakpoints have expired (checked below).
            scripted(
                "/v1/messages",
                "k-4",
                anthropic_body(model, false, "system A", 0, true),
            ),
        ],
        &Attribution {
            session_id: "ep14-miss-session",
            task_id: "ep14-miss-task",
            credential_account: None,
        },
        &log,
    )
    .await;

    // The report, through the CLI, on the recording as captured.
    let report = cost_report(&ahr, &[], &log);
    let requests = report["requests"].as_array().expect("requests");
    assert_eq!(requests.len(), 4, "{report}");
    let outcome =
        |index: usize| requests[index]["cache"]["outcome"].as_str().unwrap_or_default().to_string();
    let reason = |index: usize| requests[index]["cache"]["missReason"].clone();
    for index in 0..4 {
        assert_eq!(
            outcome(index),
            "miss",
            "every request wrote and read nothing: {report}"
        );
    }
    assert_eq!(reason(0)["reason"], "cold_start", "{report}");
    assert_eq!(requests[0]["cache"]["shouldHaveBeenHit"], false, "{report}");
    assert_eq!(reason(1)["reason"], "prefix_changed", "{report}");
    assert_eq!(reason(1)["divergedAtBlock"], 0, "{report}");
    assert_eq!(reason(2)["reason"], "lookback_overflow", "{report}");
    assert_eq!(reason(2)["distanceBlocks"], 25, "{report}");
    // Within the lifetime, a repeat of request 1 was predicted to hit; the
    // mock billed a miss, which is what an unexplained miss is.
    assert_eq!(reason(3)["reason"], "unexplained", "{report}");
    assert_eq!(requests[3]["cache"]["predictedHit"], true, "{report}");
    let avoidable = report["missesThatShouldHaveBeenHits"].as_array().expect("avoidable");
    assert_eq!(
        avoidable
            .iter()
            .map(|miss| miss["index"].as_u64().unwrap_or(0))
            .collect::<Vec<_>>(),
        vec![2, 3, 4],
        "{report}"
    );
    // The recorded directives explain the lifetimes: request 1 asked for a
    // 1-hour system breakpoint and a default (5-minute) message breakpoint.
    let directives = &requests[0]["cacheDirectives"]["breakpoints"];
    assert_eq!(directives[0]["ttl"], "1h", "{report}");
    assert!(directives[1].get("ttl").is_none(), "{report}");
    // Predicted expiry of each written prefix is exposed.
    assert!(
        report["prefixes"]
            .as_array()
            .is_some_and(|prefixes| prefixes.iter().all(|p| p["predictedExpiry"].is_string())),
        "{report}"
    );

    // The expired-lifetime case: the same recorded request 4, made an hour
    // and a second later instead of seconds later. Both of request 1's entries
    // have lapsed by then — the 5-minute message breakpoint and the 1-hour
    // system one (a shift of only five minutes would leave the 1-hour system
    // prefix alive, and a hit on it would rightly be predicted).
    let mut events = session_events(&ahr);
    let mut index = 0;
    for event in &mut events {
        if let SessionEvent::LlmRequest(request) = event {
            index += 1;
            if index == 4 {
                request.timestamp += 3600 + 1;
            }
        }
    }
    let table = PriceTable::builtin().expect("table");
    let shifted = ah_analytics::session_cost_report(&events, &table, &BTreeMap::new());
    let class = &shifted.requests[3].cache;
    log.append(&format!("shifted: {class:?}"));
    assert_eq!(class.outcome, CacheOutcome::Miss, "{}", log.hint());
    match &class.miss_reason {
        // The longest matching prefix (the 5-minute message breakpoint) is the
        // one named; it has been idle for over an hour.
        Some(MissReason::Expired {
            idle_secs,
            lifetime_secs,
        }) => {
            assert_eq!(*lifetime_secs, 300, "{}", log.hint());
            assert!(*idle_secs > 3600, "{}", log.hint());
        }
        other => panic!(
            "expected an expired-lifetime miss, got {other:?}; {}",
            log.hint()
        ),
    }
}

/// EP14: a versioned price table yields the expected cost for cache writes by
/// tier and for cache reads, per request and for the session.
#[tokio::test]
async fn e2e_cost_price_table_report() {
    let log = TestLog::new("e2e_cost_price_table_report");
    let temp = tempfile::tempdir().expect("tempdir");
    let mock = start_scenario_mock(temp.path(), CACHED_TURN, &log).await;
    let ahr = capture(
        &temp,
        "priced",
        "api.anthropic.com",
        &mock,
        &[
            scripted(
                "/v1/messages",
                "k-p1",
                anthropic_body("claude-opus-5-5", false, "sys", 0, true),
            ),
            scripted(
                "/v1/messages",
                "k-p2",
                anthropic_body("claude-opus-5-5", true, "sys", 0, true),
            ),
            // An agent alias the table deliberately does not price.
            scripted(
                "/v1/messages",
                "k-p3",
                anthropic_body("sonnet", false, "sys", 0, true),
            ),
        ],
        &Attribution {
            session_id: "ep14-price-session",
            task_id: "ep14-price-task",
            credential_account: None,
        },
        &log,
    )
    .await;

    // The built-in table: Claude Opus 5.5 at $4 input, $20 output, 5m writes
    // 1.25x ($5), 1h writes 2x ($8), reads 0.05x ($0.20) per million.
    let report = cost_report(&ahr, &[], &log);
    let table = PriceTable::builtin().expect("table");
    assert_eq!(report["priceTableVersion"], table.version, "{report}");
    let per_request =
        (1_000.0 * 4.0 + 100_000.0 * 0.20 + 20_000.0 * 5.0 + 10_000.0 * 8.0 + 2_000.0 * 20.0) / 1e6;
    let requests = report["requests"].as_array().expect("requests");
    for request in &requests[..2] {
        let cost = &request["cost"];
        let near = |value: &Value, expected: f64| {
            (value.as_f64().unwrap_or(f64::NAN) - expected).abs() < 1e-9
        };
        assert!(
            near(&cost["cacheWrite5m"], 20_000.0 * 5.0 / 1e6),
            "{report}"
        );
        assert!(
            near(&cost["cacheWrite1h"], 10_000.0 * 8.0 / 1e6),
            "{report}"
        );
        assert!(near(&cost["cacheRead"], 100_000.0 * 0.20 / 1e6), "{report}");
        assert!(near(&request["costUsd"], per_request), "{report}");
        assert_eq!(request["pricedAs"], "anthropic/claude-opus-5-5", "{report}");
    }
    // The unpriced request has no cost — not a zero one — and is counted.
    assert!(requests[2].get("costUsd").is_none(), "{report}");
    assert_eq!(report["unpricedRequests"], 1, "{report}");
    assert!(
        (report["costUsd"].as_f64().expect("cost") - 2.0 * per_request).abs() < 1e-9,
        "{report}"
    );
    let hit_rate = report["cacheHitRate"].as_f64().expect("hit rate");
    assert!((hit_rate - 100_000.0 / 131_000.0).abs() < 1e-9, "{report}");

    // A different VERSION of the table prices the same recording differently,
    // and the report names the version it used.
    let custom = temp.path().join("custom-prices.toml");
    std::fs::write(
        &custom,
        r#"schema_version = 1
version = "test-2026-10-12.custom"
currency = "USD"
unit = "per_million_tokens"
[[provider]]
id = "anthropic"
source = "test fixture"
retrieved = "2026-10-12"
verified = "table"
cache_read_multiplier = 0.5
cache_write_multipliers = { "5m" = 3.0, "1h" = 4.0 }
[[provider.model]]
id = "claude-opus-5-5"
input = 10.0
output = 100.0
"#,
    )
    .expect("write custom table");
    let custom_report = cost_report(
        &ahr,
        &["--price-table", custom.to_str().expect("utf8")],
        &log,
    );
    assert_eq!(
        custom_report["priceTableVersion"], "test-2026-10-12.custom",
        "{custom_report}"
    );
    let custom_request =
        (1_000.0 * 10.0 + 100_000.0 * 5.0 + 20_000.0 * 30.0 + 10_000.0 * 40.0 + 2_000.0 * 100.0)
            / 1e6;
    let first = custom_report["requests"][0]["costUsd"].as_f64().expect("cost");
    assert!((first - custom_request).abs() < 1e-9, "{custom_report}");
}

/// EP14: subscription-credential traffic through the proxy is reported with
/// its API-equivalent cost and the plan quota recorded for the account; an
/// account without usage telemetry reports the quota as unknown.
#[tokio::test]
async fn e2e_cost_subscription_api_equivalent_and_quota() {
    let log = TestLog::new("e2e_cost_subscription_api_equivalent_and_quota");
    let temp = tempfile::tempdir().expect("tempdir");
    let mock = start_scenario_mock(temp.path(), CACHED_TURN, &log).await;

    // The credentials registry: one Max-plan account whose plan usage
    // recorded 60% of its 5-hour window used, one with no usage. The usage
    // lives in the daemon database's account limits store (Account Limits
    // Dashboard AL9).
    let mut max_plan = ah_credentials::types::Account::new(
        "max-plan".to_string(),
        ah_credentials::types::AgentSoftware::Claude,
    );
    max_plan.telemetry.plan_tier = Some("max".to_string());
    let max_plan_usage = ah_credentials::types::RateLimitInfo {
        requests_used: Some(120),
        requests_limit: Some(200),
        requests_remaining: Some(80),
        usage_percent: Some(60),
        window_seconds: Some(5 * 3600),
        observed_at: chrono::Utc::now(),
        ..Default::default()
    };
    let limits_db = temp.path().join("daemon.sqlite");
    {
        let database = ah_local_db::Database::open_sqlite_path(
            &limits_db,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("daemon database");
        let observation = ah_credentials::account_limits::rate_limit_observation(
            &max_plan,
            ah_credentials::account_limits::WindowKind::Rolling5h,
            "",
            &max_plan_usage,
            ah_credentials::account_limits::LimitSource::BrowserPage,
            "dev-ep14-fixture",
        );
        ah_local_db::AccountLimitStore::new(database.pool())
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &observation,
                None,
                chrono::Utc::now().timestamp_millis(),
            )
            .await
            .expect("record the plan usage");
        database.close().await;
    }
    let pro_plan = ah_credentials::types::Account::new(
        "pro-plan".to_string(),
        ah_credentials::types::AgentSoftware::Claude,
    );
    let registry = ah_credentials::types::AccountRegistry {
        accounts: vec![max_plan, pro_plan],
    };
    let credentials_dir = temp.path().join("credentials");
    std::fs::create_dir_all(&credentials_dir).expect("credentials dir");
    let accounts_file = credentials_dir.join("accounts.toml");
    std::fs::write(
        &accounts_file,
        toml::to_string_pretty(&registry).expect("registry toml"),
    )
    .expect("write registry");

    let mut reports = Vec::new();
    for account in ["max-plan", "pro-plan"] {
        let ahr = capture(
            &temp,
            account,
            "api.anthropic.com",
            &mock,
            &[
                scripted(
                    "/v1/messages",
                    &format!("{account}-1"),
                    anthropic_body("claude-opus-5-5", false, "sys", 0, true),
                ),
                scripted(
                    "/v1/messages",
                    &format!("{account}-2"),
                    anthropic_body("claude-opus-5-5", true, "sys", 0, true),
                ),
            ],
            &Attribution {
                session_id: &format!("ep14-{account}-session"),
                task_id: "ep14-subscription-task",
                credential_account: Some(account),
            },
            &log,
        )
        .await;
        let events = session_events(&ahr);
        for request in llm_requests(&events) {
            assert_eq!(
                request.serving_credential_account.as_deref(),
                Some(account.as_bytes()),
                "the capture attributes each request to the account; {}",
                log.hint()
            );
        }
        reports.push(cost_report(
            &ahr,
            &[
                "--accounts-file",
                accounts_file.to_str().expect("utf8"),
                "--limits-db",
                limits_db.to_str().expect("utf8"),
            ],
            &log,
        ));
    }

    let per_request =
        (1_000.0 * 4.0 + 100_000.0 * 0.20 + 20_000.0 * 5.0 + 10_000.0 * 8.0 + 2_000.0 * 20.0) / 1e6;
    for (report, account) in reports.iter().zip(["max-plan", "pro-plan"]) {
        let accounts = report["accounts"].as_array().expect("accounts");
        assert_eq!(accounts.len(), 1, "{report}");
        let line = &accounts[0];
        assert_eq!(line["account"], account, "{report}");
        assert_eq!(line["requests"], 2, "{report}");
        let cost = line["apiEquivalentCostUsd"].as_f64().expect("cost");
        assert!((cost - 2.0 * per_request).abs() < 1e-9, "{report}");
    }
    let max_quota = &reports[0]["accounts"][0]["quota"];
    assert_eq!(max_quota["status"], "reported", "{}", reports[0]);
    assert_eq!(max_quota["quota"]["usedPercent"], 60, "{}", reports[0]);
    assert_eq!(max_quota["quota"]["used"], 120, "{}", reports[0]);
    assert_eq!(max_quota["quota"]["limit"], 200, "{}", reports[0]);
    let pro_quota = &reports[1]["accounts"][0]["quota"];
    assert_eq!(pro_quota["status"], "unknown", "{}", reports[1]);
    assert!(
        pro_quota.get("quota").is_none(),
        "an unknown quota is stated, never estimated: {}",
        reports[1]
    );
}

fn ah_path() -> PathBuf {
    workspace_binary_path("ah", "ah-cli")
}

fn llm_api_proxy_path() -> PathBuf {
    workspace_binary_path("llm-api-proxy", "llm-api-proxy")
}

fn https_origin_client_path() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_https_origin_client") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current test executable");
    let profile_dir = exe.parent().and_then(Path::parent).expect("profile directory");
    profile_dir.join("https_origin_client")
}

fn workspace_binary_path(bin: &str, package: &str) -> PathBuf {
    if let Some(path) = std::env::var_os(format!("CARGO_BIN_EXE_{bin}")) {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current test executable");
    let profile_dir = exe.parent().and_then(Path::parent).expect("profile directory");
    let path = profile_dir.join(bin);
    if path.is_file() {
        return path;
    }
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let status = StdCommand::new(cargo)
        .args(["build", "-p", package, "--bin", bin])
        .status()
        .unwrap_or_else(|error| panic!("invoke cargo build for {bin}: {error}"));
    assert!(status.success(), "failed to build {bin}");
    path
}
