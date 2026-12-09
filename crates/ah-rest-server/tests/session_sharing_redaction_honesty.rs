// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redaction milestone **S1 → A5** — regression guard for the *honesty* of
//! external share tokens.
//!
//! Invariant this test locks in (updated at A5):
//!
//!   An external share token (`st=`) authorizes a REDACTED read of the completed
//!   viewer surfaces — `/diff`, `/snapshots`, `/conversation`, `/files` — under
//!   the GRANT's owning tenant (never the caller's), exactly like the redacted
//!   SSE permalink (`/s/{id}?st=`) and the M13 recording grid. The scope comes
//!   from the grant record server-side, so a client cannot downgrade it. The raw
//!   `/recording/history` PTY bytes stay owner-tenant-only (gated, never scrubbed).
//!
//! Why it matters: an external grant is "Anyone with the link", so every byte it
//! can reach MUST be scrubbed (secrets always; whole content categories when the
//! operator opted in). Before A5 these four builders passed `RedactionPolicy::None`
//! on the external path, so the `st` token was deliberately kept OUT of them.
//! A5 wires the grant-derived policy through each `..._scoped` seam. This test
//! proves three things at once:
//!
//!   1. an external `st` grant (presented with *any* authenticated JWT — here a
//!      NON-owner tenant B, since the grant, not the JWT, authorizes the session)
//!      NOW reaches these surfaces and the response is redacted;
//!   2. the SAME caller WITHOUT the token is refused (owner-tenant-only auth);
//!   3. the owner (their own tenant, no token) still sees the un-redacted view.
//!
//! The `st`-token-ALONE (no JWT) path is STILL rejected (401) by the tenant
//! middleware before any handler runs — an external audience must present an
//! authenticated identity in addition to the link, and the grant supplies the
//! session authority.
//!
//! The test runs over the REAL HTTP router in **MultiTenant** mode (single-user
//! collapses every caller to the default tenant, so tenant isolation is only
//! genuinely exercised in multi-tenant).
//!
//! References:
//! - crates/ah-rest-server/src/handlers/sharing.rs (`resolve_share_view_scope`,
//!   `resolve_share_view_policy`, `resolve_snapshot_share_scope`, `stream_permalink`)
//! - crates/ah-rest-server/src/handlers/sessions.rs (`get_session_diff`,
//!   `export_conversation`, `list_session_files`, `read_session_file_content`)
//! - crates/ah-rest-server/src/handlers/snapshots.rs (`list_snapshots`)
//! - specs/Session-Sharing.md §"Access Control"
//!
//! @tag session-sharing redaction security e2e

mod common;

use std::sync::Arc;
use std::{collections::HashMap, net::TcpListener, time::Duration};
#[cfg(unix)]
use std::{path::Path as StdPath, process::Command};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    grantee_resolver::StubGranteeResolver,
    mock_control::{MockControlState, TenantKey},
    mock_dependencies::MockServerDependencies,
    models::SessionStore,
};
use chrono::Utc;
use common::acp::set_unique_socket_dir;
use futures::StreamExt;
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use serial_test::serial;
use tokio::sync::broadcast;
use tokio::time::timeout;
use uuid::Uuid;

// Two recognizable secrets, in the shapes the content-redaction filter catches.
const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const GITHUB_TOKEN: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

// Distinct, valid-UUID tenants. TenantId::new rejects non-UUID strings, and
// `session_matches_tenant` compares the owning tenant to the JWT tenant, so the
// isolation is real.
const TENANT_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const TENANT_B: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

/// Test secret for JWT signing (must match the server's configured secret).
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

/// JWT claims structure matching `auth::Claims` on the wire.
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn create_jwt_token(org_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: None,
        aud: None,
        org_id: Some(org_id.to_string()),
        project_id: None,
        // JWT roles are an unordered set. Keep a compatibility role first so
        // these end-to-end owner/operator paths regress order-independent
        // principal resolution at the real HTTP boundary.
        roles: vec!["user".to_string(), "operator".to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

/// Spin up the real HTTP router in MultiTenant mode with a stub grantee resolver
/// (default `owner`, so the tenant-A owner may mint). Returns the base URL, the
/// server task handle, the socket-dir guard, and the mock control state (to seed
/// sessions + events).
async fn spawn_multi_tenant_server() -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
    Arc<StubGranteeResolver>,
    Arc<dyn SessionStore>,
) {
    spawn_multi_tenant_server_with_sharing(ah_config_types::sharing::SharingConfig::default()).await
}

/// Same as [`spawn_multi_tenant_server`] but lets a test set the operator's
/// `sharing` config (e.g. `redact_categories`) so the external-share redaction
/// policy the seams derive can be exercised end-to-end.
async fn spawn_multi_tenant_server_with_sharing(
    sharing: ah_config_types::sharing::SharingConfig,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
    Arc<StubGranteeResolver>,
    Arc<dyn SessionStore>,
) {
    let socket_dir = set_unique_socket_dir();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        sharing,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mock_control = deps.mock_control_state.clone();
    let stub = Arc::new(StubGranteeResolver::owner());
    let state = deps.with_grantee_resolver(stub.clone()).into_state();
    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;

    (bind, handle, socket_dir, mock_control, stub, session_store)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Register a running mock session OWNED by `org_id`, with a live broadcaster
/// so the permalink SSE path streams. Mirrors the other sharing e2e harnesses
/// but parameterizes the owning tenant so multi-tenant isolation is genuine.
fn create_owned_session(
    mock_control: &MockControlState,
    org_id: &str,
    prompt: &str,
) -> (String, TenantKey) {
    create_owned_session_at(mock_control, org_id, prompt, "/tmp")
}

/// Like [`create_owned_session`] but pins the session's workspace `mount_path`,
/// so a test can point it at a real git worktree and drive the completed-view
/// `/diff` / `/files` builders over actual content.
fn create_owned_session_at(
    mock_control: &MockControlState,
    org_id: &str,
    prompt: &str,
    mount_path: &str,
) -> (String, TenantKey) {
    let session_id = Uuid::new_v4().to_string();
    let tenant_key = TenantKey::new(org_id.to_string(), None);

    let session = Session {
        cost: None,
        id: session_id.clone(),
        org_id: Some(org_id.to_string()),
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
            mount_path: mount_path.to_string(),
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

fn log_event(message: &str, ts: u64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, message.to_string(), None, ts)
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
            t.push_event(session_id, log_event(m, base_ts + i as u64));
        }
    }
}

async fn mint(client: &Client, base: &str, token_a: &str, session_id: &str, body: Value) -> Value {
    let resp = client
        .post(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .header("Authorization", format!("Bearer {}", token_a))
        .json(&body)
        .send()
        .await
        .expect("mint request");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::CREATED,
        "tenant A (owner) must be able to mint an external share"
    );
    resp.json().await.expect("mint json")
}

async fn collect_sse_messages(
    client: &Client,
    url: &str,
    bearer: &str,
    max_events: usize,
    dur: Duration,
) -> Vec<String> {
    let response = client
        .get(url)
        .header("Authorization", format!("Bearer {}", bearer))
        .send()
        .await
        .expect("SSE connection");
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

/// The S1 → A5 honesty guard. See the module doc comment for the invariant.
#[tokio::test]
#[serial(m9_sse)]
async fn external_share_token_reaches_redacted_surfaces() {
    let (base, handle, _sock, mock_control, _stub, _store) = spawn_multi_tenant_server().await;
    let client = Client::new();

    // (1) A session owned by tenant A, whose prompt AND event stream carry
    // recognizable secrets. An external grantee may now reach the completed-view
    // surfaces, so every one of those bytes MUST be scrubbed for them.
    let (session_id, tenant_a_key) = create_owned_session(
        &mock_control,
        TENANT_A,
        &format!("deploy step used {GITHUB_TOKEN} to authenticate"),
    );
    push_events(
        &mock_control,
        &tenant_a_key,
        &session_id,
        &[
            &format!("configuring deploy with {AWS_KEY}"),
            &format!("cloned using token {GITHUB_TOKEN}"),
            "benign: build finished in 3s",
        ],
    );

    let token_a = create_jwt_token(TENANT_A);
    let token_b = create_jwt_token(TENANT_B);

    // (2) Mint an EXTERNAL (anyone_with_link) view grant on tenant A's session.
    // The mint preview must report forced redaction (external scope).
    let minted = mint(
        &client,
        &base,
        &token_a,
        &session_id,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    assert_eq!(
        minted["preview"]["redactionForced"],
        json!(true),
        "an external scope must force redaction; preview={minted}"
    );
    let token = minted["token"].as_str().expect("share token").to_string();

    // The completed-view surfaces the grant now redacts, plus the still
    // owner-only raw `/recording/history` bytes, probed with the `st` token.
    let with_token: Vec<(&str, String)> = vec![
        (
            "diff",
            format!("{}/api/v1/sessions/{}/diff?st={}", base, session_id, token),
        ),
        (
            "conversation",
            format!(
                "{}/api/v1/sessions/{}/conversation?st={}",
                base, session_id, token
            ),
        ),
        (
            "files",
            format!("{}/api/v1/sessions/{}/files?st={}", base, session_id, token),
        ),
        (
            "recording/history",
            format!(
                "{}/api/v1/sessions/{}/recording/history?st={}",
                base, session_id, token
            ),
        ),
    ];
    // `/snapshots` is scoped by query (`session_id`), not by path. The grant
    // binds the token to that session, so a grantee MUST pass it.
    let snapshots_url = format!(
        "{}/api/v1/snapshots?st={}&sessionId={}",
        base, token, session_id
    );

    let leaks = |body: &str| body.contains(AWS_KEY) || body.contains(GITHUB_TOKEN);

    // (3a) `st`-ALONE (no JWT) is STILL rejected (401) by the tenant middleware
    // before any handler runs — the link alone is not an authenticated identity.
    for (name, url) in &with_token {
        let resp = client.get(url).send().await.expect("no-jwt request");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_eq!(
            status,
            reqwest::StatusCode::UNAUTHORIZED,
            "SECURITY: `st`-only (no JWT) must be rejected on /{name} (status {status}); body={body}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: /{name} leaked a secret to an `st`-only caller: {body}"
        );
    }
    {
        let resp = client.get(&snapshots_url).send().await.expect("no-jwt snapshots");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::UNAUTHORIZED,
            "SECURITY: `st`-only (no JWT) must be rejected on /snapshots"
        );
        let body = resp.text().await.unwrap_or_default();
        assert!(!leaks(&body));
    }

    // (3b) A wrong-tenant JWT (tenant B) WITHOUT the token is refused — the grant,
    // not the JWT, is what authorizes tenant A's session. Probe token-less URLs.
    let notoken: Vec<(&str, String)> = vec![
        (
            "diff",
            format!("{}/api/v1/sessions/{}/diff", base, session_id),
        ),
        (
            "conversation",
            format!("{}/api/v1/sessions/{}/conversation", base, session_id),
        ),
        (
            "files",
            format!("{}/api/v1/sessions/{}/files", base, session_id),
        ),
    ];
    for (name, url) in &notoken {
        let resp = client
            .get(url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("tenant-b no-token request");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_ne!(
            status,
            reqwest::StatusCode::OK,
            "SECURITY: tenant B WITHOUT the token reached /{name} (status {status}); body={body}"
        );
        assert!(
            matches!(status.as_u16(), 401 | 403 | 404),
            "tenant B WITHOUT token on /{name} should be 401/403/404; got {status}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: /{name} leaked tenant A's secret to tenant B: {body}"
        );
    }

    // (3c) The external grant NOW REACHES `/conversation` REDACTED. `/conversation`
    // renders tenant A's prompt (which carries a secret) — the grantee (tenant B
    // JWT + `st`) gets a 200 with the secret scrubbed; the owner (tenant A, no
    // token) still sees it. This is the concrete "external now reaches redacted"
    // proof for a session-scoped completed-view surface.
    {
        let url = format!(
            "{}/api/v1/sessions/{}/conversation?st={}",
            base, session_id, token
        );
        let resp = client
            .get(&url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("grantee conversation");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_eq!(
            status,
            reqwest::StatusCode::OK,
            "external grant must reach /conversation (200) under the grant's tenant; body={body}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: external /conversation MUST scrub the planted secrets; got {body}"
        );

        // Owner (tenant A, no token) sees the un-redacted prompt.
        let owner_url = format!("{}/api/v1/sessions/{}/conversation", base, session_id);
        let owner = client
            .get(&owner_url)
            .header("Authorization", format!("Bearer {}", token_a))
            .send()
            .await
            .expect("owner conversation");
        assert_eq!(owner.status(), reqwest::StatusCode::OK);
        let owner_body = owner.text().await.unwrap_or_default();
        assert!(
            owner_body.contains(GITHUB_TOKEN),
            "owner's own /conversation MUST keep the secret (None policy); got {owner_body}"
        );
    }

    // (3d) The external grant reaches `/snapshots` (200, its own empty list under
    // the grant's tenant) without leaking — the auth wiring is live.
    {
        let resp = client
            .get(&snapshots_url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("grantee snapshots");
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::OK,
            "external grant must reach /snapshots (200) under the grant's tenant"
        );
        let body = resp.text().await.unwrap_or_default();
        assert!(!leaks(&body), "external /snapshots leaked a secret: {body}");
    }

    // (3e) `/recording/history` stays OWNER-ONLY: the raw PTY byte stream is not
    // scrubbable, so it is gated, never served to an external audience. A grantee
    // (tenant B JWT + `st`) is refused because `recording_history` does not
    // consult the token — it requires the caller to OWN the session.
    {
        let url = format!(
            "{}/api/v1/sessions/{}/recording/history?st={}",
            base, session_id, token
        );
        let resp = client
            .get(&url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("grantee recording history");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_ne!(
            status,
            reqwest::StatusCode::OK,
            "SECURITY: `/recording/history` must stay owner-only; grantee got {status}"
        );
        assert!(
            !leaks(&body),
            "raw recording history leaked a secret: {body}"
        );
    }

    // (4) POSITIVE CONTROL — the SAME token DOES authorize the intended surface:
    // the redacted SSE permalink `/s/{id}?st=`. `stream_permalink` resolves the
    // OWNING tenant from the grant (tenant A), not from the caller — so the `st`
    // grant, not the JWT, is what authorizes the session stream. In MultiTenant
    // mode the outer tenant middleware fronts every route (incl. `/s/`), so we
    // still present *a* valid JWT to pass that gate; we deliberately use tenant
    // B's — a NON-owner — to show the permalink admits it yet serves only the
    // redacted external view (the owner-only surfaces above refused the same
    // caller outright).
    let permalink = format!("{}/s/{}?st={}&after=0", base, session_id, token);
    let head = client
        .get(&permalink)
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("permalink request");
    assert!(
        head.status().is_success(),
        "positive control: /s/{{id}}?st= must stream the intended surface; got {}",
        head.status()
    );
    drop(head);

    // And the external stream is redacted: the planted secrets are scrubbed
    // while benign content survives — proving the external redaction that makes
    // the permalink safe to expose (the very property the owner-only surfaces
    // lack, hence they stay owner-only).
    let msgs = collect_sse_messages(&client, &permalink, &token_b, 3, Duration::from_secs(5)).await;
    let joined = msgs.join("\n");
    assert!(
        !joined.contains(AWS_KEY) && !joined.contains(GITHUB_TOKEN),
        "external permalink stream MUST redact secrets; got {joined:?}"
    );
    assert!(
        joined.contains("build finished in 3s"),
        "external permalink stream should preserve benign content; got {joined:?}"
    );

    handle.abort();
}

/// Collect the raw JSON frames (not just the `message` field) from an SSE
/// permalink stream, so a test can assert over structural fields like
/// `file_path`.
async fn collect_sse_frames(
    client: &Client,
    url: &str,
    bearer: &str,
    max_events: usize,
    dur: Duration,
) -> Vec<Value> {
    let response = client
        .get(url)
        .header("Authorization", format!("Bearer {}", bearer))
        .send()
        .await
        .expect("SSE connection");
    assert!(
        response.status().is_success(),
        "SSE connection should succeed: {url}"
    );
    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut frames: Vec<Value> = Vec::new();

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
                        frames.push(v);
                    }
                    if frames.len() >= max_events {
                        return;
                    }
                }
            }
        }
    };
    let _ = timeout(dur, fut).await;
    frames
}

/// `GET /sessions/{id}/conversation?format=json` under a share token holds a
/// content-category policy, not only secret shapes: the tool output the
/// external stream hides is hidden from the export; the owner keeps it.
///
/// @tag session-sharing redaction security e2e
#[tokio::test]
#[serial(m9_sse)]
async fn json_export_under_a_share_token_applies_the_content_categories() {
    const HIDDEN: &str = "CATEGORY-HIDDEN-OUTPUT";
    let sharing = ah_config_types::sharing::SharingConfig {
        redact_categories: ah_config_types::sharing::RedactCategories {
            tool_output: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let (base, handle, _sock, mock_control, _stub, _store) =
        spawn_multi_tenant_server_with_sharing(sharing).await;
    let client = Client::new();
    let token_a = create_jwt_token(TENANT_A);
    let token_b = create_jwt_token(TENANT_B);
    let (session_id, tenant_a_key) =
        create_owned_session(&mock_control, TENANT_A, "json export redaction");
    if let Some(mut t) = mock_control.get_tenant_mut(&tenant_a_key) {
        t.push_event(
            &session_id,
            SessionEvent::tool_result(
                "Read".to_string(),
                HIDDEN.to_string(),
                "tool-1".to_string(),
                ah_rest_api_contract::SessionToolStatus::Completed,
                Utc::now().timestamp_millis() as u64,
            ),
        );
    }
    let minted = mint(
        &client,
        &base,
        &token_a,
        &session_id,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    let token = minted["token"].as_str().expect("share token");

    let owner = client
        .get(format!(
            "{base}/api/v1/sessions/{session_id}/conversation?format=json"
        ))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap();
    assert_eq!(owner.status(), 200);
    assert!(
        owner.text().await.unwrap().contains(HIDDEN),
        "vacuity guard: the owner sees it"
    );

    let shared = client
        .get(format!(
            "{base}/api/v1/sessions/{session_id}/conversation?format=json&st={token}"
        ))
        .bearer_auth(&token_b)
        .send()
        .await
        .unwrap();
    assert_eq!(shared.status(), 200);
    let body = shared.text().await.unwrap();
    assert!(
        !body.contains(HIDDEN),
        "the shared export leaked the output: {body}"
    );
    assert!(
        body.contains("tool_result"),
        "vacuity guard: the event is there: {body}"
    );
    handle.abort();
}

/// Redaction milestone **S4** — the operator opt-in `sharing.redact-categories`
/// extends external-share redaction beyond secrets. With `file_paths = true` an
/// external permalink stream must replace a `FileEdit` event's `file_path` with
/// `[FILE_PATH_REDACTED]` (while the owner's own stream keeps the real path);
/// with the opt-in OFF the external stream stays secrets-only (path visible,
/// secret still scrubbed).
///
/// This exercises the real server wiring:
/// `stream_permalink` → `external_share_policy(&state.config.sharing, external)`
/// → `redact_value` on the public event JSON.
///
/// @tag session-sharing redaction security e2e
#[tokio::test]
#[serial(m9_sse)]
async fn content_category_file_paths_redacts_external_but_owner_keeps_path() {
    // A path with a secret embedded, so we can assert (a) the whole path is
    // category-redacted when opted in, and (b) the secret is scrubbed regardless.
    const SECRET_PATH: &str = "src/deploy/AKIAIOSFODNN7EXAMPLE/prod.sh";

    // ── Opt-in ON: file_paths category enabled ───────────────────────────────
    let sharing_on = ah_config_types::sharing::SharingConfig {
        redact_categories: ah_config_types::sharing::RedactCategories {
            file_paths: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let (base, handle, _sock, mock_control, _stub, _store) =
        spawn_multi_tenant_server_with_sharing(sharing_on).await;
    let client = Client::new();
    let token_a = create_jwt_token(TENANT_A);
    let token_b = create_jwt_token(TENANT_B);

    let (session_id, tenant_a_key) =
        create_owned_session(&mock_control, TENANT_A, "content-category redaction");
    if let Some(mut t) = mock_control.get_tenant_mut(&tenant_a_key) {
        let ts = Utc::now().timestamp_millis() as u64;
        t.push_event(
            &session_id,
            SessionEvent::file_edit(SECRET_PATH.to_string(), 3, 1, None, ts),
        );
    }

    let minted = mint(
        &client,
        &base,
        &token_a,
        &session_id,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    let token = minted["token"].as_str().expect("share token").to_string();

    // External permalink: file_path replaced by the category placeholder; the
    // embedded secret is gone either way.
    let permalink = format!("{}/s/{}?st={}&after=0", base, session_id, token);
    let frames =
        collect_sse_frames(&client, &permalink, &token_b, 20, Duration::from_secs(3)).await;
    let ext = serde_json::to_string(&frames).unwrap();
    assert!(
        ext.contains("[FILE_PATH_REDACTED]"),
        "external stream MUST category-redact the file_path when opted in; got {ext}"
    );
    assert!(
        !ext.contains(SECRET_PATH) && !ext.contains(AWS_KEY),
        "external stream MUST NOT leak the path or its embedded secret; got {ext}"
    );

    // Owner's own stream (their JWT, no share token) is UNREDACTED — the real
    // path survives (owner invariant: config opt-in only affects external).
    let owner_url = format!("{}/api/v1/sessions/{}/events?after=0", base, session_id);
    let owner_frames =
        collect_sse_frames(&client, &owner_url, &token_a, 20, Duration::from_secs(3)).await;
    let owner = serde_json::to_string(&owner_frames).unwrap();
    assert!(
        owner.contains(SECRET_PATH),
        "owner's own stream MUST keep the real file_path (None policy); got {owner}"
    );
    handle.abort();

    // ── Opt-in OFF: external stays secrets-only (path visible, secret scrubbed) ─
    let (base2, handle2, _sock2, mc2, _stub2, _store2) = spawn_multi_tenant_server().await;
    let (session_id2, tenant_a_key2) = create_owned_session(&mc2, TENANT_A, "secrets-only default");
    if let Some(mut t) = mc2.get_tenant_mut(&tenant_a_key2) {
        let ts = Utc::now().timestamp_millis() as u64;
        t.push_event(
            &session_id2,
            SessionEvent::file_edit(SECRET_PATH.to_string(), 3, 1, None, ts),
        );
    }
    let minted2 = mint(
        &client,
        &base2,
        &token_a,
        &session_id2,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    let token2 = minted2["token"].as_str().expect("share token").to_string();
    let permalink2 = format!("{}/s/{}?st={}&after=0", base2, session_id2, token2);
    let frames2 =
        collect_sse_frames(&client, &permalink2, &token_b, 20, Duration::from_secs(3)).await;
    let ext2 = serde_json::to_string(&frames2).unwrap();
    assert!(
        !ext2.contains("[FILE_PATH_REDACTED]"),
        "with the opt-in OFF the external stream must NOT category-redact; got {ext2}"
    );
    // The non-secret portion of the path is still visible (secrets-only)...
    assert!(
        ext2.contains("src/deploy/") && ext2.contains("/prod.sh"),
        "secrets-only external stream should keep the path structure; got {ext2}"
    );
    // ...but the embedded secret is scrubbed (the always-on MUST).
    assert!(
        !ext2.contains(AWS_KEY),
        "secrets are ALWAYS scrubbed for an external audience; got {ext2}"
    );
    handle2.abort();
}

/// Initialize a git worktree at `dir` with `deploy.sh` committed benign, then a
/// working-tree change that adds a line carrying `secret`. `git diff HEAD` /
/// `status` then surface `deploy.sh` as modified with the secret in the hunk —
/// exactly the content the completed-view `/diff` / `/files` builders read.
#[cfg(unix)]
/// A Git worktree with one committed file, the state a session launches into.
/// [`plant_secret_change`] then makes the change the session's diff shows.
fn seed_git_worktree(dir: &StdPath) {
    let run = |args: &[&str]| {
        let ok = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?} failed");
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    std::fs::write(dir.join("deploy.sh"), "echo start\n").expect("write base");
    run(&["add", "-A"]);
    run(&["commit", "-q", "-m", "base"]);
}

/// Record `session_id`'s launch baseline over `dir` the way a launch does
/// (`ah_rest_server::session_git::record_start`), then make the working-tree
/// change that introduces the secret. A session's diff is what changed since
/// its recorded baseline; without one the server refuses to reconstruct it
/// from HEAD and answers 404.
#[cfg(unix)]
async fn plant_secret_change(
    store: &Arc<dyn SessionStore>,
    session_id: &str,
    dir: &StdPath,
    secret: &str,
) {
    ah_rest_server::session_git::record_start(store.as_ref(), dir, session_id)
        .await
        .expect("record the launch baseline");
    std::fs::write(
        dir.join("deploy.sh"),
        format!("echo start\nexport AWS_KEY={secret}\n"),
    )
    .expect("write secret change");
}

/// A5 per-endpoint content redaction over REAL git-worktree content: an external
/// grantee (tenant B JWT + `st`) reaches `/diff`, `/files`, and `/files/content`
/// with the planted secret scrubbed, while the owner (no token) sees it; and the
/// operator `file_paths` opt-in escalates the path to `[FILE_PATH_REDACTED]`.
#[cfg(unix)]
#[tokio::test]
#[serial(m9_sse)]
async fn external_grant_redacts_diff_files_and_content() {
    let client = Client::new();
    let token_a = create_jwt_token(TENANT_A);
    let token_b = create_jwt_token(TENANT_B);

    // ── secrets-only default: secret scrubbed, path structure visible ──────────
    let repo = tempfile::tempdir().expect("repo dir");
    seed_git_worktree(repo.path());

    let (base, handle, _sock, mock_control, _stub, store) = spawn_multi_tenant_server().await;
    let (session_id, _tenant_a_key) = create_owned_session_at(
        &mock_control,
        TENANT_A,
        "content redaction",
        &repo.path().to_string_lossy(),
    );
    plant_secret_change(&store, &session_id, repo.path(), AWS_KEY).await;
    let minted = mint(
        &client,
        &base,
        &token_a,
        &session_id,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    let token = minted["token"].as_str().expect("token").to_string();

    // Owner sees the real secret in the diff (None policy).
    let owner_diff = client
        .get(format!("{}/api/v1/sessions/{}/diff", base, session_id))
        .header("Authorization", format!("Bearer {}", token_a))
        .send()
        .await
        .expect("owner diff");
    let owner_diff_status = owner_diff.status();
    let owner_diff_body = owner_diff.text().await.unwrap_or_default();
    assert_eq!(
        owner_diff_status,
        reqwest::StatusCode::OK,
        "owner /diff: {owner_diff_body}"
    );
    assert!(
        owner_diff_body.contains(AWS_KEY),
        "owner /diff MUST show the real secret; got {owner_diff_body}"
    );

    // Grantee (tenant B JWT + st) reaches /diff REDACTED.
    let ext_diff = client
        .get(format!(
            "{}/api/v1/sessions/{}/diff?st={}",
            base, session_id, token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("grantee diff");
    assert_eq!(
        ext_diff.status(),
        reqwest::StatusCode::OK,
        "external grant must reach /diff (200) under the grant's tenant"
    );
    let ext_diff_body = ext_diff.text().await.unwrap_or_default();
    assert!(
        !ext_diff_body.contains(AWS_KEY),
        "SECURITY: external /diff MUST scrub the secret in the hunk; got {ext_diff_body}"
    );
    assert!(
        ext_diff_body.contains("deploy.sh"),
        "secrets-only external /diff keeps the (non-secret) file path; got {ext_diff_body}"
    );

    // Grantee /files: path visible, no secret.
    let ext_files = client
        .get(format!(
            "{}/api/v1/sessions/{}/files?st={}",
            base, session_id, token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("grantee files");
    assert_eq!(ext_files.status(), reqwest::StatusCode::OK);
    let ext_files_body = ext_files.text().await.unwrap_or_default();
    assert!(
        !ext_files_body.contains(AWS_KEY),
        "external /files leaked a secret: {ext_files_body}"
    );
    assert!(
        ext_files_body.contains("deploy.sh"),
        "secrets-only external /files keeps the path; got {ext_files_body}"
    );

    // Grantee /files/content: the raw body is scrubbed (git-worktree fallback,
    // now redaction-aware).
    let ext_content = client
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/deploy.sh?st={}",
            base, session_id, token
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("grantee file content");
    assert_eq!(
        ext_content.status(),
        reqwest::StatusCode::OK,
        "external grant must reach /files/content (200)"
    );
    let ext_content_body = ext_content.text().await.unwrap_or_default();
    assert!(
        !ext_content_body.contains(AWS_KEY),
        "SECURITY: external raw file body MUST be scrubbed; got {ext_content_body}"
    );
    handle.abort();

    // ── file_paths opt-in ON: the path escalates to the category placeholder ───
    let sharing_on = ah_config_types::sharing::SharingConfig {
        redact_categories: ah_config_types::sharing::RedactCategories {
            file_paths: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let repo2 = tempfile::tempdir().expect("repo dir 2");
    seed_git_worktree(repo2.path());
    let (base2, handle2, _sock2, mc2, _stub2, store2) =
        spawn_multi_tenant_server_with_sharing(sharing_on).await;
    let (session_id2, _k2) = create_owned_session_at(
        &mc2,
        TENANT_A,
        "path category",
        &repo2.path().to_string_lossy(),
    );
    plant_secret_change(&store2, &session_id2, repo2.path(), AWS_KEY).await;
    let minted2 = mint(
        &client,
        &base2,
        &token_a,
        &session_id2,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    let token2 = minted2["token"].as_str().expect("token2").to_string();
    let ext_files2 = client
        .get(format!(
            "{}/api/v1/sessions/{}/files?st={}",
            base2, session_id2, token2
        ))
        .header("Authorization", format!("Bearer {}", token_b))
        .send()
        .await
        .expect("grantee files category");
    assert_eq!(ext_files2.status(), reqwest::StatusCode::OK);
    let ext_files2_body = ext_files2.text().await.unwrap_or_default();
    assert!(
        ext_files2_body.contains("[FILE_PATH_REDACTED]"),
        "external /files MUST category-redact the path when opted in; got {ext_files2_body}"
    );
    assert!(
        !ext_files2_body.contains(AWS_KEY),
        "secrets are ALWAYS scrubbed; got {ext_files2_body}"
    );
    handle2.abort();
}
