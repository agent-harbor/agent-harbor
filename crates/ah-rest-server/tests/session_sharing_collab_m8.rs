// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M8** — Collaborative Driving REST e2e tests.
//!
//! These exercise the real handler stack against an in-memory
//! `DefaultServerDependencies` (real `DatabaseSessionStore` + real `share_grants`
//! table via the sqlx migration): the owner mints a **drive** grant, a grantee
//! opens the link and steers the agent through the M0 attributed-delivery path
//! (`Session::deliver_as`), and the co-driver's message reaches the live agent
//! framed `[from: Bob (guest)]` and is recorded. Only the live-delivery backend
//! (the structured-prompt `TaskController`) is a recording test double so the test
//! can observe that a co-driver message actually reaches the agent path.
//!
//! Verifies:
//! - `e2e_co_driver_message_reaches_agent_attributed`
//! - `test_co_driver_messages_delivered_in_order`
//! - `test_drive_requires_task_steer_grant`
//! - `test_owner_downgrade_removes_drive_capability`
//!
//! @tag session-sharing
//! @tag multi-participant
//! @tag e2e
//! @spec specs/Session-Sharing.md
//! @spec milestones/Session-Sharing.milestones.org

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_rest_api_contract::sharing::MintShareRequest;
use ah_rest_api_contract::{
    CreateTaskRequest, DowngradeParticipantRequest, OutputConfig, PromptFrom, RepoConfig, RepoMode,
    RuntimeConfig, RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::running_agent::{RunningAgentInputRequest, post_input};
use ah_rest_server::handlers::sessions::downgrade_session_participant;
use ah_rest_server::handlers::sharing::{
    DriveMessageRequest, drive_shared, join_shared_drive, mint_share,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_running_agent::AgentInput;
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use serde_json::Value;

/// A recording live-delivery backend: captures every structured prompt per
/// session id so the test can prove a co-driver message actually reached the
/// agent-delivery path, and in what order.
#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
}

impl RecordingController {
    fn injected_for(&self, session_id: &str) -> Vec<String> {
        self.injected.lock().unwrap().get(session_id).cloned().unwrap_or_default()
    }
}

#[async_trait]
impl TaskController for RecordingController {
    async fn stop_task(&self, _session_id: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn resume_task(&self, _session_id: &str) -> anyhow::Result<()> {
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
        prompt: "collaborative driving".into(),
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
        manager: None,
        extensions: None,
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

/// Build an in-memory AppState with a recording live-delivery controller and a
/// [`StubGranteeResolver`] the test configures to the grantee authority it needs
/// (org-context M3 S4: authority is resolved server-side — never from a header).
/// The stub defaults to `owner` (unrestricted, holds `task.steer`), so the owner
/// mints and a full driver drives; a test caps a grantee via `stub.set_authority`.
async fn build_state() -> (AppState, Arc<RecordingController>, Arc<StubGranteeResolver>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    // Read-only deps: no real task executor races these synthetic sessions.
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let stub = Arc::new(StubGranteeResolver::owner());
    state.grantee_resolver = stub.clone();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller, stub)
}

async fn create_running_session(state: &AppState) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// Mint a share grant for the session (owner authority via default headers) and
/// return the opaque token.
async fn mint_grant(state: &AppState, session_id: &str, body: Value) -> String {
    let req: MintShareRequest = serde_json::from_value(body).expect("mint request");
    let (status, Json(resp)) = mint_share(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
        Extension(RequestPrincipal(None)),
        HeaderMap::new(),
        Json(req),
    )
    .await
    .expect("mint");
    assert_eq!(status, StatusCode::CREATED, "owner may mint a drive grant");
    resp["token"].as_str().expect("token").to_string()
}

/// The attribution header for a grantee action (`x-ah-user-id` only — authority
/// is resolved server-side by the stub, not from any header).
fn actor_headers(user_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    headers
}

fn st_query(token: &str) -> HashMap<String, String> {
    HashMap::from([("st".to_string(), token.to_string())])
}

async fn drive(
    state: &AppState,
    session_id: &str,
    token: &str,
    headers: HeaderMap,
    message: &str,
    display_name: Option<&str>,
) -> Result<
    axum::Json<ah_rest_server::handlers::sharing::DriveMessageResponse>,
    ah_rest_server::error::ServerError,
> {
    drive_shared(
        State(state.clone()),
        Path(session_id.to_string()),
        Query(st_query(token)),
        Extension(RequestPrincipal(None)),
        headers,
        Json(DriveMessageRequest {
            message: message.to_string(),
            display_name: display_name.map(str::to_string),
        }),
    )
    .await
}

/// A collaborator's message is delivered to the live agent with a
/// `[from: Bob (guest)]` header and recorded in the session — over the real
/// drive path (`/join` + `/drive`) and `Session::deliver_as`.
#[tokio::test]
async fn e2e_co_driver_message_reaches_agent_attributed() {
    let (state, controller, _stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    // Bob opens the drive link (authenticated, holds task.steer) → joins the
    // roster as a Collaborator and the join announcement is emitted.
    let Json(join) = join_shared_drive(
        State(state.clone()),
        Path(session_id.clone()),
        Query({
            let mut q = st_query(&token);
            q.insert("displayName".into(), "Bob".into());
            q
        }),
        Extension(RequestPrincipal(None)),
        actor_headers("bob"),
    )
    .await
    .expect("join");
    assert!(join.joined, "opening a drive link joins the roster");
    assert!(
        join.announcement.contains("Bob") && join.announcement.contains("joined"),
        "a join announcement names the co-driver: {}",
        join.announcement
    );

    // Bob steers the agent.
    let Json(resp) = drive(
        &state,
        &session_id,
        &token,
        actor_headers("bob"),
        "please cover the empty-input case",
        Some("Bob"),
    )
    .await
    .expect("drive");
    assert!(resp.accepted);
    assert_eq!(resp.attribution, "[from: Bob (guest)]");

    // The framed message reached the live agent-delivery path.
    let injected = controller.injected_for(&session_id);
    assert!(
        injected.iter().any(|m| m.contains("[from: Bob (guest)]")
            && m.contains("please cover the empty-input case")),
        "co-driver message must reach the agent framed [from: Bob (guest)]; got {injected:?}"
    );

    // ... and it is recorded on the session's durable history.
    let events = state.session_store.get_session_events(&session_id).await.unwrap();
    assert!(
        events.iter().any(|e| matches!(e, SessionEvent::UserInput(input)
            if String::from_utf8_lossy(&input.content).contains("[from: Bob (guest)]")
                && String::from_utf8_lossy(&input.content)
                    .contains("please cover the empty-input case"))),
        "the attributed co-driver message must be recorded in the session"
    );
    // The join announcement is recorded as a context injection.
    assert!(
        events.iter().any(|e| matches!(e, SessionEvent::ContextInjection(ci)
            if String::from_utf8_lossy(&ci.text).contains("Bob"))),
        "the join announcement must be recorded"
    );
}

/// Concurrent owner and collaborator messages are queued and delivered in order,
/// each attributed.
#[tokio::test]
async fn test_co_driver_messages_delivered_in_order() {
    let (state, controller, _stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    // Interleave: owner → collaborator → owner. Each goes through the durable
    // inbox / deliver_as, so the agent sees an ordered, attributed conversation.
    let owner_from = PromptFrom {
        kind: Some("owner".into()),
        on_behalf_of: None,
        display_name: Some("Alice".into()),
    };
    let owner_input = |text: &str| RunningAgentInputRequest {
        input: AgentInput::Prompt(text.to_string()),
        from: Some(owner_from.clone()),
    };

    let _ = post_input(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(owner_input("start the parser refactor")),
    )
    .await
    .expect("owner 1");

    let _ = drive(
        &state,
        &session_id,
        &token,
        actor_headers("bob"),
        "and cover the empty-input case",
        Some("Bob"),
    )
    .await
    .expect("bob");

    let _ = post_input(
        Extension(TenantContext::default()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(owner_input("then run the tests")),
    )
    .await
    .expect("owner 2");

    let injected = controller.injected_for(&session_id);
    assert_eq!(
        injected.len(),
        3,
        "three ordered deliveries; got {injected:?}"
    );

    // Order preserved: owner, then collaborator, then owner.
    let p1 = injected[0].find("parser refactor").expect("owner-1 body");
    let p2 = injected[1].find("empty-input").expect("collaborator body");
    let p3 = injected[2].find("run the tests").expect("owner-2 body");
    assert!(p1 < injected[0].len() && p2 < injected[1].len() && p3 < injected[2].len());

    // Each is attributed to its sender.
    assert!(
        injected[0].contains("(owner)"),
        "owner msg attributed: {}",
        injected[0]
    );
    assert!(
        injected[1].contains("[from: Bob (guest)]"),
        "collaborator msg attributed: {}",
        injected[1]
    );
    assert!(
        injected[2].contains("(owner)"),
        "owner msg attributed: {}",
        injected[2]
    );
}

/// A drive-link grantee lacking org-context `task.steer` cannot steer directly;
/// a grantee holding it can.
#[tokio::test]
async fn test_drive_requires_task_steer_grant() {
    let (state, _controller, stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    // Grantee WITHOUT task.steer (resolved server-side) → drive input is refused
    // (capped at suggest). The `x-ah-*` attribution header cannot self-certify it.
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));
    let err = drive(
        &state,
        &session_id,
        &token,
        actor_headers("carol"),
        "let me steer",
        Some("Carol"),
    )
    .await
    .expect_err("a grantee lacking task.steer may not steer directly");
    assert!(
        matches!(err, ah_rest_server::error::ServerError::Forbidden(_)),
        "drive without task.steer is forbidden; got {err:?}"
    );

    // Grantee WITH task.steer → drive succeeds.
    stub.set_authority(StubGranteeResolver::authenticated_authority(true));
    let Json(resp) = drive(
        &state,
        &session_id,
        &token,
        actor_headers("dave"),
        "let me steer",
        Some("Dave"),
    )
    .await
    .expect("a grantee holding task.steer may steer");
    assert!(resp.accepted);
    assert_eq!(resp.attribution, "[from: Dave (guest)]");
}

/// After the owner downgrades a driver, that participant's further messages are
/// rejected as drive input.
#[tokio::test]
async fn test_owner_downgrade_removes_drive_capability() {
    let (state, _controller, _stub) = build_state().await;
    let session_id = create_running_session(&state).await;

    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    // Bob steers once successfully (joins the roster + delivers).
    let _ = drive(
        &state,
        &session_id,
        &token,
        actor_headers("bob"),
        "first steering message",
        Some("Bob"),
    )
    .await
    .expect("first drive succeeds");

    // The owner downgrades Bob via the M7 Manage-panel participant PATCH.
    let _ = downgrade_session_participant(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path((session_id.clone(), "bob".to_string())),
        HeaderMap::new(),
        Some(Json(DowngradeParticipantRequest::default())),
    )
    .await
    .expect("downgrade");

    // Bob's further drive input is now rejected.
    let err = drive(
        &state,
        &session_id,
        &token,
        actor_headers("bob"),
        "second steering message",
        Some("Bob"),
    )
    .await
    .expect_err("a downgraded driver may no longer steer");
    assert!(
        matches!(err, ah_rest_server::error::ServerError::Forbidden(_)),
        "post-downgrade drive is forbidden; got {err:?}"
    );
}
