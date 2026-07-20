// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redaction milestone **S1** — regression guard for the *honesty* of external
//! share tokens.
//!
//! Invariant this test locks in:
//!
//!   External share tokens (`st=`) authorize ONLY the sharing handlers + the
//!   redacted SSE permalink (`/s/{id}?st=`). The un-redacted owner data
//!   surfaces — `/diff`, `/snapshots`, `/conversation`, `/files`, and
//!   `/recording/history` — remain owner-tenant-only until a redacting builder
//!   is wired to external scope (redaction milestone S2/S3).
//!
//! Why it matters: `stream_permalink` streams external (`view`) shares with
//! `redact = grant_scope.is_external()`, so the permalink is safe to expose to
//! *Anyone with the link*. The other data surfaces authorize via
//! `require_tenant_session` (the caller's tenant must OWN the session) and have
//! NO redaction plumbing on the external-scope path. If a future change wired
//! the `st` token into any of them WITHOUT a redacting builder, an external
//! grantee would exfiltrate un-redacted secrets. This test fails loudly if that
//! happens.
//!
//! The test runs over the REAL HTTP router in **MultiTenant** mode (single-user
//! collapses every caller to the default tenant, so tenant isolation is only
//! genuinely exercised in multi-tenant): a session is owned by tenant A, an
//! external `view` grant is minted on it, and each owner-only surface is probed
//! with the `st` token but WITHOUT tenant A's authority — first with no JWT
//! (the tenant middleware rejects `st`-only callers with 401), then with a
//! tenant **B** JWT (the handler's `require_tenant_session` rejects the
//! non-owning tenant). The positive control proves the same token DOES stream
//! the intended surface (`/s/{id}?st=` → 200) and that the external stream is
//! redacted.
//!
//! References:
//! - crates/ah-rest-server/src/handlers/sharing.rs (`stream_permalink`,
//!   `resolve_shared` — the only `st` consumers)
//! - crates/ah-rest-server/src/handlers/sessions.rs (`require_tenant_session`)
//! - specs/Public/Session-Sharing.md §"Access Control"
//!
//! @tag session-sharing redaction security e2e

mod common;

use std::sync::Arc;
use std::{collections::HashMap, net::TcpListener, time::Duration};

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
    tenant_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn create_jwt_token(tenant_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: None,
        aud: None,
        tenant_id: Some(tenant_id.to_string()),
        project_id: None,
        roles: vec!["user".to_string()],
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
    let server = Server::with_state(
        config,
        deps.with_grantee_resolver(stub.clone()).into_state(),
    )
    .await
    .expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;

    (bind, handle, socket_dir, mock_control, stub)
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

/// Register a running mock session OWNED by `tenant_id`, with a live broadcaster
/// so the permalink SSE path streams. Mirrors the other sharing e2e harnesses
/// but parameterizes the owning tenant so multi-tenant isolation is genuine.
fn create_owned_session(
    mock_control: &MockControlState,
    tenant_id: &str,
    prompt: &str,
) -> (String, TenantKey) {
    let session_id = Uuid::new_v4().to_string();
    let tenant_key = TenantKey::new(tenant_id.to_string(), None);

    let session = Session {
        id: session_id.clone(),
        tenant_id: Some(tenant_id.to_string()),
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
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: WorkspaceInfo {
            snapshot_provider: "git".to_string(),
            mount_path: "/tmp".to_string(),
            host: None,
            devcontainer_details: None,
            snapshot_preference: vec![],
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Running,
        started_at: None,
        ended_at: None,
        parent_session_ids: Vec::new(),
        continues_from: None,
        forked_from: None,
        agentfs_branch_id: None,
        base_snapshot: None,
        starting_point_selection: None,
        starting_point_fallback_reason: None,
        head_snapshot: None,
        links: SessionLinks {
            self_link: format!("/api/v1/sessions/{}", session_id),
            events: format!("/api/v1/sessions/{}/events", session_id),
            logs: format!("/api/v1/sessions/{}/logs", session_id),
        },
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

/// The S1 honesty guard. See the module doc comment for the invariant.
#[tokio::test]
#[serial(m9_sse)]
async fn external_share_token_cannot_reach_owner_only_surfaces() {
    let (base, handle, _sock, mock_control, _stub) = spawn_multi_tenant_server().await;
    let client = Client::new();

    // (1) A session owned by tenant A, whose prompt AND event stream carry
    // recognizable secrets. If a future bug wired `st` into an owner-only
    // surface, those secrets would leak verbatim (the owner-only handlers have
    // NO redaction on the external path).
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

    // (3) The owner-only, un-redacted data surfaces. Each is probed with the
    // `st` token but without tenant A's authority.
    let session_scoped: Vec<(&str, String)> = vec![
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
    // `/snapshots` is tenant-scoped by query, not by path; it is listed in the
    // owner-only set. It is probed separately because a wrong-tenant caller sees
    // its OWN (empty) list rather than a 404.
    let snapshots_url = format!(
        "{}/api/v1/snapshots?st={}&session_id={}",
        base, token, session_id
    );

    let leaks = |body: &str| body.contains(AWS_KEY) || body.contains(GITHUB_TOKEN);

    // (3a) NO JWT — the `st` token is not consulted by the tenant middleware, so
    // an `st`-only caller is rejected (401) before any handler runs. This is the
    // load-bearing guard: the share token ALONE cannot reach these surfaces.
    for (name, url) in &session_scoped {
        let resp = client.get(url).send().await.expect("no-jwt request");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_eq!(
            status,
            reqwest::StatusCode::UNAUTHORIZED,
            "SECURITY: `st`-only (no JWT) reached owner-only /{name} (status {status}); \
             an external share token must NOT authorize this surface. body={body}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: owner-only /{name} leaked a secret to an `st`-only caller: {body}"
        );
    }
    {
        let resp = client.get(&snapshots_url).send().await.expect("no-jwt snapshots");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_eq!(
            status,
            reqwest::StatusCode::UNAUTHORIZED,
            "SECURITY: `st`-only (no JWT) reached owner-only /snapshots (status {status}); body={body}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: owner-only /snapshots leaked a secret to an `st`-only caller: {body}"
        );
    }

    // (3b) A DIFFERENT tenant's JWT (tenant B) — the middleware admits the valid
    // JWT, but the handler's `require_tenant_session` refuses a session tenant B
    // does not own. It must NOT return tenant A's data.
    for (name, url) in &session_scoped {
        let resp = client
            .get(url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("tenant-b request");
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        assert_ne!(
            status,
            reqwest::StatusCode::OK,
            "SECURITY: tenant B + `st` reached owner-only /{name} (status {status}); \
             a non-owning tenant must NOT read tenant A's data. body={body}"
        );
        assert!(
            matches!(status.as_u16(), 401 | 403 | 404),
            "owner-only /{name} for a wrong-tenant caller should be 401/403/404; got {status}"
        );
        assert!(
            !leaks(&body),
            "SECURITY: owner-only /{name} leaked tenant A's secret to tenant B: {body}"
        );
    }
    {
        // Snapshots: tenant B sees its OWN (empty) list, never tenant A's data.
        let resp = client
            .get(&snapshots_url)
            .header("Authorization", format!("Bearer {}", token_b))
            .send()
            .await
            .expect("tenant-b snapshots");
        let body = resp.text().await.unwrap_or_default();
        assert!(
            !leaks(&body),
            "SECURITY: /snapshots leaked tenant A's secret to tenant B: {body}"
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
    let (base, handle, _sock, mock_control, _stub) =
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
    let (base2, handle2, _sock2, mc2, _stub2) = spawn_multi_tenant_server().await;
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
