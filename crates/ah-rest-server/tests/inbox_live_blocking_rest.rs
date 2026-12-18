// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live blocking questions over REST (operator, 2026-12-18, Ledger R94;
//! `specs/Inbox-Prioritization.md` § "Live blocking questions").
//!
//! A real server with a recorder stub: a question a running agent drew in its
//! own terminal is served first, above an `urgent` item and above the same
//! kind of question parked by an agent that has exited, with `blockingLive`
//! and the agent's own options in `questionPayload`;
//! `GET /api/v1/inbox?live_blocking=true` lists it alone; answering it by an
//! option id types that option's label into the session's recorder
//! (`TaskController::deliver_question_answer`, the `DeliverQuestionAnswer`
//! path), and once the recorder confirms (a resume) the item is gone.
//!
//! Run: `just test-rust-package-focused ah-rest-server --test inbox_live_blocking_rest`

// A failing test prints its log's path and size on stderr (AGENTS.md § Test
// writing guidelines), which the workspace's `eprintln!` ban would refuse.
#![allow(clippy::disallowed_methods)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_domain_types::{SessionAgentQuestionKind, SessionAgentQuestionOption, SessionPriority};
use ah_rest_api_contract::{
    AwaitingInputKind, CreateTaskRequest, SessionDeliverer, SessionEvent, SessionStatus,
};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::models::SessionStore;
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use serde_json::{Value, json};

struct TestLog {
    path: PathBuf,
    lines: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-inbox-live-blocking");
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

/// The sessions' recorders, as far as answers go: what each was told to type.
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

fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).expect("positive time")
}

/// A session at `priority` whose status is then `status`.
async fn session(
    store: &Arc<dyn SessionStore>,
    priority: SessionPriority,
    status: SessionStatus,
) -> String {
    let mut request: CreateTaskRequest = serde_json::from_value(json!({
        "prompt": "live blocking probe",
        "repo": {"mode": "none"},
        "runtime": {"type": "local"},
        "agents": [{"type": "claude", "version": "latest", "count": 1}],
        "output": {"format": "text", "flavor": "native"}
    }))
    .expect("a task request");
    request.priority = Some(priority);
    let id = store.create_session(&request).await.expect("create").remove(0);
    let mut stored = store.get_session(&id).await.expect("read").expect("exists");
    stored.session.status = status;
    store.update_session(&id, &stored).await.expect("write status");
    id
}

/// Park `session_id` on a native-TUI question, as the recorder's question
/// pipe parks one: its awaiting-input pair and the question event.
async fn park_native(store: &Arc<dyn SessionStore>, session_id: &str) -> String {
    let request = format!("{session_id}:native-question:1");
    let now = now_ms();
    for park in SessionEvent::awaiting_input_pair(&request, AwaitingInputKind::QuestionPending, now)
    {
        store.add_session_event(session_id, park).await.expect("park");
    }
    let option = |id: &str, label: &str| SessionAgentQuestionOption {
        id: Some(id.into()),
        label: label.into(),
        ..Default::default()
    };
    store
        .add_session_event(
            session_id,
            SessionEvent::agent_question(
                &request,
                SessionAgentQuestionKind::SingleChoice,
                "Rebase or merge the release branch?",
                &[option("opt-1", "Rebase"), option("opt-2", "Merge")],
                now,
            ),
        )
        .await
        .expect("question");
    request
}

/// See the module docs. Negative controls: the exited session's question is
/// listed (it outlives its agent) but not live and not first, the filter
/// leaves it out, and an ended turn of an `urgent` session never leads.
///
/// @tag inbox-prioritization
/// @tag integration
/// @spec specs/Inbox-Prioritization.md#live-blocking-questions
#[tokio::test(flavor = "multi_thread")]
async fn a_live_native_question_leads_filters_and_is_answered() {
    let mut log = TestLog::new("live_blocking");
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
    let client = reqwest::Client::new();
    let inbox = |query: &'static str| {
        let client = client.clone();
        let url = format!("{base}/api/v1/inbox{query}");
        async move {
            let response = client.get(url).send().await.expect("GET inbox");
            assert!(response.status().is_success(), "{}", response.status());
            response.json::<Value>().await.expect("JSON")
        }
    };
    let ids = |inbox: &Value| -> Vec<String> {
        inbox["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| item["session"]["id"].as_str().unwrap_or_default().to_string())
            .collect()
    };

    let urgent_turn = session(&store, SessionPriority::Urgent, SessionStatus::Running).await;
    store
        .add_session_event(
            &urgent_turn,
            SessionEvent::session_awaiting_input("claude-stop-hook", now_ms()),
        )
        .await
        .expect("turn end");
    let exited = session(&store, SessionPriority::Urgent, SessionStatus::Interrupted).await;
    park_native(&store, &exited).await;
    let live = session(&store, SessionPriority::Low, SessionStatus::Running).await;
    let request = park_native(&store, &live).await;

    // The wait rows follow the events a fold later (the recording-summary
    // maintainer advances them in the background), so read until the server
    // has caught up with the last park, within a bound.
    let mut all = inbox("").await;
    for _ in 0..100 {
        if ids(&all).contains(&live) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        all = inbox("").await;
    }
    log.record(format!("inbox: {all}"));
    let order = ids(&all);
    assert_eq!(
        order.first(),
        Some(&live),
        "the live question leads: {order:?}"
    );
    assert!(
        order.contains(&exited),
        "an exited question outlives its agent"
    );
    assert!(order.contains(&urgent_turn));
    let item = &all["items"][0];
    assert_eq!(item["blockingLive"], true, "{item}");
    assert_eq!(item["kind"], "blocked_question");
    assert_eq!(item["requestId"], request.as_str());
    assert!(
        item["explanation"]
            .as_str()
            .unwrap_or_default()
            .starts_with("Running agent blocked on it"),
        "{item}"
    );
    let payload = &item["questionPayload"];
    assert_eq!(payload["prompt"], "Rebase or merge the release branch?");
    assert_eq!(payload["kind"], "single_choice");
    assert_eq!(payload["native"], true);
    assert_eq!(payload["multiSelect"], false);
    assert_eq!(payload["options"][1]["id"], "opt-2");
    assert_eq!(payload["options"][1]["label"], "Merge");
    let exited_item = all["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["session"]["id"] == exited.as_str())
        .expect("the exited question");
    assert_eq!(exited_item["blockingLive"], false, "{exited_item}");

    let filtered = inbox("?live_blocking=true").await;
    log.record(format!("filtered: {filtered}"));
    assert_eq!(ids(&filtered), vec![live.clone()]);
    assert_eq!(
        filtered["items"][0]["position"], 1,
        "its place in the whole order"
    );

    // Answer by option id: the recorder is told to type that option's label.
    let url = format!("{base}/api/v1/sessions/{live}/feedback/{request}/respond");
    let response = client
        .post(&url)
        .json(&json!({"response": {"optionIds": ["opt-2"]}}))
        .send()
        .await
        .expect("respond");
    let body: Value = response.json().await.unwrap_or_default();
    log.record(format!("answered: {body}"));
    assert_eq!(body["accepted"], true, "{body}");
    assert_eq!(
        recorder.answers.lock().expect("answers").clone(),
        vec![(live.clone(), "Merge".to_string())]
    );

    // The recorder confirms the answer landed: the session resumes, and the
    // item is no longer listed, live or not.
    store
        .add_session_event(
            &live,
            SessionEvent::session_resumed(SessionDeliverer::Human, now_ms()),
        )
        .await
        .expect("resume");
    let mut after = inbox("?live_blocking=true").await;
    for _ in 0..100 {
        if ids(&after).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        after = inbox("?live_blocking=true").await;
    }
    log.record(format!("after: {after}"));
    assert!(ids(&after).is_empty(), "{after}");
    assert!(!ids(&inbox("").await).contains(&live));
    serving.abort();
}
