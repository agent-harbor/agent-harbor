// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The speculative exploration of a feedback request's answers, over HTTP.
//!
//! `PUT /api/v1/tasks/{id}/feedback/{fid}/exploration` is where the record of
//! a speculation lives (`specs/Agent-Feedback.md` § "Speculative
//! exploration"). These tests run the real handler stack over the production
//! database-backed stores and assert the two things the record is for: it is
//! read back with the request even after the sessions it names are gone, and
//! the server refuses a record the request, its answer, its task or its own
//! history contradicts. Nothing is mocked: the sessions are real rows of real
//! tasks created over HTTP, and they are deleted the way pruning deletes them
//! (`DELETE /api/v1/sessions/{id}`).

use std::{
    collections::HashMap,
    fs::{File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "ah-feedback-speculation-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _aborts) = deps.into_state_with_abort_handles();
    // Every feedback request names the session that asks it, so an answer is
    // delivered to that session, which needs a task controller. The harness's
    // recording controller stands in for a running agent: these tests are
    // about the feedback API, and a real agent cannot run in them.
    state.task_controller = Some(std::sync::Arc::new(
        ah_rest_server::test_harness::test_controller::TestTaskController::new(),
    )
        as std::sync::Arc<dyn ah_rest_server::dependencies::TaskController>);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(RunningServer { base_url, handle })
}

/// A task with `sessions` real session rows.
async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    sessions: usize,
) -> anyhow::Result<(String, Vec<String>)> {
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "speculate on the audience".to_string(),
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
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: sessions,
            settings: HashMap::new(),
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
        labels: HashMap::new(),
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
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&request).await?;
    anyhow::ensure!(
        task.session_ids.len() == sessions,
        "expected {sessions} sessions, got {:?}",
        task.session_ids
    );
    Ok((task.task_id, task.session_ids))
}

async fn send(
    request: reqwest::RequestBuilder,
    log: &mut TestLog,
    label: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    log.record(format!("{label}: {status} {text}"));
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn exploration(answers: &[(&str, Option<&str>, &str)]) -> Value {
    json!({
        "maxConcurrent": 2,
        "answers": answers
            .iter()
            .map(|(answer, session, state)| {
                let mut branch = json!({ "answer": answer, "state": state });
                if let Some(session) = session {
                    branch["sessionId"] = json!(session);
                }
                branch
            })
            .collect::<Vec<_>>()
    })
}

/// The record a speculation writes is stored on the request, read back with it
/// after the sessions it names are deleted, and refused whenever the request,
/// its answer, its task or its own history contradicts it.
///
/// Accepted path: a pending `options` request gets a record naming two
/// exploring sessions and one queued answer; both exploring sessions are then
/// deleted as pruning deletes them, and `GET` still returns the record naming
/// them. The answered request then accepts the settled record — the chosen
/// direction kept, the deleted ones pruned without their rows being re-checked.
/// Refusals, each the accepted scaffolding plus one change: a session from
/// another task (`400`), a record on a question request (`400`), a record that
/// revives a pruned direction (`409`), and, once answered, a record that keeps a
/// direction the answer excluded (`400`).
///
/// @tag fanout
/// @tag ah-rest-server
/// @spec specs/Agent-Feedback.md
/// @spec specs/Design-First-Product-Development.md
#[tokio::test]
async fn test_the_exploration_record_outlives_its_sessions_and_refuses_contradictions()
-> anyhow::Result<()> {
    let mut log = TestLog::new("record-outlives-sessions");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let server = start_server(temp.path()).await?;
    let http = reqwest::Client::new();
    let api = |path: &str| format!("{}/api/v1{path}", server.base_url);

    let (task_id, sessions) = create_task(&server, &workspace, 4).await?;
    let (_, strangers) = create_task(&server, &workspace, 1).await?;
    let (solo, team, family, narrowed) = (&sessions[0], &sessions[1], &sessions[2], &sessions[3]);

    let (status, created) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "options",
            "question": "Who is it for?",
            "sessionId": narrowed,
            "options": [
                { "id": "solo", "label": "Individuals" },
                { "id": "team", "label": "Teams" },
                { "id": "family", "label": "Families" },
                { "id": "school", "label": "Schools" }
            ]
        })),
        &mut log,
        "create",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let fid = created["id"].as_str().expect("feedback id").to_string();
    let explore_url = api(&format!("/tasks/{task_id}/feedback/{fid}/exploration"));

    // --- Accepted: the pending record. ----------------------------------------
    let pending = exploration(&[
        ("solo", Some(solo), "exploring"),
        ("family", Some(family), "exploring"),
        ("team", None, "queued"),
    ]);
    let (status, body) = send(http.put(&explore_url).json(&pending), &mut log, "pending").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["exploration"], pending);

    // --- Refusals against the pending request. --------------------------------
    // A new answer naming another task's session.
    let stranger = exploration(&[
        ("solo", Some(solo), "exploring"),
        ("family", Some(family), "exploring"),
        ("team", None, "queued"),
        ("school", Some(&strangers[0]), "pruned"),
    ]);
    let (status, body) = send(http.put(&explore_url).json(&stranger), &mut log, "stranger").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("not a session of task"), "{body}");

    let (status, question) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback"))).json(&json!({
            "type": "question",
            "question": "Anything else?",
            "sessionId": narrowed,
        })),
        &mut log,
        "create question",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{question}");
    let question_url = api(&format!(
        "/tasks/{task_id}/feedback/{}/exploration",
        question["id"].as_str().unwrap()
    ));
    let (status, body) = send(http.put(&question_url).json(&pending), &mut log, "question").await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // --- Pruning deletes the sessions; the record outlives them. ---------------
    let pruned_family = exploration(&[
        ("solo", Some(solo), "exploring"),
        ("family", Some(family), "pruned"),
        ("team", None, "queued"),
    ]);
    let (status, body) = send(
        http.put(&explore_url).json(&pruned_family),
        &mut log,
        "prune family",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    for session in [solo, family] {
        let (status, body) = send(
            http.delete(api(&format!("/sessions/{session}"))),
            &mut log,
            "delete",
        )
        .await?;
        assert!(status.is_success(), "deleting {session}: {status} {body}");
    }
    let (status, read) = send(
        http.get(api(&format!("/tasks/{task_id}/feedback/{fid}"))),
        &mut log,
        "read after delete",
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        read["exploration"], pruned_family,
        "the record must still name the sessions it was written with after they are gone"
    );

    let revived = exploration(&[
        ("solo", Some(solo), "exploring"),
        ("family", Some(family), "exploring"),
        ("team", None, "queued"),
    ]);
    let (status, body) = send(http.put(&explore_url).json(&revived), &mut log, "revive").await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("pruning is final"), "{body}");

    // --- The answer settles it. ----------------------------------------------
    let (status, body) = send(
        http.post(api(&format!("/tasks/{task_id}/feedback/{fid}/respond")))
            .json(&json!({ "response": { "selectedOptions": ["team"] } })),
        &mut log,
        "respond",
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let kept_excluded = exploration(&[
        ("solo", Some(solo), "kept"),
        ("family", Some(family), "pruned"),
        ("team", Some(team), "kept"),
    ]);
    let (status, body) = send(
        http.put(&explore_url).json(&kept_excluded),
        &mut log,
        "keep excluded",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("excluded it"), "{body}");

    // `solo` is newly pruned and its row is gone. It was recorded on the stored
    // exploration, so it is not re-checked; `team` and the session continuing
    // it under the narrowed brief are new and are.
    let mut settled = exploration(&[
        ("solo", Some(solo), "pruned"),
        ("family", Some(family), "pruned"),
        ("team", Some(team), "kept"),
    ]);
    let mut stranger_continuation = settled.clone();
    stranger_continuation["answers"][2]["continuationId"] = json!(strangers[0]);
    let (status, body) = send(
        http.put(&explore_url).json(&stranger_continuation),
        &mut log,
        "stranger continuation",
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    settled["answers"][2]["continuationId"] = json!(narrowed);
    let (status, body) = send(http.put(&explore_url).json(&settled), &mut log, "settled").await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "answered");
    assert_eq!(body["exploration"], settled);

    server.stop().await;
    Ok(())
}
