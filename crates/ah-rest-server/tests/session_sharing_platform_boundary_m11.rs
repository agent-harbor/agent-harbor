// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M11** — Hosted-Platform Layer and OSS/Platform Boundary
//! REST e2e tests.
//!
//! These prove the open-core line: the **sharing mechanism lives entirely in the
//! open-source server** (no platform package required to share within one
//! server), while the **hosted additions** — the tenant `share_policy` scope
//! ceiling, concurrent viewer/driver **metering**, and enforced-SSO — are wired
//! as OSS-enforced operator config plus documented **seams** whose commercial
//! backends live in the `@agent-harbor/platform` package.
//!
//! Verifies:
//! - `e2e_oss_server_shares_without_platform_package` — an OSS server (platform
//!   disabled) mints, resolves, serves the viewer, and revokes a share link.
//! - `test_tenant_policy_caps_share_scope` — a mint broader than the configured
//!   `sharing.max-scope` ceiling is refused; "Anyone with the link" requires the
//!   explicit operator opt-in.
//! - `test_hosted_meters_concurrent_viewers_and_drivers` — concurrent external
//!   viewers/drivers are reported through the metering **seam**; the OSS-only
//!   build (no meter installed) applies no metering.
//! - `e2e_share_actions_audited_across_modes` — mint / open / view / suggest /
//!   drive / approve / downgrade / revoke each produce an audit record naming
//!   actor, grant, time, and origin.
//!
//! The metering test exercises the SEAM (that opens are reported and the OSS
//! default is a no-op), NOT a commercial billing backend — that is deliberately
//! deferred to the platform package.
//!
//! @tag session-sharing
//! @tag e2e
//! @spec specs/Session-Sharing.md
//! @spec milestones/Session-Sharing.milestones.org

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{AuditEventStore, DEFAULT_TENANT_ID, TenantContext};
use ah_rest_api_contract::sharing::MintShareRequest;
use ah_rest_api_contract::suggestions::{SubmitSuggestionRequest, SuggestionStatus};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, Session,
    SessionEvent, SessionLinks, SessionLogLevel, SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::dependencies::{DefaultServerDependencies, TaskController};
use ah_rest_server::error::ServerError;
use ah_rest_server::handlers::sessions::downgrade_session_participant;
use ah_rest_server::handlers::sharing::{
    DriveMessageRequest, drive_shared, join_shared_drive, mint_share, resolve_shared,
    stream_permalink,
};
use ah_rest_server::handlers::suggestions::{
    approve_suggestion, list_suggestions, submit_suggestion,
};
use ah_rest_server::middleware::tenant::RequestPrincipal;
use ah_rest_server::share_metering::{ConcurrentShareMeter, ShareOpenEvent, ShareParticipantClass};
use ah_rest_server::state::AppState;
use ah_rest_server::{
    Server, ServerConfig,
    mock_control::{MockControlState, TenantKey},
    mock_dependencies::MockServerDependencies,
};
use async_trait::async_trait;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::{Extension, Json};
use chrono::Utc;
use common::acp::set_unique_socket_dir;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::sync::broadcast;
use tokio::time::timeout;
use uuid::Uuid;

// =============================================================================
// HTTP harness (OSS server end-to-end) — mirrors the M6 grants harness.
// =============================================================================

async fn spawn_oss_server(
    config: ServerConfig,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
) {
    let socket_dir = set_unique_socket_dir();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        ..config
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mock_control = deps.mock_control_state.clone();
    // Prove the OSS default: no platform package (metering disabled).
    assert!(
        !config.platform.enabled,
        "OSS server keeps platform disabled"
    );
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle, socket_dir, mock_control)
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
            panic!("OSS server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn create_mock_session(mock_control: &MockControlState, prompt: &str) -> (String, TenantKey) {
    let session_id = Uuid::new_v4().to_string();
    let tenant_key = TenantKey::new(DEFAULT_TENANT_ID.to_string(), None);

    let session = Session {
        cost: None,
        id: session_id.clone(),
        org_id: Some(DEFAULT_TENANT_ID.to_string()),
        project_id: None,
        task: TaskInfo {
            prompt: prompt.to_string(),
            attachments: HashMap::new(),
            labels: HashMap::new(),
        },
        agent: AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            branch_id: None,
            continuous_snapshots: None,
            transport: None,
            snapshot_provider: "git".to_string(),
            mount_path: "/tmp".to_string(),
            host: None,
            devcontainer_details: None,
            snapshot_preference: vec![],

            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Running,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        started_at: None,
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentharborfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        activity: Default::default(),
        description: None,
        handle: None,
        withheld: Vec::new(),
        manager: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", session_id),
            events: format!("/api/v1/sessions/{}/events", session_id),
            logs: format!("/api/v1/sessions/{}/logs", session_id),
        },
        priority: Default::default(),
        origin_front_end: Default::default(),
        allowed_tools: None,
    };

    let (tx, _) = broadcast::channel(128);
    {
        let mut tenant = mock_control.get_or_create_tenant(tenant_key.clone());
        tenant.add_session(session);
        tenant.add_broadcaster(session_id.clone(), tx);
    }
    mock_control.register_session(session_id.clone(), tenant_key.clone());
    (session_id, tenant_key)
}

fn push_events(
    mock_control: &MockControlState,
    tenant: &TenantKey,
    session_id: &str,
    msgs: &[&str],
) {
    let base_ts = Utc::now().timestamp_millis() as u64;
    if let Some(mut t) = mock_control.get_tenant_mut(tenant) {
        for (i, m) in msgs.iter().enumerate() {
            t.push_event(
                session_id,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    m.to_string(),
                    None,
                    base_ts + i as u64,
                ),
            );
        }
    }
}

async fn http_mint(
    client: &Client,
    base: &str,
    session_id: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .json(&body)
        .send()
        .await
        .expect("mint request")
}

async fn collect_sse_messages(
    client: &Client,
    url: &str,
    max_events: usize,
    dur: Duration,
) -> Vec<String> {
    let response = client.get(url).send().await.expect("SSE connection");
    assert!(
        response.status().is_success(),
        "SSE connection should succeed: {url}"
    );
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut messages: Vec<String> = Vec::new();

    let fut = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.expect("chunk");
            buffer.extend_from_slice(&chunk);
            while let Some(pos) = buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                let text = String::from_utf8_lossy(&frame);
                let mut data = String::new();
                for line in text.lines() {
                    if let Some(d) = line.strip_prefix("data:") {
                        data = d.trim().to_string();
                    }
                }
                if !data.is_empty() {
                    if let Ok(v) = serde_json::from_str::<Value>(&data) {
                        if let Some(m) = v.get("message").and_then(Value::as_str) {
                            messages.push(m.to_string());
                        }
                    }
                    if messages.len() >= max_events {
                        return;
                    }
                }
            }
        }
    };
    let _ = timeout(dur, fut).await;
    messages
}

/// An OSS server with **no platform package** (platform disabled — capabilities
/// report `local` mode) mints, resolves, serves the viewer, and revokes a share
/// link entirely within the open-source server.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_oss_server_shares_without_platform_package() {
    let (base, handle, _sock, mock_control) = spawn_oss_server(ServerConfig::default()).await;
    let client = Client::new();

    // 1. The platform capabilities endpoint reports the OSS/local build: no
    //    platform package, so every commercial capability is off.
    let caps: Value = client
        .get(format!("{}/api/v1/platform/capabilities", base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        caps["mode"],
        json!("local"),
        "OSS server reports local mode"
    );
    assert_eq!(caps["auth"], json!(false), "no hosted auth in OSS mode");

    let (session_id, tenant) = create_mock_session(&mock_control, "oss self-contained share");
    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &["oss.evt.one", "oss.evt.two"],
    );

    // 2. Mint a share link — no platform package involved.
    let resp = http_mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "org_members" }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let token = minted["token"].as_str().unwrap().to_string();
    let grant_id = minted["grant"]["id"].as_str().unwrap().to_string();

    // 3. Resolve the permalink into the scoped view descriptor.
    let desc: Value = client
        .get(format!(
            "{}/api/v1/shared/{}?st={}",
            base, session_id, token
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desc["sessionId"], json!(session_id));
    assert_eq!(desc["mode"], json!("view"));

    // 4. Serve the viewer end-to-end over the stable /s/<id> route.
    let msgs = collect_sse_messages(
        &client,
        &format!("{}/s/{}?st={}&after=0", base, session_id, token),
        2,
        Duration::from_secs(4),
    )
    .await;
    assert!(
        msgs.iter().any(|m| m.contains("oss.evt.one")),
        "the OSS server must serve the viewer stream; got {msgs:?}"
    );

    // 5. Revoke — the token no longer resolves.
    let del = client
        .delete(format!(
            "{}/api/v1/sessions/{}/shares/{}",
            base, session_id, grant_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);
    let after_revoke = client
        .get(format!(
            "{}/api/v1/shared/{}?st={}",
            base, session_id, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        after_revoke.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a revoked token must be rejected by the OSS server"
    );

    handle.abort();
}

// =============================================================================
// Direct-handler harness (config injection, metering seam, audit DB access).
// =============================================================================

#[derive(Default)]
struct RecordingController {
    injected: Mutex<HashMap<String, Vec<String>>>,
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

/// A recording metering seam: captures each reported external-share open by its
/// participant class, so the test can assert concurrent viewers/drivers are
/// counted. The commercial backend (concurrency accounting + billing) is NOT
/// implemented here — this proves only that the seam is invoked.
#[derive(Default)]
struct RecordingMeter {
    opens: Mutex<Vec<(ShareParticipantClass, Option<String>)>>,
}

impl RecordingMeter {
    fn count(&self, class: ShareParticipantClass) -> usize {
        self.opens.lock().unwrap().iter().filter(|(c, _)| *c == class).count()
    }
}

#[async_trait]
impl ConcurrentShareMeter for RecordingMeter {
    async fn record_open(&self, event: &ShareOpenEvent) {
        self.opens.lock().unwrap().push((event.class, event.actor.clone()));
    }
}

fn make_task_request() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "platform boundary".into(),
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

/// A default server config with an operator scope ceiling set (struct-update so
/// clippy's `field_reassign_with_default` stays happy).
fn config_with_max_scope(max: ah_config_types::sharing::ShareScope) -> ServerConfig {
    ServerConfig {
        sharing: ah_config_types::sharing::SharingConfig {
            max_scope: Some(max),
            ..Default::default()
        },
        ..Default::default()
    }
}

async fn build_state(config: ServerConfig) -> (AppState, Arc<RecordingController>) {
    let mut state = DefaultServerDependencies::new_read_only(config)
        .await
        .expect("deps")
        .into_state();
    // Org-context M3 S4: authority is resolved server-side (never from a header).
    // The boundary tests here mint/drive/suggest as the owner, so the stub's
    // default `owner` (unrestricted, holds task.steer) authorizes every action.
    state.grantee_resolver =
        Arc::new(ah_rest_server::grantee_resolver::StubGranteeResolver::owner());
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

/// Mint a grant with an owner actor header; returns (token, grant_id).
async fn mint_grant(
    state: &AppState,
    session_id: &str,
    actor: &str,
    body: Value,
) -> Result<(String, String), ServerError> {
    let req: MintShareRequest = serde_json::from_value(body).expect("mint request");
    let mut headers = HeaderMap::new();
    headers.insert("x-ah-user-id", HeaderValue::from_str(actor).unwrap());
    let (status, Json(resp)) = mint_share(
        Extension(TenantContext::default()),
        State(state.clone()),
        Path(session_id.to_string()),
        Query(HashMap::new()),
        Extension(RequestPrincipal(None)),
        headers,
        Json(req),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED);
    Ok((
        resp["token"].as_str().unwrap().to_string(),
        resp["grant"]["id"].as_str().unwrap().to_string(),
    ))
}

fn viewer_headers(user_id: &str) -> HeaderMap {
    // Attribution only (`x-ah-user-id`): authority is resolved server-side.
    let mut h = HeaderMap::new();
    h.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    h
}

fn driver_headers(user_id: &str) -> HeaderMap {
    // Attribution only (`x-ah-user-id`): the driver's task.steer authority is
    // resolved server-side by the stub, not asserted by a header.
    let mut h = HeaderMap::new();
    h.insert("x-ah-user-id", HeaderValue::from_str(user_id).unwrap());
    h
}

fn st_query(token: &str) -> HashMap<String, String> {
    HashMap::from([("st".to_string(), token.to_string())])
}

/// A mint of a scope broader than the configured `sharing.max-scope` ceiling is
/// refused; raising the ceiling to `anyone_with_link` is the explicit operator
/// opt-in that permits it.
#[tokio::test]
async fn test_tenant_policy_caps_share_scope() {
    // Operator ceiling: Signed-in users (the recommended / hosted-default policy).
    let config = config_with_max_scope(ah_config_types::sharing::ShareScope::SignedIn);
    let (state, _controller) = build_state(config).await;
    let session_id = create_running_session(&state).await;

    // Within the ceiling — allowed.
    assert!(
        mint_grant(
            &state,
            &session_id,
            "alice",
            json!({ "mode": "view", "scope": "org_members" })
        )
        .await
        .is_ok(),
        "org_members is within the signed_in ceiling"
    );
    assert!(
        mint_grant(
            &state,
            &session_id,
            "alice",
            json!({ "mode": "view", "scope": "signed_in" })
        )
        .await
        .is_ok(),
        "signed_in is at the ceiling"
    );

    // Broader than the ceiling — refused (Anyone with the link is not opted in).
    let denied = mint_grant(
        &state,
        &session_id,
        "alice",
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    assert!(
        matches!(denied, Err(ServerError::Forbidden(_))),
        "anyone_with_link exceeds the signed_in ceiling and must be refused; got {denied:?}"
    );

    // Explicit operator opt-in: raise the ceiling to anyone_with_link.
    let opted_in = config_with_max_scope(ah_config_types::sharing::ShareScope::AnyoneWithLink);
    let (state2, _c2) = build_state(opted_in).await;
    let session2 = create_running_session(&state2).await;
    assert!(
        mint_grant(
            &state2,
            &session2,
            "alice",
            json!({ "mode": "view", "scope": "anyone_with_link" })
        )
        .await
        .is_ok(),
        "with the explicit operator opt-in, anyone_with_link mints"
    );
}

/// Concurrent external viewers and drivers are reported through the metering
/// **seam**; the OSS-only build (no meter installed) applies no metering.
#[tokio::test]
async fn test_hosted_meters_concurrent_viewers_and_drivers() {
    // Hosted deployment: inject a recording meter (the commercial package would
    // inject the real concurrency-accounting backend here).
    let config = config_with_max_scope(ah_config_types::sharing::ShareScope::AnyoneWithLink);
    let (mut state, _controller) = build_state(config).await;
    let meter = Arc::new(RecordingMeter::default());
    state.share_meter = Some(meter.clone());

    let session_id = create_running_session(&state).await;

    // A signed-in (external) VIEW grant, opened by two concurrent viewers.
    let (view_token, _g) = mint_grant(
        &state,
        &session_id,
        "owner",
        json!({ "mode": "view", "scope": "signed_in" }),
    )
    .await
    .expect("mint view grant");
    for viewer in ["viewer-a", "viewer-b"] {
        let _sse = stream_permalink(
            State(state.clone()),
            Path(session_id.clone()),
            Query(st_query(&view_token)),
            viewer_headers(viewer),
        )
        .await
        .expect("viewer stream opens");
    }

    // A DRIVE grant, joined by two concurrent drivers.
    let (drive_token, _g) = mint_grant(
        &state,
        &session_id,
        "owner",
        json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await
    .expect("mint drive grant");
    for driver in ["driver-x", "driver-y"] {
        let _ = join_shared_drive(
            State(state.clone()),
            Path(session_id.clone()),
            Query(st_query(&drive_token)),
            Extension(RequestPrincipal(None)),
            driver_headers(driver),
        )
        .await
        .expect("driver joins");
    }

    assert_eq!(
        meter.count(ShareParticipantClass::Viewer),
        2,
        "the metering seam must count both concurrent external viewers"
    );
    assert_eq!(
        meter.count(ShareParticipantClass::Driver),
        2,
        "the metering seam must count both concurrent drivers"
    );

    // OSS-only build: no meter installed → the same opens apply NO metering.
    let (oss_state, _c) = build_state(config_with_max_scope(
        ah_config_types::sharing::ShareScope::AnyoneWithLink,
    ))
    .await;
    assert!(
        oss_state.share_meter.is_none(),
        "OSS default installs no meter"
    );
    let oss_session = create_running_session(&oss_state).await;
    let (oss_token, _g) = mint_grant(
        &oss_state,
        &oss_session,
        "owner",
        json!({ "mode": "view", "scope": "signed_in" }),
    )
    .await
    .expect("mint");
    // The viewer open still succeeds with no metering side effect (no-op seam).
    let _sse = stream_permalink(
        State(oss_state.clone()),
        Path(oss_session.clone()),
        Query(st_query(&oss_token)),
        viewer_headers("oss-viewer"),
    )
    .await
    .expect("OSS viewer stream opens without metering");
}

/// Mint, open, view, suggest, drive, approve, downgrade, and revoke each produce
/// an audit record naming actor, grant, time, and origin.
#[tokio::test]
async fn e2e_share_actions_audited_across_modes() {
    // A stable external origin so the audited `origin` field is a real https host.
    let config = ServerConfig {
        public_base_url: Some("https://ah.example.com".to_string()),
        ..Default::default()
    };
    let (state, controller) = build_state(config).await;
    let session_id = create_running_session(&state).await;
    let tenant = TenantContext::default();

    // MINT (view/signed_in) — actor alice.
    let (view_token, view_grant) = mint_grant(
        &state,
        &session_id,
        "alice",
        json!({ "mode": "view", "scope": "signed_in" }),
    )
    .await
    .expect("mint view");

    // OPEN — resolve the permalink descriptor.
    let _ = resolve_shared(
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&view_token)),
        Extension(RequestPrincipal(None)),
        viewer_headers("vic"),
    )
    .await
    .expect("resolve open");

    // VIEW — open the stream.
    let _ = stream_permalink(
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&view_token)),
        viewer_headers("vic"),
    )
    .await
    .expect("view stream");

    // SUGGEST — a suggester proposes (authenticated + bound, no task.steer).
    let (suggest_token, _sg) = mint_grant(
        &state,
        &session_id,
        "alice",
        json!({ "mode": "suggest", "scope": "org_members" }),
    )
    .await
    .expect("mint suggest");
    // Carol (attribution only): a suggester on the suggest grant. With no
    // approval policy her proposal is held for a human regardless of authority.
    let mut carol = HeaderMap::new();
    carol.insert("x-ah-user-id", HeaderValue::from_static("carol"));
    let (_s, Json(submitted)) = submit_suggestion(
        Extension(tenant.clone()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&suggest_token)),
        carol,
        Json(SubmitSuggestionRequest {
            input: "please add a test".to_string(),
            display_name: Some("Carol".to_string()),
            category: None,
        }),
    )
    .await
    .expect("submit suggestion");
    assert_eq!(submitted.suggestion.status, SuggestionStatus::Pending);

    // APPROVE — an approver approves the proposal.
    let mut approver = HeaderMap::new();
    approver.insert("x-ah-user-id", HeaderValue::from_static("alice"));
    approver.insert("x-ah-approver-name", HeaderValue::from_static("Alice"));
    let pending = list_suggestions(
        Extension(tenant.clone()),
        State(state.clone()),
        Path(session_id.clone()),
        Query(HashMap::new()),
    )
    .await
    .expect("list")
    .0
    .suggestions;
    assert!(!pending.is_empty());
    let _ = approve_suggestion(
        Extension(tenant.clone()),
        Extension(RequestPrincipal(None)),
        State(state.clone()),
        Path((session_id.clone(), submitted.suggestion.id.clone())),
        approver,
        None,
    )
    .await
    .expect("approve");

    // DRIVE — a co-driver joins and steers.
    let (drive_token, _dg) = mint_grant(
        &state,
        &session_id,
        "alice",
        json!({ "mode": "drive", "scope": "org_members" }),
    )
    .await
    .expect("mint drive");
    let _ = join_shared_drive(
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&drive_token)),
        Extension(RequestPrincipal(None)),
        driver_headers("bob"),
    )
    .await
    .expect("driver joins");
    let _ = drive_shared(
        State(state.clone()),
        Path(session_id.clone()),
        Query(st_query(&drive_token)),
        Extension(RequestPrincipal(None)),
        driver_headers("bob"),
        Json(DriveMessageRequest {
            message: "try the edge case".to_string(),
            display_name: Some("Bob".to_string()),
        }),
    )
    .await
    .expect("drive");
    assert!(
        !controller
            .injected
            .lock()
            .unwrap()
            .get(&session_id)
            .cloned()
            .unwrap_or_default()
            .is_empty(),
        "the co-driver message reached the agent"
    );

    // DOWNGRADE — the owner downgrades Bob via the Manage panel.
    let mut owner = HeaderMap::new();
    owner.insert("x-ah-user-id", HeaderValue::from_static("alice"));
    let _ = downgrade_session_participant(
        Extension(tenant.clone()),
        State(state.clone()),
        Path((session_id.clone(), "bob".to_string())),
        owner,
        None,
    )
    .await
    .expect("downgrade");

    // REVOKE — the owner revokes the view grant.
    ah_rest_server::handlers::sharing::revoke_share(
        Extension(tenant.clone()),
        State(state.clone()),
        Path((session_id.clone(), view_grant.clone())),
        Extension(RequestPrincipal(None)),
        {
            let mut h = HeaderMap::new();
            h.insert("x-ah-user-id", HeaderValue::from_static("alice"));
            h
        },
    )
    .await
    .expect("revoke");

    // ── Assert: each action produced an audit record naming actor, grant (the
    //    subject id in the path), time, and origin. ──
    let audit = AuditEventStore::new(state.db.pool(), &tenant);
    let records = audit.list_by_session(&session_id).await.expect("audit records");

    for (label, needle) in [
        ("mint", "share:mint:"),
        ("open", "share:open:"),
        ("view", "share:view:"),
        ("suggest", "suggest:submit:"),
        ("approve", "suggest:approve:"),
        ("drive", "share:drive:"),
        ("downgrade", "share:downgrade:"),
        ("revoke", "share:revoke:"),
    ] {
        let rec = records
            .iter()
            .find(|r| r.path.starts_with(needle) && r.allowed)
            .unwrap_or_else(|| panic!("missing audit record for {label} (path prefix {needle:?})"));

        // grant / subject — the id is named in the audit path.
        assert!(
            rec.path.len() > needle.len(),
            "{label} audit must name the grant/subject id in its path"
        );
        // time — a real timestamp is recorded.
        assert!(rec.timestamp > 0, "{label} audit must record a timestamp");

        // actor + origin — named in the structured details.
        let details = rec.details.as_ref().unwrap_or_else(|| panic!("{label} audit has details"));
        assert!(
            details.get("actor").map(|v| !v.is_null()).unwrap_or(false),
            "{label} audit must name the actor; details = {details}"
        );
        assert!(
            details.get("origin").map(|v| !v.is_null()).unwrap_or(false),
            "{label} audit must name the origin; details = {details}"
        );
    }
}
