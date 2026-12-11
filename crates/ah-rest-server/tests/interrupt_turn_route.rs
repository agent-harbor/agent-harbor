// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/interrupt` interrupts the agent's current turn
//! and keeps the session (Note 727, gap (a) of a client's session-driving gap
//! analysis; `specs/REST-Service/API.md` § Interrupt the Current Turn,
//! proposed 2026-11-30, implementation approved by the operator the same day,
//! Note 731).
//!
//! The route asks the session's controller to interrupt the turn
//! (`TaskController::interrupt_turn`) and reports what happened: `accepted:
//! true` when the interrupt was taken, else `accepted: false` with a reason.
//! A session with no turn under way is refused without asking the
//! controller.
//!
//! Run: `cargo nextest run -p ah-rest-server --test interrupt_turn_route`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{CreateTaskRequest, SessionStatus};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController, TurnInterrupt};
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use serde_json::{Value, json};

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-interrupt-turn");
        std::fs::create_dir_all(&dir).expect("log dir");
        Self {
            path: dir.join(format!("{test}-{}.log", uuid::Uuid::new_v4().simple())),
            lines: Vec::new(),
        }
    }

    fn record(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
        let _ = std::fs::write(&self.path, self.lines.join("\n"));
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A controller that records each interrupt it is asked for and answers
/// with the outcome the test chose.
struct Interrupts {
    asked: Mutex<Vec<String>>,
    outcome: Mutex<TurnInterrupt>,
}

#[async_trait]
impl TaskController for Interrupts {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn interrupt_turn(&self, session_id: &str) -> TurnInterrupt {
        self.asked.lock().expect("asked").push(session_id.to_string());
        *self.outcome.lock().expect("outcome")
    }
}

/// The route asks the controller to interrupt a running session's turn and
/// says whether the interrupt was taken: `accepted: true` when it was,
/// `not_interruptible` and `no_recorder` when the controller could not. A
/// session that is not running is refused with `not_running`, and the
/// controller is not asked (negative control). An unknown session is `404`.
///
/// @tag ah-rest-server running-agent
/// @spec specs/REST-Service/API.md#interrupt-the-current-turn
#[tokio::test(flavor = "multi_thread")]
async fn the_route_interrupts_a_running_sessions_turn_and_says_why_not() {
    let mut log = TestLog::new("interrupt_route");
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("server.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        ..ServerConfig::default()
    };
    let controller = Arc::new(Interrupts {
        asked: Mutex::new(Vec::new()),
        outcome: Mutex::new(TurnInterrupt::Taken),
    });
    let mut state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("deps")
        .into_state();
    state.task_controller = Some(controller.clone());
    let store = state.session_store.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let request: CreateTaskRequest = serde_json::from_value(json!({
        "prompt": "interrupt probe",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "agents": [{"type": "claude", "version": "latest", "count": 1}],
        "output": {"format": "text", "flavor": "native"}
    }))
    .expect("a task request");
    let session_id = store.create_session(&request).await.expect("create").remove(0);
    let set_status = |status: SessionStatus| {
        let store = store.clone();
        let session_id = session_id.clone();
        async move {
            let mut session = store.get_session(&session_id).await.expect("get").expect("held");
            session.session.status = status;
            store.update_session(&session_id, &session).await.expect("update");
        }
    };
    let client = reqwest::Client::new();
    let interrupt = |id: String| {
        let client = client.clone();
        let url = format!("{base}/api/v1/sessions/{id}/interrupt");
        async move {
            let response = client.post(url).json(&json!({})).send().await.expect("interrupt");
            let status = response.status();
            let body: Value = response.json().await.unwrap_or_default();
            (status, body)
        }
    };

    set_status(SessionStatus::Running).await;
    let (status, body) = interrupt(session_id.clone()).await;
    log.record(format!("running, taken: {status} {body}"));
    assert!(
        status.is_success(),
        "{status} {body}; log: {}",
        log.path.display()
    );
    assert_eq!(body["accepted"], true, "{body}");
    assert_eq!(body["sessionId"], session_id.as_str(), "{body}");

    *controller.outcome.lock().expect("outcome") = TurnInterrupt::NotInterruptible;
    let (status, body) = interrupt(session_id.clone()).await;
    log.record(format!("running, not interruptible: {status} {body}"));
    assert_eq!(body["accepted"], false, "{body}");
    assert_eq!(body["reason"], "not_interruptible", "{body}");

    *controller.outcome.lock().expect("outcome") = TurnInterrupt::NoRecorder;
    let (status, body) = interrupt(session_id.clone()).await;
    log.record(format!("running, no recorder: {status} {body}"));
    assert_eq!(body["accepted"], false, "{body}");
    assert_eq!(body["reason"], "no_recorder", "{body}");
    assert_eq!(
        controller.asked.lock().expect("asked").len(),
        3,
        "the controller was asked thrice"
    );

    set_status(SessionStatus::Completed).await;
    let (status, body) = interrupt(session_id.clone()).await;
    log.record(format!("completed: {status} {body}"));
    assert_eq!(body["accepted"], false, "{body}");
    assert_eq!(body["reason"], "not_running", "{body}");
    assert_eq!(
        controller.asked.lock().expect("asked").len(),
        3,
        "negative control: the controller was asked to interrupt a session that is not running"
    );

    let (status, body) = interrupt("no-such-session".to_string()).await;
    log.record(format!("unknown: {status} {body}"));
    assert_eq!(status, reqwest::StatusCode::NOT_FOUND, "{body}");
    serving.abort();
}
