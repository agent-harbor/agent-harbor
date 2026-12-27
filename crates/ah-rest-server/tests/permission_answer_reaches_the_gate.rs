// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/{id}/permissions/{req_id}` answers the permission
//! gate the session is held on (Note 727, gap (b) of a client's
//! session-driving gap analysis; `specs/REST-Service/API.md`, the proposed
//! amendment of 2026-11-30 to the RunningAgent permission route).
//!
//! Until this fix the route wrote a log line and answered `accepted: true`:
//! the gate stayed held and nothing reached the agent. It now answers the gate
//! the way `POST /api/v1/sessions/{id}/feedback/{request}/respond` does, by
//! choosing the gate's allow or reject option and handing its label to the
//! session's recorder (`TaskController::deliver_question_answer`), and it
//! reports that path's outcome.
//!
//! Run: `cargo nextest run -p ah-rest-server --test permission_answer_reaches_the_gate`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_domain_types::{SessionAgentQuestionKind, SessionAgentQuestionOption};
use ah_rest_api_contract::{AwaitingInputKind, CreateTaskRequest, SessionEvent};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use serde_json::{Value, json};

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-permission-answer");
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

/// The session's recorder, as far as answers go: it records what it is told
/// to type.
#[derive(Default)]
struct AnswerRecorder {
    answers: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl TaskController for AnswerRecorder {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }

    async fn deliver_question_answer(&self, session_id: &str, answer: &str) -> anyhow::Result<()> {
        self.answers
            .lock()
            .expect("answers")
            .push((session_id.to_string(), answer.to_string()));
        Ok(())
    }
}

fn gate_option(id: &str, label: &str, permission: &str) -> SessionAgentQuestionOption {
    serde_json::from_value(json!({"id": id, "label": label, "permission": permission}))
        .expect("option")
}

/// Park `session_id` on a permission gate `request`, as an ACP
/// `session/request_permission` parks it.
async fn park_on_gate(
    store: &Arc<dyn ah_rest_server::models::SessionStore>,
    session_id: &str,
    request: &str,
) {
    park_on_gate_offering(
        store,
        session_id,
        request,
        &[
            gate_option("allow", "Allow once", "allow_once"),
            gate_option("always", "Always allow", "allow_always"),
            gate_option("reject", "Reject", "reject_once"),
        ],
    )
    .await;
}

/// [`park_on_gate`] with the gate offering `options`.
async fn park_on_gate_offering(
    store: &Arc<dyn ah_rest_server::models::SessionStore>,
    session_id: &str,
    request: &str,
    options: &[SessionAgentQuestionOption],
) {
    let now = chrono::Utc::now().timestamp_millis() as u64;
    for park in SessionEvent::awaiting_input_pair(request, AwaitingInputKind::QuestionPending, now)
    {
        store.add_session_event(session_id, park).await.expect("park");
    }
    store
        .add_session_event(
            session_id,
            SessionEvent::agent_question(
                request,
                SessionAgentQuestionKind::Confirmation,
                "Run `rm -rf target`?",
                options,
                now,
            ),
        )
        .await
        .expect("question");
}

/// A server whose task controller is an [`AnswerRecorder`], with one session
/// to hold on gates; [`Gate::answer`] posts to the permission route.
struct Gate {
    _temp: tempfile::TempDir,
    base: String,
    client: reqwest::Client,
    store: Arc<dyn ah_rest_server::models::SessionStore>,
    session_id: String,
    recorder: Arc<AnswerRecorder>,
    serving: tokio::task::JoinHandle<()>,
}

impl Gate {
    async fn serve() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("addr"),
            database_path: temp.path().join("server.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(temp.path().join("recordings")),
            ..ServerConfig::default()
        };
        let recorder = Arc::new(AnswerRecorder::default());
        let mut state = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("deps")
            .into_state();
        state.task_controller = Some(recorder.clone());
        let store = state.session_store.clone();
        let server = Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind");
        let base = format!("http://{}", bound.local_addr());
        let serving = tokio::spawn(async move {
            let _ = bound.serve().await;
        });

        let request: CreateTaskRequest = serde_json::from_value(json!({
            "prompt": "permission probe",
            "repo": {"mode": "none"},
            "runtime": {"type": "local"},
            "agents": [{"type": "claude", "version": "latest", "count": 1}],
            "output": {"format": "text", "flavor": "native"}
        }))
        .expect("a task request");
        let session_id = store.create_session(&request).await.expect("create").remove(0);
        Gate {
            _temp: temp,
            base,
            client: reqwest::Client::new(),
            store,
            session_id,
            recorder,
            serving,
        }
    }

    /// `POST .../permissions/{req}` with `{"allow": allow}`: status and body.
    async fn answer(&self, req: &str, allow: bool) -> (reqwest::StatusCode, Value) {
        let url = format!(
            "{}/api/v1/sessions/{}/permissions/{req}",
            self.base, self.session_id
        );
        let response = self
            .client
            .post(url)
            .json(&json!({"allow": allow}))
            .send()
            .await
            .expect("answer");
        let status = response.status();
        let body: Value = response.json().await.unwrap_or_default();
        (status, body)
    }

    fn typed(&self) -> Vec<(String, String)> {
        self.recorder.answers.lock().expect("answers").clone()
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// An answer through the permission route reaches the gate: `allow: true`
/// types the gate's allow-once option and `allow: false` its reject option,
/// each into the session that is held, and the route reports it accepted.
/// Negative control: an answer to a request the session is not held on is
/// refused (`accepted: false`, reason `question_not_held`) and types nothing.
///
/// @tag ah-rest-server running-agent
/// @spec specs/REST-Service/API.md
#[tokio::test(flavor = "multi_thread")]
async fn a_permission_answer_is_typed_into_the_held_gate() {
    let mut log = TestLog::new("permission_answer");
    let gate = Gate::serve().await;
    let (store, session_id, recorder) = (&gate.store, &gate.session_id, &gate.recorder);
    let answer = |req: &'static str, allow: bool| gate.answer(req, allow);

    park_on_gate(store, session_id, "perm-1").await;
    let (status, body) = answer("perm-1", true).await;
    log.record(format!("allow perm-1: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(body["accepted"], true, "{body}");

    park_on_gate(store, session_id, "perm-2").await;
    let (status, body) = answer("perm-2", false).await;
    log.record(format!("reject perm-2: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(body["accepted"], true, "{body}");

    let typed = recorder.answers.lock().expect("answers").clone();
    log.record(format!("typed: {typed:?}"));
    assert_eq!(
        typed,
        vec![
            (session_id.clone(), "Allow once".to_string()),
            (session_id.clone(), "Reject".to_string()),
        ],
        "the answers did not reach the gates; log: {}",
        log.path.display()
    );

    let (status, body) = answer("no-such-gate", true).await;
    log.record(format!("not held: {status} {body}"));
    assert_eq!(body["accepted"], false, "negative control: {body}");
    assert_eq!(body["reason"], "question_not_held", "{body}");
    assert_eq!(
        recorder.answers.lock().expect("answers").len(),
        2,
        "an answer to a gate that is not held typed something"
    );
}

/// A confirmation never chooses `allow_always`: on a gate that offers no
/// `allow_once`, `allow: true` types nothing, the gate stays held, and the
/// answer is refused with `needs_a_human_choice`
/// (specs/REST-Service/API.md, the permission route; Agent-Question-Automation
/// rule 3). Controls: on a gate that lists `allow_always` before `allow_once`,
/// `allow: true` types the `allow_once` option; `allow: false` on the first
/// gate types its reject option.
///
/// @tag ah-rest-server running-agent
/// @spec specs/REST-Service/API.md
#[tokio::test(flavor = "multi_thread")]
async fn an_approval_of_a_gate_without_allow_once_needs_a_human_choice() {
    let mut log = TestLog::new("permission_answer_needs_a_human_choice");
    let gate = Gate::serve().await;

    park_on_gate_offering(
        &gate.store,
        &gate.session_id,
        "perm-always",
        &[
            gate_option("always", "Always allow", "allow_always"),
            gate_option("reject", "Reject", "reject_once"),
        ],
    )
    .await;
    let (status, body) = gate.answer("perm-always", true).await;
    log.record(format!("allow perm-always: {status} {body}"));
    assert!(status.is_success(), "{status} {body}");
    assert_eq!(
        body["accepted"],
        false,
        "{body}; log: {}",
        log.path.display()
    );
    assert_eq!(body["reason"], "needs_a_human_choice", "{body}");
    assert_eq!(gate.typed(), Vec::new(), "the approval typed something");

    let (status, body) = gate.answer("perm-always", false).await;
    log.record(format!("reject perm-always: {status} {body}"));
    assert_eq!(body["accepted"], true, "{status} {body}");

    park_on_gate_offering(
        &gate.store,
        &gate.session_id,
        "perm-listed-first",
        &[
            gate_option("always", "Always allow", "allow_always"),
            gate_option("allow", "Allow once", "allow_once"),
            gate_option("reject", "Reject", "reject_once"),
        ],
    )
    .await;
    let (status, body) = gate.answer("perm-listed-first", true).await;
    log.record(format!("allow perm-listed-first: {status} {body}"));
    assert_eq!(body["accepted"], true, "{status} {body}");

    let typed = gate.typed();
    log.record(format!("typed: {typed:?}"));
    assert_eq!(
        typed,
        vec![
            (gate.session_id.clone(), "Reject".to_string()),
            (gate.session_id.clone(), "Allow once".to_string()),
        ],
        "log: {}",
        log.path.display()
    );
}
