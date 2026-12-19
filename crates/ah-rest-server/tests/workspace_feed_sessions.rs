// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP17: the workspace feed's session producer (`specs/Coordinator-Agent.md`
//! § "What it is fed").
//!
//! A real REST server (`DefaultServerDependencies`, a file-backed SQLite
//! database, the real `DatabaseSessionStore`) serves the workspace catalog,
//! `POST /api/v1/tasks` and `POST /api/v1/sessions/{id}/input`. A task created
//! for an enrolled workspace yields a session; the session's lifecycle is
//! recorded through the two paths the server records lifecycle events on: the
//! session store (start, park and end, as the recorder's event stream reaches
//! it) and the durable delivery journal (the resume a delivered message causes
//! on a parked session).
//!
//! # Mocks
//!
//! One stand-in, justified: the `TaskController` that would materialize the
//! agent process for a resumed session records the call instead. Running a
//! real agent would add nothing to what is tested here — that the server's own
//! records reach the workspace log — and the resume itself, its journal entry
//! and its `session_resumed` event are produced by the server's real delivery
//! code. The PostgreSQL behaviour of the same producer is covered at the store
//! level by `ah-local-db`'s `workspace_feed` tests.

#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::workspace_feed::kinds;
use ah_local_db::{DEFAULT_TENANT_ID, FeedClass, WorkspaceCatalog, WorkspaceFeedStore};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEndOutcome, SessionEvent, SessionStatus, WorkspaceConfig,
};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use failure_log::FailureLog;

/// Records what the server asks of the agent-process backend.
#[derive(Default)]
struct RecordingController {
    resumed: Mutex<Vec<String>>,
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, session_id: &str) -> anyhow::Result<()> {
        self.resumed.lock().unwrap().push(session_id.to_string());
        Ok(())
    }
    async fn inject_message(&self, _session_id: &str, _message: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        _session_id: &str,
        _message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        Ok(())
    }
}

fn task_request(workspace: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        priority: None,
        origin_front_end: None,
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "work".into(),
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
        workspace: Some(WorkspaceConfig {
            id: Some(workspace.to_string()),
            snapshot_preference: Vec::new(),
        }),
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".into(),
            },
            model: "sonnet".into(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("sonnet".into()),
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
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// A real session's start, park, resume and end appear in the workspace log in
/// order with the session ID.
#[tokio::test]
async fn e2e_feed_session_events_mirrored() {
    let mut log = FailureLog::new("workspace-feed", "e2e_feed_session_events_mirrored");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        database_path: dir.path().join("server.sqlite").display().to_string(),
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());

    // An enrolled workspace of the catalog (organization level, which is what
    // a single-tenant server's callers belong to).
    let workspace = ah_core::workspace::WorkspaceUid::generate().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    WorkspaceCatalog::create(tx.as_mut(), DEFAULT_TENANT_ID, None, &workspace, "feed")
        .await
        .expect("catalog row");
    tx.commit().await.expect("commit");

    let server = Server::with_state(state.config.clone(), state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let serving = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("client");

    let response = client
        .post(format!("{base}/api/v1/tasks"))
        .json(&task_request(&workspace))
        .send()
        .await
        .expect("create task");
    let status = response.status();
    let body = response.text().await.expect("body");
    log.record(format_args!("create task: {status} {body}"));
    assert!(status.is_success(), "task creation failed: {status} {body}");
    let created: CreateTaskResponse = serde_json::from_str(&body).expect("task response");
    let session = created.session_ids.first().cloned().expect("one session");

    let store = state.session_store.clone();
    // Start and park, as the recorder's event stream reaches the session store.
    store
        .add_session_event(&session, SessionEvent::session_started(now_ms()))
        .await
        .unwrap();
    store
        .add_session_event(
            &session,
            SessionEvent::session_awaiting_input("fr-1", now_ms()),
        )
        .await
        .unwrap();
    let mut parked = store.get_session(&session).await.unwrap().expect("session");
    parked.session.status = SessionStatus::Paused;
    store.update_session(&session, &parked).await.unwrap();

    // Resume: a message delivered to the parked session through the REST
    // route; the server's delivery journal records the resume.
    let response = client
        .post(format!("{base}/api/v1/sessions/{session}/input"))
        .json(&serde_json::json!({ "kind": "prompt", "payload": "continue" }))
        .send()
        .await
        .expect("deliver input");
    let status = response.status();
    let body = response.text().await.expect("body");
    log.record(format_args!("input: {status} {body}"));
    assert!(status.is_success(), "delivery failed: {status} {body}");
    assert_eq!(
        controller.resumed.lock().unwrap().clone(),
        vec![session.clone()]
    );

    // End, as the recorder reports the outcome.
    store
        .add_session_event(
            &session,
            SessionEvent::session_ended(SessionEndOutcome::Completed, now_ms()),
        )
        .await
        .unwrap();

    let events = WorkspaceFeedStore::new(state.db.pool())
        .read_after(DEFAULT_TENANT_ID, &workspace, 0, 100)
        .await
        .expect("read the workspace log");
    log.record(format_args!("{events:#?}"));
    let observed: Vec<(&str, Option<&str>)> = events
        .iter()
        .map(|event| (event.kind.as_str(), event.artifact.session_id.as_deref()))
        .collect();
    assert_eq!(
        observed,
        vec![
            (kinds::SESSION_STARTED, Some(session.as_str())),
            (kinds::SESSION_AWAITING_INPUT, Some(session.as_str())),
            (kinds::SESSION_RESUMED, Some(session.as_str())),
            (kinds::SESSION_ENDED, Some(session.as_str())),
        ],
        "the lifecycle reaches the workspace log in order"
    );
    assert!(events.iter().all(|event| event.class == FeedClass::Session));
    assert_eq!(
        events[3]
            .payload
            .as_ref()
            .and_then(|p| p.get("outcome"))
            .and_then(|o| o.as_str()),
        Some("completed")
    );
    assert_eq!(
        events.iter().map(|event| event.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    serving.abort();
    let _ = serving.await;
}
