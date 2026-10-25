// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The REST server's prompt-cache warmth estimate of a real agent session
//! (`specs/Inbox-Prioritization.md` § "Where it lives", § "Sources, in order
//! of precedence"; milestone M2 of
//! `milestones/2026-10-14-Inbox-Prioritization.milestones.org`).
//!
//! A real Claude Code runs a turn through the REST server's production
//! executor (`ah agent record -- ah claude --no-record ...`), with the LLM
//! served by the LLM API Proxy test server from
//! `scenarios/cache_warmth/claude_cache_turn.yaml`, whose response bills an
//! Anthropic cache write. (A native Claude Code session the executor runs
//! takes no second prompt: `POST /sessions/{id}/prompt` answers
//! `structured_prompt_unavailable`, so each run is one turn; the unit test
//! `test_warmth_store_recomputes_on_llm_request_and_status` covers a later
//! turn's request moving the anchor.)
//!
//! - With capture, the agent's traffic goes through the transparent
//!   request-capture MITM to the mock, the recorder turns each captured
//!   request into an `LlmRequest` event, and the estimate is the captured
//!   traffic's.
//! - Without capture (the twin), the agent reaches the mock by
//!   `ANTHROPIC_BASE_URL`, no `LlmRequest` event exists, and the estimate is
//!   the activity-only fallback.
//!
//! Stand-ins, and why each is needed: the LLM is the scenario mock (no test
//! calls a real provider; the API key is a placeholder the mock ignores); the
//! server's cache-warmth clock is a `ManualWarmthClock`, the server's
//! injectable clock, so a 5-minute cache expires without waiting five
//! minutes. Everything else is the real server, executor, recorder, capture
//! proxy and agent.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::RestTaskHarnessBuilder;
use acp_client_runs_scenario::agent_fork_harness::require_binary;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::workspace_binaries::resolve_or_build_binary;
use ah_domain_types::AgentSoftware;
use ah_rest_server::cache_warmth::ManualWarmthClock;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;

/// The model the session runs: a real Claude model id, which the surface
/// catalog's Claude Code rows match (the mock ignores it).
const MODEL: &str = "claude-sonnet-4-5";

/// The prompt of the session's turn.
const PROMPT: &str = "CACHE-WARMTH-TURN-1";

/// How long one turn of the agent may take.
const TURN_TIMEOUT: Duration = Duration::from_secs(240);

/// How long one wait for an SSE frame may take.
const FRAME_WAIT: Duration = Duration::from_secs(30);

/// How long the session's stream must stay silent to count as settled.
const QUIET: Duration = Duration::from_secs(3);

/// How long the session may take to settle after its turn.
const SETTLE_LIMIT: Duration = Duration::from_secs(60);

fn scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios")
        .join("cache_warmth")
        .join("claude_cache_turn.yaml")
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("the workspace root")
        .to_path_buf()
}

/// One SSE frame of the session-events stream: its event type and data.
#[derive(Debug, Clone)]
struct Frame {
    event: String,
    data: Value,
}

/// Open `GET /sessions/{id}/events` and forward every JSON frame.
async fn subscribe(base_url: &str, session_id: &str) -> Result<mpsc::UnboundedReceiver<Frame>> {
    let response = reqwest::Client::new()
        .get(format!("{base_url}/api/v1/sessions/{session_id}/events"))
        .send()
        .await
        .context("open the session SSE stream")?;
    ensure!(
        response.status().is_success(),
        "SSE answered {}",
        response.status()
    );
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
    Ok(rx)
}

/// The run's log file, kept with the run's directory when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(dir: &Path) -> Result<Self> {
        let path = dir.join("rest-cache-warmth.log");
        let file = std::fs::File::create(&path).context("create the test log")?;
        Ok(Self { path, file })
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }
}

/// The public event JSON's timestamp (milliseconds) as a time.
fn event_time(event: &Value) -> Option<DateTime<Utc>> {
    let millis = event["timestamp"].as_i64()?;
    DateTime::from_timestamp_millis(millis)
}

/// Whether the public event JSON is agent activity: the activity-only
/// anchor's events (`ah_rest_server::cache_warmth`).
fn is_agent_activity(event: &Value) -> bool {
    matches!(
        event["type"].as_str(),
        Some(
            "thought"
                | "tool_use"
                | "tool_result"
                | "file_edit"
                | "file_read"
                | "plan"
                | "turn_complete"
                | "session_awaiting_input"
                | "agent_question"
        )
    )
}

fn parse_time(value: &Value) -> Option<DateTime<Utc>> {
    value
        .as_str()
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.into())
}

/// What one turn left behind.
struct Turn {
    /// The session's public event history after the turn.
    history: Vec<Value>,
    /// The detail response's `cacheWarmth` right after the turn.
    warmth: Value,
}

/// What a run observed.
struct Run {
    /// The turn.
    turn: Turn,
    /// `cache_warmth` SSE payloads, in order, after the clock passed the
    /// turn's deadline.
    after_deadline: Vec<Value>,
    /// The run's directory (agent home, logs, captures), kept until the test
    /// passes ([`Run::passed`]).
    dir: PathBuf,
}

impl Run {
    /// The test passed: the run's directory is no longer needed.
    fn passed(self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Run the session's turn with real Claude Code through the REST server,
/// `capture` on or off, observe the estimate after it, then move the
/// server's clock past its deadline and observe the SSE stream.
async fn run_turn(name: &str, capture: bool) -> Result<Run> {
    let claude = require_binary("claude")?;
    let proxy_bin = resolve_or_build_binary("llm-api-proxy").context("the llm-api-proxy binary")?;
    let temp = tempfile::Builder::new()
        .prefix(&format!("rest-cache-warmth-{name}-"))
        .tempdir()?;
    let mut log = TestLog::new(temp.path())?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    std::fs::write(workspace.join("README.md"), "cache warmth\n")?;
    let home = temp.path().join("home");
    std::fs::create_dir_all(home.join(".config"))?;
    std::fs::create_dir_all(home.join(".local/share"))?;

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&workspace)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let request_log = temp.path().join("llm-api-proxy-requests.jsonl");
    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            scenario(),
            0,
            AgentType::ClaudeCode,
            None,
            Some(&request_log),
        )
        .await
        .context("spawn the LLM API Proxy")?;
    let backend = format!("http://127.0.0.1:{}", proxy.port());
    log.record(format!("proxy {backend}, log {}", request_log.display()));
    drop(proxy);

    let clock = Arc::new(ManualWarmthClock::new(Utc::now()));
    let mut builder = RestTaskHarnessBuilder::new_real_agent("claude")
        .agent_software(AgentSoftware::Claude)
        .model(MODEL)
        .working_dir(workspace.clone())
        .timeout(TURN_TIMEOUT)
        .prompt(PROMPT)
        .log_dir(temp.path().join("logs"))
        .warmth_clock(clock.clone());
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut env = vec![
        ("HOME".to_string(), path(&home)),
        ("XDG_CONFIG_HOME".to_string(), path(&home.join(".config"))),
        (
            "XDG_DATA_HOME".to_string(),
            path(&home.join(".local/share")),
        ),
        ("AH_CLAUDE_BINARY".to_string(), path(&claude)),
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
            "1".to_string(),
        ),
        // A placeholder: the mock ignores it, and it makes the session an
        // API-key one, as the server reads the agent's environment.
        (
            "ANTHROPIC_API_KEY".to_string(),
            "test-key-cache-warmth".to_string(),
        ),
    ];
    if capture {
        let out_dir = temp.path().join("request-capture");
        std::fs::create_dir_all(&out_dir)?;
        env.extend([
            ("AH_REQUEST_CAPTURE".to_string(), "required".to_string()),
            ("AH_REQUEST_CAPTURE_BACKEND".to_string(), backend.clone()),
            (
                "AH_REQUEST_CAPTURE_ROUTES".to_string(),
                format!("api.anthropic.com={backend},backend={backend}"),
            ),
            ("AH_REQUEST_CAPTURE_OUT_DIR".to_string(), path(&out_dir)),
            ("AH_LLM_API_PROXY_BIN".to_string(), path(&proxy_bin)),
        ]);
        let node_shim = workspace_root().join("scripts").join("ah_node_connect_redirect.cjs");
        if node_shim.is_file() {
            env.push(("AH_NODE_CONNECT_SHIM_PATH".to_string(), path(&node_shim)));
        }
    } else {
        env.extend([
            ("AH_REQUEST_CAPTURE".to_string(), "off".to_string()),
            ("ANTHROPIC_BASE_URL".to_string(), backend.clone()),
        ]);
    }
    for (key, value) in &env {
        builder = builder.agent_env_override(key, value);
    }
    let mut harness = builder.build().await.context("build the REST harness")?;

    let outcome: Result<(Turn, Vec<Value>)> = async {
        let session_id = harness.launch_session().await?;
        let base_url = harness.base_url().context("the server's URL")?;
        log.record(format!("session {session_id} on {base_url}"));
        let mut sse = subscribe(&base_url, &session_id).await?;
        let state = harness.app_state().context("the server state")?.clone();
        let client = harness.rest_client().context("the REST client")?.clone();

        // Until the turn ends: the session's terminal status.
        let ended = tokio::time::timeout(TURN_TIMEOUT, async {
            while let Some(frame) = sse.recv().await {
                log.record(format!("SSE {}: {}", frame.event, frame.data));
                if frame.event == "session" && frame.data["type"] == "status" {
                    let status = frame.data["status"].as_str().unwrap_or("").to_string();
                    if matches!(
                        status.as_str(),
                        "completed" | "failed" | "cancelled" | "stopped"
                    ) {
                        return Some(status);
                    }
                }
            }
            None
        })
        .await
        .context("the turn did not end in time")?
        .context("the SSE stream closed before the turn ended")?;
        ensure!(
            ended == "completed",
            "the turn ended {ended}; log {}",
            log.path.display()
        );

        // Now is a few seconds after the turn: let the server's clock
        // read it.
        clock.set(Utc::now());
        state.cache_warmth.settled().await;

        let history = client
            .get_session_events_history(&session_id, Some(1000))
            .await
            .context("read the session's history")?;
        log.record(format!("history: {history}"));
        let history: Vec<Value> = history["items"]
            .as_array()
            .or_else(|| history["events"].as_array())
            .or_else(|| history.as_array())
            .cloned()
            .context("the history lists events")?;

        let detail: Value = reqwest::Client::new()
            .get(format!("{base_url}/api/v1/sessions/{session_id}"))
            .send()
            .await?
            .json()
            .await?;
        log.record(format!("detail: {detail}"));
        let warmth = detail["cacheWarmth"].clone();
        ensure!(
            warmth.is_object(),
            "the detail carries cacheWarmth: {detail}"
        );
        let turn = Turn { history, warmth };
        let after_turn = turn.warmth.clone();

        // The executor settles the session with more status events after the
        // agent's own terminal status, and any event makes the server
        // recompute. Wait until the stream has been quiet for a while, so the
        // cold event below can only be the server's timer.
        tokio::time::timeout(SETTLE_LIMIT, async {
            loop {
                match tokio::time::timeout(QUIET, sse.recv()).await {
                    Err(_) => return Ok(()),
                    Ok(Some(frame)) => log.record(format!("SSE {}: {}", frame.event, frame.data)),
                    Ok(None) => bail!("the SSE stream closed"),
                }
            }
        })
        .await
        .context("the session's stream never went quiet")??;
        state.cache_warmth.settled().await;

        // Past the deadline the server publishes the transition itself: the
        // first frame after the clock moves is the timer's `cache_warmth`.
        let deadline = parse_time(&after_turn["deadline"]).context("a deadline")?;
        clock.set(deadline + ChronoDuration::seconds(1));
        let mut after_deadline = Vec::new();
        let first = tokio::time::timeout(FRAME_WAIT, sse.recv())
            .await
            .with_context(|| format!("no frame after the deadline; log {}", log.path.display()))?
            .context("the SSE stream closed")?;
        log.record(format!("SSE {}: {}", first.event, first.data));
        ensure!(
            first.event == "cache_warmth" && first.data["cacheWarmth"]["state"] == "cold",
            "the first frame past the deadline is the cold cache_warmth event, not {} {}; log {}",
            first.event,
            first.data,
            log.path.display()
        );
        after_deadline.push(first.data.clone());
        // Much later, with every change applied and a sentinel event behind
        // it on the same stream, there is no second one.
        clock.set(deadline + ChronoDuration::hours(2));
        state.cache_warmth.settled().await;
        state
            .session_store
            .add_session_event(
                &session_id,
                ah_rest_api_contract::SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    "cache-warmth-sentinel".to_string(),
                    None,
                    u64::try_from(Utc::now().timestamp_millis()).unwrap_or_default(),
                ),
            )
            .await?;
        tokio::time::timeout(FRAME_WAIT, async {
            while let Some(frame) = sse.recv().await {
                log.record(format!("SSE {}: {}", frame.event, frame.data));
                if frame.event == "cache_warmth" {
                    after_deadline.push(frame.data.clone());
                }
                if frame.data["message"] == "cache-warmth-sentinel" {
                    return;
                }
            }
        })
        .await
        .context("the sentinel event")?;
        Ok((turn, after_deadline))
    }
    .await;
    let shutdown = harness.shutdown_runtime().await;
    let cleanup = orchestrator.cleanup().await;
    // Kept until the test's own assertions pass ([`Run::passed`]).
    let dir = temp.keep();
    match outcome {
        Ok((turn, after_deadline)) => {
            shutdown?;
            cleanup?;
            Ok(Run {
                turn,
                after_deadline,
                dir,
            })
        }
        Err(error) => bail!("{error:#}\ntest directory kept: {}", dir.display()),
    }
}

/// The session-tied `LlmRequest` events of a turn's history, oldest first
/// (the history lists the newest first).
fn tied_requests(history: &[Value]) -> Vec<&Value> {
    let mut requests: Vec<&Value> = history
        .iter()
        .filter(|event| event["type"] == "llm_request" && event["isSessionTied"] == true)
        .collect();
    requests.sort_by_key(|event| event["timestamp"].as_i64());
    requests
}

/// After a real Claude Code turn whose requests were captured, the
/// published `cacheWarmth` is the captured traffic's: anchored at the start
/// of the turn's last session-tied request, with the lifetime the request
/// asked for (Claude Code's API-key 5-minute cache), and warm; advancing the
/// server's clock past the deadline produces one `cache_warmth` SSE event, to
/// cold.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#where-it-lives
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_rest_cache_warmth_follows_captured_turns() -> Result<()> {
    let run = run_turn("capture", true).await?;
    let dir = run.dir.display().to_string();
    {
        let turn = &run.turn;
        let requests = tied_requests(&turn.history);
        ensure!(
            !requests.is_empty(),
            "the turn's requests were captured (run in {dir})"
        );
        let last = requests.last().expect("a request");
        // Claude Code reaches the capture through its loopback listener,
        // which the capture reports as the host (issue
        // `2026-10-24-a-claude-code-capture-reports-the-loopback-listener-as-its-provider-host`);
        // the server reads that as the agent's own provider,
        // `api.anthropic.com`, which the surface below shows.
        ensure!(
            matches!(
                last["capture"]["providerHost"].as_str(),
                Some("api.anthropic.com" | "127.0.0.1")
            ),
            "the capture names the host the request was sent to: {last}"
        );
        ensure!(
            last["capture"]["cacheObservation"].is_object(),
            "the capture carries the request's cache observation: {last}"
        );
        let anchor = event_time(last).context("the request's time")?;
        let warmth = &turn.warmth;
        assert_eq!(
            parse_time(&warmth["anchor"]),
            Some(anchor),
            "the anchor is the last request's start: {warmth}"
        );
        assert_eq!(warmth["source"], "capture", "{warmth}");
        assert_eq!(warmth["surface"], "claude-code-short", "{warmth}");
        assert_eq!(warmth["confidence"], "exact", "{warmth}");
        assert_eq!(
            warmth["ttlSecs"], 300,
            "Claude Code's API-key cache lifetime: {warmth}"
        );
        assert_eq!(
            parse_time(&warmth["deadline"]),
            Some(anchor + ChronoDuration::seconds(300)),
            "deadline: {warmth}"
        );
        assert_eq!(warmth["state"], "warm", "{warmth}");
        assert!(
            warmth.get("stake").is_none(),
            "no stake on the wire: {warmth}"
        );
    }

    // Vacuity guard: the warm-to-cold event was received, and it was the only
    // cold one.
    let colds: Vec<&Value> = run
        .after_deadline
        .iter()
        .filter(|update| update["cacheWarmth"]["state"] == "cold")
        .collect();
    assert_eq!(
        colds.len(),
        1,
        "one cache_warmth event to cold: {:?}",
        run.after_deadline
    );
    let last_warmth = &run.turn.warmth;
    assert_eq!(
        parse_time(&colds[0]["cacheWarmth"]["deadline"]),
        parse_time(&last_warmth["deadline"]),
        "the cold event keeps the deadline"
    );
    run.passed();
    Ok(())
}

/// The same turn without capture: no `LlmRequest` reaches the server, and
/// the estimate is the activity-only fallback: anchored at the last agent
/// activity event, its deadline the surface's lifetime from there moved
/// earlier by the catalog's 60-second activity margin, confidence
/// `estimated`, source `activity`.
///
/// @tag inbox-prioritization
/// @tag rest
/// @spec specs/Inbox-Prioritization.md#sources-in-order-of-precedence
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_rest_cache_warmth_activity_only_fallback() -> Result<()> {
    let run = run_turn("activity", false).await?;
    let dir = run.dir.display().to_string();
    {
        let turn = &run.turn;
        ensure!(
            turn.history.iter().all(|event| event["type"] != "llm_request"),
            "capture is off: no LlmRequest event exists (run in {dir})"
        );
        let last_activity = turn
            .history
            .iter()
            .filter(|event| is_agent_activity(event))
            .filter_map(event_time)
            .max()
            .with_context(|| format!("the turn produced agent activity events (run in {dir})"))?;
        let warmth = &turn.warmth;
        assert_eq!(
            parse_time(&warmth["anchor"]),
            Some(last_activity),
            "the anchor is the last activity event: {warmth}"
        );
        assert_eq!(warmth["source"], "activity", "{warmth}");
        assert_eq!(warmth["confidence"], "estimated", "{warmth}");
        assert_eq!(warmth["surface"], "claude-code-short", "{warmth}");
        assert_eq!(warmth["ttlSecs"], 300, "{warmth}");
        assert_eq!(
            parse_time(&warmth["deadline"]),
            Some(last_activity + ChronoDuration::seconds(300 - 60)),
            "the deadline is moved earlier by the activity margin: {warmth}"
        );
    }
    let colds = run
        .after_deadline
        .iter()
        .filter(|update| update["cacheWarmth"]["state"] == "cold")
        .count();
    assert_eq!(
        colds, 1,
        "one cache_warmth event to cold: {:?}",
        run.after_deadline
    );
    run.passed();
    Ok(())
}
