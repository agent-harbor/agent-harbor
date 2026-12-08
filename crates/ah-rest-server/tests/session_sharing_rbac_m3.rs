// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Org-Context RBAC **M3** — the security invariant the milestone exists to
//! prove: share authorization is derived **server-side** from the caller's
//! resolved principal + the workspace `.agents/config.toml` (and, for the
//! single-user OSS default, the solo default). A client can NOT self-certify its
//! authority through a request header.
//!
//! Three tests:
//!
//! 1. `client_cannot_self_certify_task_steer_over_http` — over the REAL HTTP
//!    router, a `POST /shared/{id}/drive?st=` carrying `x-ah-task-steer: true`
//!    (+ friends), but resolved to a grantee WITHOUT `task.steer`, is capped at
//!    suggest (403). The malicious header never reaches a handler and is ignored.
//! 2. `unauthenticated_single_user_still_drives_and_mints` — the default tenant
//!    with no principal mints a drive grant and drives it (the solo default is
//!    preserved: an out-of-box single-user install keeps working).
//! 3. `authenticated_non_owner_cannot_mint` — an authenticated principal whose
//!    org role lacks `task.steer` (a `Viewer`) is refused minting (403), with no
//!    fail-open to `Owner`.
//!
//! @tag session-sharing org-context rbac security e2e

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::TenantContext;
use ah_rest_api_contract::sharing::{MintShareRequest, ShareMode};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionStatus,
};
use ah_rest_server::auth::Claims;
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::grantee_resolver::StubGranteeResolver;
use ah_rest_server::handlers::sharing::{
    DriveMessageRequest, drive_shared, join_shared_drive, mint_share,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use common::acp::set_unique_socket_dir;
use serde_json::Value;

/// A recording live-delivery backend so a drive can be observed reaching the
/// agent path (test 2).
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
        prompt: "org-context rbac".into(),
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

/// A read-only in-memory AppState with a recording delivery controller.
async fn build_state() -> (AppState, Arc<RecordingController>) {
    let config = ServerConfig {
        database_path: ":memory:".to_string(),
        ..Default::default()
    };
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());
    (state, controller)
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

/// A running session whose workspace mount path is `root`, so the resolver loads
/// `root/.agents/config.toml`.
async fn create_session_with_workspace(state: &AppState, root: &std::path::Path) -> String {
    let store = state.session_store.clone();
    let ids = store.create_session(&make_task_request()).await.expect("create");
    let session_id = ids.first().cloned().expect("id");
    let mut internal = store.get_session(&session_id).await.unwrap().expect("session exists");
    internal.session.status = SessionStatus::Running;
    internal.session.workspace.mount_path = root.to_string_lossy().to_string();
    store.update_session(&session_id, &internal).await.unwrap();
    session_id
}

/// Write a `.agents/config.toml` under `root`.
fn write_org(root: &std::path::Path, toml: &str) {
    // CFG4: the production resolver reads the merged **configuration** (org/team
    // fragment + in-tree `[org]` sections), not a standalone org file.
    // Materialize the legacy `ah.org-context.v1` fixture text
    // as in-tree `[org]` config at `<root>/.agents/config.toml` via the CFG4
    // migration tool, so the resolver derives authority from configuration.
    let config = ah_org_context::migrate_org_toml_to_config(toml)
        .expect("migrate legacy org fixture to [org] config sections");
    let dir = root.join(".agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), config).unwrap();
}

/// An authenticated principal whose `sub` matches an `ah_user_ids` entry.
fn principal(sub: &str) -> RequestPrincipal {
    RequestPrincipal(Some(Claims {
        sub: sub.to_string(),
        exp: 9_999_999_999,
        iss: None,
        aud: None,
        org_id: None,
        project_id: None,
        roles: vec![],
        active_team_id: None,
    }))
}

/// Mint a grant via the handler under `tenant` + `principal`. Returns the result
/// so the caller can assert success or a 403.
async fn mint(
    state: &AppState,
    tenant: TenantContext,
    principal: RequestPrincipal,
    session_id: &str,
    body: Value,
) -> Result<String, ah_rest_server::error::ServerError> {
    let req: MintShareRequest = serde_json::from_value(body).expect("mint request");
    let (status, Json(resp)) = mint_share(
        Extension(tenant),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
        Extension(principal),
        HeaderMap::new(),
        Json(req),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok(resp["token"].as_str().expect("token").to_string())
}

const ORG_READER: &str = r#"
schema = "ah.org-context.v1"

[[roles]]
id = "reader"
grants = ["task.create"]

[[people]]
id = "rita"
roles = ["reader"]
ah_user_ids = ["acct-rita"]
"#;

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

/// (1) A client cannot self-certify `task.steer`. Over the REAL HTTP router, a
/// drive request carrying `x-ah-task-steer: true` (+ friends) is capped at
/// suggest (403) because the server-side resolver resolves the grantee to an
/// authority WITHOUT `task.steer`. The header never reaches a handler param.
#[tokio::test]
async fn client_cannot_self_certify_task_steer_over_http() {
    let _sock = set_unique_socket_dir();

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
    // The stub stands in for the server-side resolver. It starts as `owner`
    // (so the owner mints the drive grant), then is flipped to a grantee that is
    // authenticated + bound but LACKS task.steer — exactly what a resolved
    // principal whose org role lacks it would yield.
    let stub = Arc::new(StubGranteeResolver::owner());
    state.grantee_resolver = stub.clone();
    let controller = Arc::new(RecordingController::default());
    state.task_controller = Some(controller.clone());

    let session_id = create_running_session(&state).await;
    let token = mint(
        &state,
        TenantContext::default(),
        RequestPrincipal(None),
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await
    .expect("owner mints the drive grant");

    // Now the caller is a grantee WITHOUT task.steer (resolved server-side).
    stub.set_authority(StubGranteeResolver::authenticated_authority(false));

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let base = format!("http://{}", addr);
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });
    wait_for_health(&base).await;

    // The malicious request: it SHOUTS `x-ah-task-steer: true` (+ authenticated /
    // bound) and supplies an attribution id — but the server ignores every
    // authority header and derives the capability from its own resolver.
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "{}/api/v1/shared/{}/drive?st={}",
            base, session_id, token
        ))
        .header("x-ah-user-id", "carol")
        .header("x-ah-task-steer", "true")
        .header("x-ah-authenticated", "true")
        .header("x-ah-bound-identity", "true")
        .json(&serde_json::json!({ "message": "let me steer directly" }))
        .send()
        .await
        .expect("drive request");

    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a client that self-certifies task.steer via headers must still be capped at suggest (403)"
    );
    // And nothing reached the agent — the drive was refused, not delivered.
    assert!(
        controller.injected_for(&session_id).is_empty(),
        "the self-certified drive must NOT reach the agent"
    );

    handle.abort();
}

/// (2) The unauthenticated single-user default still mints AND drives — the solo
/// default is preserved so an out-of-box install keeps working with no org.toml
/// and no principal.
#[tokio::test]
async fn unauthenticated_single_user_still_drives_and_mints() {
    let (state, controller) = build_state().await;
    let session_id = create_running_session(&state).await;

    // Mint succeeds under the solo default (default tenant, no principal → owner).
    let token = mint(
        &state,
        TenantContext::default(),
        RequestPrincipal(None),
        &session_id,
        serde_json::json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await
    .expect("solo default mints a drive grant");

    // Join the drive link (solo default holds task.steer → drive authorized).
    let params = HashMap::from([("st".to_string(), token.clone())]);
    let Json(join) = join_shared_drive(
        State(state.clone()),
        Path(session_id.clone()),
        Query(params.clone()),
        Extension(RequestPrincipal(None)),
        {
            let mut h = HeaderMap::new();
            h.insert("x-ah-user-id", "solo".parse().unwrap());
            h
        },
    )
    .await
    .expect("solo default joins the drive roster");
    assert_eq!(join.mode, ShareMode::Drive, "the solo default drives");

    // And steering is delivered to the agent.
    let Json(resp) = drive_shared(
        State(state.clone()),
        Path(session_id.clone()),
        Query(params),
        Extension(RequestPrincipal(None)),
        {
            let mut h = HeaderMap::new();
            h.insert("x-ah-user-id", "solo".parse().unwrap());
            h
        },
        Json(DriveMessageRequest {
            message: "run the tests".to_string(),
            display_name: Some("Solo".to_string()),
        }),
    )
    .await
    .expect("solo default steers the agent");
    assert!(resp.accepted);
    assert!(
        controller.injected_for(&session_id).iter().any(|m| m.contains("run the tests")),
        "the solo default's drive reaches the agent"
    );
}

/// (3) An authenticated principal whose org role lacks `task.steer` is a
/// `Viewer` and cannot mint — no fail-open to `Owner`.
#[tokio::test]
async fn authenticated_non_owner_cannot_mint() {
    let dir = tempfile::tempdir().unwrap();
    write_org(dir.path(), ORG_READER);
    let (state, _controller) = build_state().await;
    let session_id = create_session_with_workspace(&state, dir.path()).await;

    // Rita is a `reader` (holds only task.create) → resolved to a Viewer who may
    // not mint. The authenticated principal + org.toml is the sole authority.
    let denied = mint(
        &state,
        TenantContext::default(),
        principal("acct-rita"),
        &session_id,
        serde_json::json!({ "mode": "view", "scope": "org_members" }),
    )
    .await;
    assert!(
        matches!(
            denied,
            Err(ah_rest_server::error::ServerError::Forbidden(_))
        ),
        "an authenticated non-owner (Viewer) must not mint; got {denied:?}"
    );

    // A principal the org.toml does not know is likewise a non-minting Viewer
    // (unknown-person authority) — no fail-open to Owner.
    let unknown = mint(
        &state,
        TenantContext::default(),
        principal("acct-nobody"),
        &session_id,
        serde_json::json!({ "mode": "view", "scope": "org_members" }),
    )
    .await;
    assert!(
        matches!(
            unknown,
            Err(ah_rest_server::error::ServerError::Forbidden(_))
        ),
        "an authenticated but unknown principal must not mint; got {unknown:?}"
    );
}
