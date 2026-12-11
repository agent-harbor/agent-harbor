// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The published prevented-halts level carries its leaves through both hosts
//! (`specs/Prevented-Halts-Metric.md` § "Publication of the leaves",
//! PHM-AREQ1/2; Session-Analytics M7 D3, test
//! `published_level_carries_leaves_through_both_hosts`).
//!
//! One recorded session — a rate-limit hold, an overload hold, a deadlock
//! recovery and a safety prompt, recorded as their producers record them —
//! goes through each host that publishes the level:
//!
//! - **The Agent Harbor daemon**: a real `ah-rest-server` (the production
//!   dependency stack, read-only, on a temporary SQLite database) serving
//!   `GET /api/v1/sessions/{id}/events` over a real HTTP connection. Part of
//!   the session is stored before the stream opens (the history fold), the
//!   rest arrives live; then a second stream re-opens the session from its
//!   history. The production store serves that stream from the session's
//!   topic (HHP-M4, `ah_rest_server::handlers::topic_event_stream`), so this
//!   is the path driven here, not the legacy stream an in-memory store gets.
//! - **The session's own host**: the live recorder's real
//!   [`RecorderEventSinks`] fan-out, publishing to the viewer it hosts; and,
//!   re-opened from history, the `ah replay` host's
//!   [`crate::replay::recording_prevented_halts`] over a real `.ahr` written
//!   with the recorder's own `AhrWriter` and read back with `replay_ahr_file`.
//!
//! Every publication is read in its JSON form — the shape the REST/SSE
//! contract delivers — so the test states what a client sees.
//!
//! The overload hold arrives live, its reason after its hold (the order its
//! producer writes them), so the daemon's and the recorder's live fold first
//! publish it as `proxy.rate_limit` and then move it to `proxy.overload`: a
//! late refinement is published too, with the count unchanged.
//!
//! Nothing is mocked. The only stand-ins are the transports a test cannot
//! avoid: an ephemeral loopback port for the server and an unbounded channel
//! for the viewer's end of the recorder's fan-out.

use std::path::Path;
use std::time::Duration;

use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, ProxyHoldReason, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent,
};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use futures::StreamExt;
use serde_json::Value;
use tokio::sync::mpsc;

use super::{RecorderEventSinks, SessionEventSink};

/// The four leaves the recorded session's episodes are counted in, in the
/// order of the leaf table (`ah_analytics::prevented_halts::leaf::LEAVES`).
const EXPECTED: [(&str, u64); 4] = [
    ("proxy.rate_limit", 1),
    ("proxy.overload", 1),
    ("stall.deadlock", 1),
    ("safety.prompt", 1),
];

/// The part of the session recorded before a viewer attaches: a hold whose
/// held answer was a rate limit, then a command that deadlocked and was
/// recovered.
fn recorded_history() -> Vec<SessionEvent> {
    let mut events = SessionEvent::proxy_rate_limit_absorbed_pair(
        "req-rate-limit",
        3,
        2_000,
        ProxyHoldReason::RateLimit,
        10,
    );
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "iv-deadlock",
        "deadlock",
        11,
    ));
    events
}

/// The part that arrives live: a hold whose held answer was an overload (its
/// reason after it), and a safety prompt answered behind the gate — recorded
/// as the native-TUI question pipe records it, with the safety-prompt stall
/// type.
fn recorded_live() -> Vec<SessionEvent> {
    let mut events = SessionEvent::proxy_rate_limit_absorbed_pair(
        "req-overload",
        2,
        1_500,
        ProxyHoldReason::Overload,
        12,
    );
    events.push(SessionEvent::anti_halting_resume_confirmed(
        "perm-1",
        ah_analytics::prevented_halts::leaf::SAFETY_PROMPT_STALL_TYPE,
        13,
    ));
    events
}

/// The leaves of a publication in its JSON form, in the order published,
/// after checking that `count` is their sum.
fn leaves_of(publication: &Value) -> Vec<(String, u64)> {
    let leaves: Vec<(String, u64)> = publication["leaves"]
        .as_array()
        .unwrap_or_else(|| panic!("the publication carries no leaves: {publication}"))
        .iter()
        .map(|entry| {
            (
                entry["leaf"].as_str().expect("a leaf key").to_string(),
                entry["count"].as_u64().expect("a leaf count"),
            )
        })
        .collect();
    assert_eq!(
        publication["count"].as_u64(),
        Some(leaves.iter().map(|(_, count)| count).sum()),
        "count is the sum of the leaves: {publication}"
    );
    leaves
}

fn expected() -> Vec<(String, u64)> {
    EXPECTED.iter().map(|(key, count)| (key.to_string(), *count)).collect()
}

// ---------------------------------------------------------------------------
// The daemon
// ---------------------------------------------------------------------------

fn task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "prevented halts leaves".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        // One agent: the store creates one session per agent requested.
        agents: vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A real server on the production dependency stack (read-only: no task
/// executor picks the session up), its session store, and its base URL.
async fn start_daemon(
    temp: &Path,
) -> (
    String,
    std::sync::Arc<dyn ah_rest_server::models::SessionStore>,
    tokio::task::JoinHandle<()>,
) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _abort) = deps.into_state_with_abort_handles();
    let store = state.session_store.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let healthy = client
            .get(format!("{base_url}/api/v1/healthz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if healthy {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (base_url, store, handle)
}

/// Open the session's event stream and forward every prevented-halts
/// publication it carries, in its JSON form, until the connection ends.
async fn subscribe(base_url: &str, session_id: &str) -> mpsc::UnboundedReceiver<Value> {
    let response = reqwest::Client::new()
        .get(format!("{base_url}/api/v1/sessions/{session_id}/events"))
        .send()
        .await
        .expect("the event stream opens");
    assert!(
        response.status().is_success(),
        "the event stream answered {}",
        response.status()
    );
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut body = response.bytes_stream();
        let mut buffer = String::new();
        while let Some(Ok(chunk)) = body.next().await {
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(end) = buffer.find("\n\n") {
                let frame: String = buffer.drain(..end + 2).collect();
                let data: Vec<&str> = frame
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect();
                let Ok(value) = serde_json::from_str::<Value>(&data.join("\n")) else {
                    continue;
                };
                if value["type"] == "prevented_halts" && tx.send(value).is_err() {
                    return;
                }
            }
        }
    });
    rx
}

/// The next publication on `rx`, failing after a generous deadline.
async fn next_publication(rx: &mut mpsc::UnboundedReceiver<Value>, what: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("no publication arrived: {what}"))
        .unwrap_or_else(|| panic!("the stream ended before a publication: {what}"))
}

// ---------------------------------------------------------------------------
// The session's own host
// ---------------------------------------------------------------------------

/// Write `events` to a real `.ahr` as the recorder records them.
fn write_recording(path: &Path, events: &[SessionEvent]) {
    use ah_recorder::format::{RecAgentEvent, Record, session_event_kind_tag};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let mut writer =
        AhrWriter::create(path, WriterConfig::default().with_brotli_quality(0)).expect("create");
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                index as u64 + 1,
                index as u32,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
    }
    writer.finalize().expect("finalize the recording");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_level_carries_leaves_through_both_hosts() {
    let history = recorded_history();
    let live = recorded_live();
    let whole: Vec<SessionEvent> = history.iter().chain(&live).cloned().collect();
    let temp = tempfile::tempdir().expect("tempdir");

    // --- The daemon, live. -------------------------------------------------
    let (base_url, store, server) = start_daemon(temp.path()).await;
    let session_id = store
        .create_session(&task_request())
        .await
        .expect("create the session")
        .into_iter()
        .next()
        .expect("a session id");
    for event in &history {
        store.add_session_event(&session_id, event.clone()).await.expect("store");
    }
    let mut stream = subscribe(&base_url, &session_id).await;
    let opened = next_publication(&mut stream, "the history fold").await;
    assert_eq!(
        leaves_of(&opened),
        vec![
            ("proxy.rate_limit".to_string(), 1),
            ("stall.deadlock".to_string(), 1)
        ],
        "the daemon's history fold, before the live tail: {opened}"
    );
    for event in &live {
        store.add_session_event(&session_id, event.clone()).await.expect("store");
    }
    let mut daemon_live = Vec::new();
    while daemon_live.last().map(leaves_of) != Some(expected()) {
        daemon_live.push(next_publication(&mut stream, "the live tail").await);
    }
    // The overload hold was published in the leaf its event proves, then moved
    // by its reason: same count, one leaf to the other.
    let leaf_levels: Vec<Vec<(String, u64)>> = daemon_live.iter().map(leaves_of).collect();
    assert!(
        leaf_levels.contains(&vec![
            ("proxy.rate_limit".to_string(), 2),
            ("stall.deadlock".to_string(), 1),
        ]),
        "the hold was first published as a rate limit, then moved: {daemon_live:?}"
    );

    // --- The daemon, re-opened from history. --------------------------------
    let mut reopened = subscribe(&base_url, &session_id).await;
    let from_history = next_publication(&mut reopened, "the re-opened history fold").await;
    assert_eq!(
        leaves_of(&from_history),
        expected(),
        "the daemon re-opening the session publishes the four leaves: {from_history}"
    );
    server.abort();

    // --- The session's own host, live: the recorder's fan-out. -------------
    let (tx, mut rx) = mpsc::unbounded_channel::<SessionEvent>();
    let mut sinks = RecorderEventSinks {
        daemon: None,
        live_view: Some(tx),
        prevented_halts: ah_analytics::SessionPreventedHalts::new(session_id.clone()),
    };
    for event in &whole {
        sinks.deliver(event.clone());
    }
    let mut recorder_live = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if matches!(event, SessionEvent::PreventedHalts(_)) {
            recorder_live.push(serde_json::to_value(&event).expect("publication JSON"));
        }
    }
    assert_eq!(
        recorder_live.last().map(leaves_of),
        Some(expected()),
        "the recorder publishes the four leaves to the viewer it hosts: {recorder_live:?}"
    );

    // --- The session's own host, re-opened from history: `ah replay`. ------
    let path = temp.path().join("recorded.ahr");
    write_recording(&path, &whole);
    let replayed = ah_recorder::replay_ahr_file(&path).expect("replay the recording");
    let publication = crate::replay::recording_prevented_halts(&replayed.events);
    let replay_json = serde_json::to_value(&publication).expect("publication JSON");
    assert_eq!(
        leaves_of(&replay_json),
        expected(),
        "the replay host publishes the four leaves: {replay_json}"
    );
}
