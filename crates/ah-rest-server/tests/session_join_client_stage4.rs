// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session join` Stage 4 — the terminal joiner **composes and sends** input
//! over the rest-client, exercised against the live in-process rest-server
//! handlers over HTTP.
//!
//! S3 rendered every joined share read-only. S4 lets a `suggest` / `drive` grantee
//! drive the session from the TUI composer; this test proves the two network seams
//! the CLI's input-dispatch drains onto, via the exact [`RestClient`] calls
//! (`resolve_shared_as`, `join_shared`, `drive_shared`, `submit_suggestion`) the
//! CLI makes, each carrying an attribution-only [`GranteeIdentity`]:
//!
//! * **drive** — `join_shared` registers the joiner on the roster (`joined`, the
//!   announcement names them) and `drive_shared` DELIVERS the message to the live
//!   agent framed `[from: X (guest)]` (reuses the M8 attributed-delivery
//!   assertions). Authority is resolved server-side; against the single-user
//!   default the solo default authorizes drive — no `x-ah-*` header is sent.
//! * **suggest** — `submit_suggestion` ENQUEUES a proposal as `Pending` and it is
//!   NOT delivered to the agent until an owner approves (reuses the M9
//!   moderated-driving assertion).
//!
//! The delivery backend is a recording `TaskController` (as in M8/M9) so the test
//! can observe exactly what reaches — and does not reach — the agent path.
//!
//! @tag session-sharing session-join collab moderated e2e

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_rest_api_contract::sharing::{GranteeIdentity, MintShareRequest, ShareMode};
use ah_rest_api_contract::suggestions::SuggestionStatus;
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::handlers::sharing::mint_share;
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use common::acp::set_unique_socket_dir;
use serde_json::Value;
use serial_test::serial;

/// A recording live-delivery backend: captures every structured prompt per session
/// id so the test can prove exactly what reaches (and does NOT reach) the agent.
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
        prompt: "session join stage4".into(),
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

/// Spawn a real HTTP rest-server on `DefaultServerDependencies` (real in-memory
/// DB + `share_grants`) with a recording live-delivery controller, so the joiner
/// can be driven over the wire via [`RestClient`] while the test observes delivery.
async fn spawn_server() -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    AppState,
    Arc<RecordingController>,
) {
    let socket_dir = set_unique_socket_dir();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        database_path: ":memory:".to_string(),
        ..Default::default()
    };

    let mut state = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("deps")
        .into_state();
    // Org-context M3 S4: keep the production header-free `DefaultGranteeResolver`.
    // The joiner authenticates with the default (single-user) tenant and no
    // principal, so the solo default authorizes drive/suggest out of the box —
    // no `x-ah-*` authority header is (or can be) sent.
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bind = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle, socket_dir, state, controller)
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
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

/// Mint a share grant via the same endpoint the owner uses (owner authority via
/// default tenant context) and return the opaque token.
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
    assert_eq!(status, StatusCode::CREATED, "owner may mint the grant");
    resp["token"].as_str().expect("token").to_string()
}

/// A `drive` grantee, resolving with identity, joins the roster and steers the
/// agent over the rest-client; the message is delivered framed `[from: X (guest)]`.
#[tokio::test]
#[serial(m9_sse)]
async fn drive_joiner_registers_and_delivers_attributed() {
    let (base, handle, _sock, state, controller) = spawn_server().await;
    let session_id = create_running_session(&state).await;
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await;

    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    // `GranteeIdentity` now carries attribution only (`x-ah-user-id`); authority
    // comes from the server. Locally, the single-user solo default authorizes
    // drive without any identity header.
    let identity = GranteeIdentity::for_local_user("bob");

    // Even resolving the drive token WITHOUT any identity yields drive here: the
    // solo default (default tenant, no principal) authorizes it server-side. This
    // is the S4 behavior change — a client can no longer self-certify authority.
    let anon = client.resolve_shared(&session_id, &token, None).await.expect("anon resolve");
    assert_eq!(
        anon.mode,
        ShareMode::Drive,
        "the solo default authorizes drive server-side (no header needed)"
    );
    // Resolving WITH the attribution identity yields the same effective drive.
    let descriptor = client
        .resolve_shared_as(&session_id, &token, Some(ShareMode::Drive), Some(&identity))
        .await
        .expect("resolve with identity");
    assert_eq!(
        descriptor.mode,
        ShareMode::Drive,
        "resolving with the attribution identity yields drive"
    );

    // Register on the roster (the CLI does this BEFORE streaming for drive).
    let join = client.join_shared(&session_id, &token, &identity).await.expect("join");
    assert!(join.joined, "opening a drive link joins the roster");
    assert!(
        join.announcement.to_lowercase().contains("bob"),
        "the join announcement names the co-driver: {}",
        join.announcement
    );

    // Steer the agent — a composed prompt the CLI dispatch drains onto /drive.
    let resp = client
        .drive_shared(
            &session_id,
            &token,
            "please cover the empty-input case",
            Some("Bob"),
            &identity,
        )
        .await
        .expect("drive");
    assert!(resp.accepted, "the co-driver message is accepted");
    assert_eq!(resp.attribution, "[from: Bob (guest)]");

    // The framed message reached the live agent-delivery path.
    let injected = controller.injected_for(&session_id);
    assert!(
        injected.iter().any(|m| m.contains("[from: Bob (guest)]")
            && m.contains("please cover the empty-input case")),
        "co-driver message must reach the agent framed [from: Bob (guest)]; got {injected:?}"
    );

    handle.abort();
}

/// A `suggest` grantee's proposal is ENQUEUED as pending and NOT delivered to the
/// agent until an owner approves it.
#[tokio::test]
#[serial(m9_sse)]
async fn suggest_joiner_enqueues_pending_not_delivered() {
    let (base, handle, _sock, state, controller) = spawn_server().await;
    let session_id = create_running_session(&state).await;
    // No approval policy → `AlwaysHuman` default → proposals hold for approval.
    let token = mint_grant(
        &state,
        &session_id,
        serde_json::json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await;

    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");
    let identity = GranteeIdentity::for_local_user("carol");

    // Resolving the suggest token WITH the identity yields the effective suggest
    // capability — the descriptor.mode the CLI uses to enable the composer.
    let descriptor = client
        .resolve_shared_as(
            &session_id,
            &token,
            Some(ShareMode::Suggest),
            Some(&identity),
        )
        .await
        .expect("resolve with identity");
    assert_eq!(
        descriptor.mode,
        ShareMode::Suggest,
        "resolving a suggest token with identity yields suggest"
    );

    // The composed proposal the CLI dispatch drains onto /suggestions.
    let resp = client
        .submit_suggestion(&session_id, "rename the helper to parse_line", &identity)
        .await
        .expect("submit suggestion");
    assert!(
        !resp.auto_approved,
        "a proposal under the default hold-for-human policy is not auto-approved"
    );
    assert_eq!(
        resp.suggestion.status,
        SuggestionStatus::Pending,
        "the proposal is enqueued as pending"
    );

    // Nothing reached the agent — a pending proposal is not delivered.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "a pending proposal must never reach the agent until approved"
    );

    handle.abort();
}
