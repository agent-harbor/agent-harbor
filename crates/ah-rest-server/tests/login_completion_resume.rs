// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive-Login-Requests **M4** higher-layer verification: a login
//! request's `Pending → Completed` transition **fires the resume seam**.
//!
//! - `e2e_login_completion_resumes_parked_session`: a task-backed session parked
//!   on a login (Dormant/Paused, as `Session::await_login` leaves it) is resumed
//!   when its bound `LoginRequest` completes — the completion delivers a
//!   synthetic authenticated message through the unified
//!   [`ah_running_agent::Session::deliver`] entry point (mirroring
//!   `respond_to_feedback`), so the requester retries the provider call.
//! - `e2e_login_completion_unblocks_long_poll`: a task-less requester that has no
//!   bound session unblocks by observing the record reach `Completed` over the
//!   REST status resource (the M1 long-poll wait), with no session delivery.
//!
//! This exercises the real handler stack: the real `transition_login_request`
//! handler, the real `LoginRequestStore` (durable SQLite record), the real
//! `DatabaseSessionStore`, and the real REST-side delivery wiring in
//! `session_delivery.rs`. Only the live-delivery backend (`TaskController`) is a
//! recording double so the test can observe routing.
//!
//! @tag interactive-login-requests
//! @tag integration
//! @spec specs/Interactive-Login-Requests.md

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{CreateLoginRequestParams, LoginRequestStore, TenantContext};
use ah_rest_api_contract::{
    CreateTaskRequest, LoginStatus, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionStatus, TransitionLoginRequest,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::handlers::login::transition_login_request;
use ah_rest_server::models::SessionStore;
use ah_rest_server::state::AppState;
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::{Extension, Json};

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// A recording structured-delivery backend: captures every accepted prompt per
/// session id so the test can prove the resumed runtime consumed its
/// continuation.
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
async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    // Read-only deps: this test injects its own `TaskController` and drives the
    // login-transition handler directly; starting the real task executor would
    // race these synthetic sessions under load.
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
}

async fn set_status(store: &Arc<dyn SessionStore>, session_id: &str, status: SessionStatus) {
    let mut internal = store.get_session(session_id).await.unwrap().expect("session exists");
    internal.session.status = status;
    store.update_session(session_id, &internal).await.unwrap();
}

/// Create a durable `LoginRequest` bound to a session, returning its id string.
async fn create_login_request(
    state: &AppState,
    tenant: &TenantContext,
    provider: &str,
    session_id: Option<String>,
) -> String {
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    let record = store
        .create(&CreateLoginRequestParams {
            provider: provider.to_string(),
            task_id: None,
            session_id,
            owner: None,
            surface: None,
            profile_path: "/managed/profiles/gemini".to_string(),
            expires_at: None,
        })
        .await
        .expect("create login request");
    record.id.0.to_string()
}

/// Completion delivers through `Session::deliver`, resuming the parked session
/// which then retries the provider call. (M4: `e2e_login_completion_resumes_parked_session`)
#[tokio::test]
async fn e2e_login_completion_resumes_parked_session() {
    let mut log = FailureLog::new("login-completion-resume", "parked-session");
    let (state, controller) = build_state().await;
    let tenant = TenantContext::default();
    let store = state.session_store.clone();

    // A task-backed session parked on a login is Dormant/Paused — exactly the
    // state `Session::await_login` leaves it in.
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    set_status(&store, &session_id, SessionStatus::Paused).await;

    let login_id = create_login_request(&state, &tenant, "gemini", Some(session_id.clone())).await;

    // Complete the login through the REAL transition handler — the same path the
    // electron-side carry-gate drives once the automation profile re-verifies.
    let resp = transition_login_request(
        Extension(tenant.clone()),
        State(state.clone()),
        Path(login_id.clone()),
        Json(TransitionLoginRequest {
            status: LoginStatus::Completed,
        }),
    )
    .await
    .expect("transition");
    log.record(format_args!("transition_status={:?}", resp.0.status));
    assert_eq!(resp.0.status, LoginStatus::Completed);

    // The dormant, login-parked session was resumed by the completion delivery:
    // its persisted status is now Running.
    let persisted_status = store.get_session(&session_id).await.unwrap().unwrap().session.status;
    log.record(format_args!("persisted_status={persisted_status:?}"));
    assert_eq!(
        persisted_status,
        SessionStatus::Running,
        "completing the bound login request must resume the parked session"
    );

    // The synthetic authenticated message was consumed into the resumed
    // session's durable history (the resume path drains the inbox into history),
    // so the requester sees "login complete, retry the provider call".
    let events = store.get_session_events(&session_id).await.unwrap();
    log.record(format_args!("events={events:?}"));
    assert!(
        events.iter().any(|e| matches!(e, SessionEvent::Log(l)
            if String::from_utf8_lossy(&l.message).contains("Login to gemini completed"))),
        "the resumed session must consume the synthetic authenticated message, got: {events:?}"
    );

    // The dormant route resumes first, then hands the continuation to the newly
    // live structured consumer. The old request-local inbox must not be the
    // only place this message exists.
    assert_eq!(
        controller.injected_for(&session_id),
        vec![
            "Login to gemini completed; the automation profile is authenticated. Retry the provider call."
                .to_string()
        ],
        "the resumed runtime must consume the synthetic authenticated message"
    );
    let resumed = controller.resumed();
    log.record(format_args!("controller_resumed={resumed:?}"));
    assert_eq!(resumed, vec![session_id]);
}

/// A task-less `ah ask` waiting on the request unblocks when the request
/// completes. It has no bound session; it observes the record reach `Completed`
/// over the status resource (the M1 long-poll), and the completion transition
/// performs no session delivery. (M4: `e2e_login_completion_unblocks_long_poll`)
#[tokio::test]
async fn e2e_login_completion_unblocks_long_poll() {
    let (state, controller) = build_state().await;
    let tenant = TenantContext::default();

    // Task-less: no bound session (the bare `ah ask` shape).
    let login_id = create_login_request(&state, &tenant, "gemini", None).await;

    // The long-poll observes Pending until completion.
    let store = LoginRequestStore::new(state.db.as_ref(), &tenant);
    let before = store
        .get(ah_local_db::LoginRequestId(login_id.parse().unwrap()))
        .await
        .unwrap()
        .expect("record");
    assert!(before.is_pending(), "request starts Pending");

    let resp = transition_login_request(
        Extension(tenant.clone()),
        State(state.clone()),
        Path(login_id.clone()),
        Json(TransitionLoginRequest {
            status: LoginStatus::Completed,
        }),
    )
    .await
    .expect("transition");
    assert_eq!(resp.0.status, LoginStatus::Completed);

    // The long-poll now observes Completed and unblocks (the requester retries).
    let after = store
        .get(ah_local_db::LoginRequestId(login_id.parse().unwrap()))
        .await
        .unwrap()
        .expect("record");
    assert_eq!(after.status, ah_local_db::LoginStatus::Completed);
    assert!(
        after.completed_at.is_some(),
        "completion stamps completed_at"
    );

    // No session delivery happened (there is no bound session).
    assert!(
        controller.injected.lock().unwrap().is_empty(),
        "a task-less login completion performs no session delivery"
    );
}
