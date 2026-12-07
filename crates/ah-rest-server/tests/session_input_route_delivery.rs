// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M1** higher-layer verification: the
//! `POST /api/v1/sessions/{id}/input` route dispatches through the unified
//! [`ah_running_agent::Session::deliver`] entry point — reaching the live agent
//! when the session is `Live`, or resuming the session and delivering the
//! queued message when it is `Dormant` — instead of merely logging the request.
//!
//! This exercises the real handler stack: the `post_input` handler, the real
//! `DatabaseSessionStore` (durable history), and the real REST-side delivery
//! wiring in `session_delivery.rs`. Only the live-delivery backend (the
//! recorder-socket `TaskController`) is a recording test double, so the test
//! can observe that a live message actually reaches the agent path.
//!
//! Validates `specs/Session-Lifecycle.md` (§Unified Delivery) and the M1
//! milestone in `milestones/Session-Lifecycle.milestones.org`.
//!
//! @tag session-lifecycle
//! @tag integration
//! @spec specs/Session-Lifecycle.md

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::handlers::running_agent::{RunningAgentInputRequest, post_input};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::models::SessionStore;
use ah_rest_server::state::AppState;
use ah_running_agent::AgentInput;
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::{Extension, Json};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// A recording live-delivery backend: captures every `inject_message` per
/// session id so the test can prove a live-path message actually reached the
/// agent-delivery path.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
    resumed: Mutex<Vec<String>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }

    fn resumed(&self) -> Vec<String> {
        self.resumed.lock().unwrap().clone()
    }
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
    async fn inject_message(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
    async fn structured_prompt_ready(&self, _session_id: &str) -> bool {
        true
    }
    async fn send_prompt(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<(), ah_core::structured_prompt::StructuredPromptDeliveryError> {
        self.injected
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_default()
            .push(message.to_string());
        Ok(())
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "initial".into(),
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
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// Build an in-memory AppState with a recording live-delivery controller.
///
/// `DefaultServerDependencies` gives a real `DatabaseSessionStore` + full
/// `AppState`; we replace only the live-delivery backend with a recorder so the
/// test can observe that a live message actually reaches the agent path.
async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    // This test exercises the `/sessions/{id}/input` handler and injects its
    // own `TaskController`. Starting the real task executor would race these
    // synthetic sessions under full-workspace load and can mark them failed
    // before the input route is called.
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

/// Set a persisted session to `status`.
async fn set_status(store: &Arc<dyn SessionStore>, session_id: &str, status: SessionStatus) {
    let mut internal = store.get_session(session_id).await.unwrap().expect("session exists");
    internal.session.status = status;
    store.update_session(session_id, &internal).await.unwrap();
}

/// A `Live` session's `/input` prompt reaches the agent-delivery path AND is
/// persisted to the durable history — not merely logged.
#[tokio::test]
async fn e2e_input_route_dispatches_through_session_live() {
    let (state, controller) = build_state().await;
    let store = state.session_store.clone();

    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    set_status(&store, &session_id, SessionStatus::Running).await;

    let events_before = store.get_session_events(&session_id).await.unwrap().len();

    let resp = post_input(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(RunningAgentInputRequest {
            input: AgentInput::Prompt("live prompt".into()),
            from: None,
        }),
    )
    .await
    .expect("post_input");
    assert!(resp.0.accepted);

    // Reached the live agent-delivery path (recorder socket bridge).
    assert_eq!(
        controller.injected_for(&session_id),
        vec!["live prompt".to_string()],
        "a Live session's input must reach the agent-delivery path"
    );

    // Persisted to the durable history (survives process death), not just logged
    // as a "RunningAgent input received" envelope.
    let events_after = store.get_session_events(&session_id).await.unwrap();
    assert!(
        events_after.len() > events_before,
        "the delivered message must be persisted to the durable history"
    );
    assert!(
        events_after.iter().any(|e| matches!(e, SessionEvent::UserInput(input)
            if input.content == b"live prompt" && input.input_type == b"text")),
        "durable history must contain the delivered message, got: {events_after:?}"
    );
}

/// A `Dormant` (paused) session's `/input` prompt resumes the session and the
/// queued message is delivered into its history — not merely logged.
#[tokio::test]
async fn e2e_input_route_dispatches_through_session_dormant() {
    let mut log = FailureLog::new("session-input-route", "dormant-delivery");
    let (state, controller) = build_state().await;
    let store = state.session_store.clone();

    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    set_status(&store, &session_id, SessionStatus::Paused).await;
    assert_eq!(
        store.get_session(&session_id).await.unwrap().unwrap().session.status,
        SessionStatus::Paused
    );

    let resp = post_input(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(RunningAgentInputRequest {
            input: AgentInput::Prompt("resume me".into()),
            from: None,
        }),
    )
    .await
    .expect("post_input");
    log.record(format_args!("accepted={}", resp.0.accepted));
    assert!(resp.0.accepted);

    // The dormant session was resumed: its persisted status is now Running.
    let persisted_status = store.get_session(&session_id).await.unwrap().unwrap().session.status;
    log.record(format_args!("persisted_status={persisted_status:?}"));
    assert_eq!(
        persisted_status,
        SessionStatus::Running,
        "delivering to a Dormant session must resume it"
    );

    // The queued message was consumed by the resumed session and then persisted
    // after the lifecycle event that made the delivery possible.
    let events = store.get_session_events(&session_id).await.unwrap();
    log.record(format_args!("events={events:?}"));
    assert!(
        events.iter().any(|e| matches!(e, SessionEvent::UserInput(input)
            if input.content == b"resume me" && input.input_type == b"text")),
        "the resumed session must consume the queued message, got: {events:?}"
    );
    let resumed_event = events
        .iter()
        .position(|event| matches!(event, SessionEvent::SessionResumed(_)))
        .expect("dormant human delivery must persist SessionResumed");
    let delivered_message = events
        .iter()
        .position(|event| {
            matches!(event, SessionEvent::UserInput(input) if input.content == b"resume me")
        })
        .expect("dormant human delivery message");
    assert!(
        resumed_event < delivered_message,
        "resume lifecycle must precede its delivered message: {events:?}"
    );

    // This controller owns materialization, so the lifecycle route resumes it
    // first and then gives the new runtime the durable queued continuation.
    assert_eq!(
        controller.injected_for(&session_id),
        vec!["resume me".to_string()],
        "a controller-owned resume must consume the delivered continuation"
    );
    let resumed = controller.resumed();
    log.record(format_args!("controller_resumed={resumed:?}"));
    assert_eq!(resumed, vec![session_id]);
}
