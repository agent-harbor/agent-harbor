// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M6** REST e2e tests — permalinks, capability tokens, and
//! the access-control baseline.
//!
//! These exercise the real REST surface against the mock server (whose
//! `AppState` carries a real in-memory `Database`, so `share_grants` rows and
//! audit rows are genuinely persisted and the sqlx migration runs):
//!
//! * `test_permalink_stable_across_live_to_completed` — the same `/s/<id>?st=`
//!   link streams the live history while running and still serves the recorded
//!   history after the session reaches a terminal status.
//! * `test_share_token_scope_enforced` — a `view` token cannot reach
//!   drive/suggest; an expired or revoked token is rejected while the owner's
//!   own event stream is unaffected.
//! * `test_viewer_role_cannot_mint_share` — a workspace `viewer` is denied
//!   minting; `operator`+ is allowed.
//! * `test_external_scope_forces_redaction_with_preview` — a scope broader than
//!   `org_members` forces secret redaction on the grantee stream and the mint /
//!   dry-run preview reports the forced redaction.
//! * `e2e_permalink_survives_resume_and_migration` — a link minted before a
//!   resume / OS-migration still resolves to the same session afterward.
//!
//! References:
//! - specs/Session-Sharing.md §"Permalink and Token Model" / §"Access Control"
//! - milestones/Session-Sharing.milestones.org M6
//!
//! @tag session-sharing permalink token

mod common;

use std::sync::Arc;
use std::{collections::HashMap, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::sharing::WorkspaceRole;
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    Server, ServerConfig,
    grantee_resolver::StubGranteeResolver,
    mock_control::{MockControlState, TenantKey},
    mock_dependencies::MockServerDependencies,
};
use chrono::Utc;
use common::acp::set_unique_socket_dir;
use futures::StreamExt;
use reqwest::Client;
use serde_json::{Value, json};
use serial_test::serial;
use tokio::sync::broadcast;
use tokio::time::timeout;
use uuid::Uuid;

const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

async fn spawn_mock_server_with_control() -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
    Arc<StubGranteeResolver>,
) {
    let socket_dir = set_unique_socket_dir();

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("ephemeral bind address"),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mock_control = deps.mock_control_state.clone();
    // Org-context M3 S4: authority is resolved server-side. A `StubGranteeResolver`
    // (default `owner`) stands in for the resolved caller; the role-gate test flips
    // it per request. No `x-ah-*` authority header is consulted.
    let stub = Arc::new(StubGranteeResolver::owner());
    let server = Server::with_state(
        config,
        deps.with_grantee_resolver(stub.clone()).into_state(),
    )
    .await
    .expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });

    wait_for_health(&bind).await;

    (bind, handle, socket_dir, mock_control, stub)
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
            panic!("mock server did not become healthy at {}", healthz);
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

/// Mark the mock session terminal (status = Completed) and record a terminal
/// status event, simulating the session ending.
fn complete_session(mock_control: &MockControlState, tenant: &TenantKey, session_id: &str) {
    let ts = Utc::now().timestamp_millis() as u64;
    if let Some(mut t) = mock_control.get_tenant_mut(tenant) {
        if let Some(session) = t.get_session_mut(session_id) {
            session.status = SessionStatus::Completed;
        }
        t.push_event(
            session_id,
            SessionEvent::status(SessionStatus::Completed, ts),
        );
    }
}

async fn mint(client: &Client, base: &str, session_id: &str, body: Value) -> reqwest::Response {
    let url = format!("{}/api/v1/sessions/{}/shares", base, session_id);
    client.post(&url).json(&body).send().await.expect("mint request")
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

/// The same `/s/<id>?st=` permalink streams the live history while running and
/// still serves the recorded history after the session reaches a terminal
/// status — a stable, declarative route across the live→completed transition.
#[tokio::test]
#[serial(m9_sse)]
async fn test_permalink_stable_across_live_to_completed() {
    let (base, handle, _sock, mock_control, _stub) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "stable permalink");

    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &["step.one", "step.two", "step.three"],
    );

    // Mint an org_members (internal, no forced redaction) view grant.
    let resp = mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "org_members" }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let token = minted["token"].as_str().expect("token").to_string();
    let permalink = minted["permalink"].as_str().expect("permalink").to_string();
    // The permalink is the stable /s/<id>?st=<token> form against the configured origin.
    assert!(
        permalink.contains(&format!("/s/{}?st={}", session_id, token)),
        "permalink should be the stable /s route; got {permalink}"
    );

    // Phase 1 — LIVE: the /s/<id> link streams the running session's history.
    let s_url = format!("{}/s/{}?st={}&after=0", base, session_id, token);
    let live = collect_sse_messages(&client, &s_url, 3, Duration::from_secs(4)).await;
    for m in ["step.one", "step.two", "step.three"] {
        assert!(
            live.iter().any(|x| x.contains(m)),
            "live phase must stream {m}; got {live:?}"
        );
    }

    // The descriptor reports the session live while running.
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
    assert_eq!(
        desc["live"],
        json!(true),
        "session should be live while running"
    );

    // End the session (terminal status).
    complete_session(&mock_control, &tenant, &session_id);

    // Phase 2 — COMPLETED: the SAME link still serves the recorded history.
    let replay = collect_sse_messages(&client, &s_url, 3, Duration::from_secs(4)).await;
    for m in ["step.one", "step.two", "step.three"] {
        assert!(
            replay.iter().any(|x| x.contains(m)),
            "completed phase must replay {m}; got {replay:?}"
        );
    }
    let desc2: Value = client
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
    assert_eq!(
        desc2["live"],
        json!(false),
        "session should be completed after end"
    );
    assert_eq!(desc2["sessionId"], json!(session_id));

    handle.abort();
}

/// A `view` token cannot reach drive/suggest; an expired or revoked token is
/// rejected — while the session's own (owner) event stream is unaffected.
#[tokio::test]
#[serial(m9_sse)]
async fn test_share_token_scope_enforced() {
    let (base, handle, _sock, mock_control, _stub) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "scope enforcement");
    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &["owner.evt.a", "owner.evt.b"],
    );

    // Mint a VIEW grant.
    let resp = mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "signed_in" }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let token = minted["token"].as_str().unwrap().to_string();
    let grant_id = minted["grant"]["id"].as_str().unwrap().to_string();

    let shared = |mode: &str| {
        format!(
            "{}/api/v1/shared/{}?st={}&mode={}",
            base, session_id, token, mode
        )
    };

    // A view token requesting drive/suggest is rejected (403 InsufficientMode).
    for mode in ["drive", "suggest"] {
        let r = client.get(shared(mode)).send().await.unwrap();
        assert_eq!(
            r.status(),
            reqwest::StatusCode::FORBIDDEN,
            "view token must not reach {mode}"
        );
    }
    // View is authorized.
    let r = client.get(shared("view")).send().await.unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::OK);

    // Revoke the grant → the token is rejected.
    let del = client
        .delete(format!(
            "{}/api/v1/sessions/{}/shares/{}",
            base, session_id, grant_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);
    let r = client.get(shared("view")).send().await.unwrap();
    assert_eq!(
        r.status(),
        reqwest::StatusCode::FORBIDDEN,
        "revoked token must be rejected"
    );

    // The session itself is unaffected: the owner's own event stream still works.
    let owner = collect_sse_messages(
        &client,
        &format!("{}/api/v1/sessions/{}/events?after=0", base, session_id),
        2,
        Duration::from_secs(3),
    )
    .await;
    assert!(
        owner.iter().any(|m| m.contains("owner.evt.a")),
        "owner stream must be unaffected by revocation; got {owner:?}"
    );

    // An EXPIRED token (expiresAt in the past) is rejected.
    let past = Utc::now().timestamp() - 60;
    let resp = mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "signed_in", "expiresAt": past }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let expired_token = minted["token"].as_str().unwrap();
    let r = client
        .get(format!(
            "{}/api/v1/shared/{}?st={}",
            base, session_id, expired_token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        reqwest::StatusCode::FORBIDDEN,
        "expired token must be rejected"
    );

    handle.abort();
}

/// A workspace `viewer` is denied minting; `operator`+ (and the default owner)
/// is allowed.
#[tokio::test]
#[serial(m9_sse)]
async fn test_viewer_role_cannot_mint_share() {
    let (base, handle, _sock, mock_control, stub) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, _tenant) = create_mock_session(&mock_control, "role gate");

    let body = json!({ "mode": "view", "scope": "org_members" });

    // viewer → 403.
    stub.set_role(WorkspaceRole::Viewer);
    let r = mint(&client, &base, &session_id, body.clone()).await;
    assert_eq!(
        r.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a workspace viewer must not mint a share"
    );

    // operator → 201.
    stub.set_role(WorkspaceRole::Operator);
    let r = mint(&client, &base, &session_id, body.clone()).await;
    assert_eq!(
        r.status(),
        reqwest::StatusCode::CREATED,
        "operator may mint"
    );

    // owner (the default) → 201.
    stub.set_role(WorkspaceRole::Owner);
    let r = mint(&client, &base, &session_id, body).await;
    assert_eq!(r.status(), reqwest::StatusCode::CREATED, "owner may mint");

    // A viewer also cannot LIST shares. The role is the server-resolved caller
    // role (via the stub), not any request header.
    stub.set_role(WorkspaceRole::Viewer);
    let r = client
        .get(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), reqwest::StatusCode::FORBIDDEN);

    handle.abort();
}

/// A scope broader than `org_members` forces secret redaction on the grantee
/// stream and the mint (and dry-run) preview reports the forced redaction.
#[tokio::test]
#[serial(m9_sse)]
async fn test_external_scope_forces_redaction_with_preview() {
    let (base, handle, _sock, mock_control, _stub) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "redaction preview");

    let dry_run_url = format!("{}/api/v1/sessions/{}/shares?dryRun=true", base, session_id);

    // Dry-run preview: org_members does NOT force redaction; external DOES.
    let internal: Value = client
        .post(&dry_run_url)
        .json(&json!({ "scope": "org_members" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        internal["preview"]["redactionForced"],
        json!(false),
        "org_members must not force redaction"
    );

    let external_preview: Value = client
        .post(&dry_run_url)
        .json(&json!({ "scope": "anyone_with_link" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        external_preview["preview"]["redactionForced"],
        json!(true),
        "anyone_with_link must force redaction"
    );
    assert!(
        external_preview["preview"]["redactedCategories"]
            .as_array()
            .map(|a| a.iter().any(|c| c == "secrets"))
            .unwrap_or(false),
        "preview must list redacted categories"
    );

    // Real mint of an external grant carries the forced-redaction preview.
    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &[
            &format!("deploying with {AWS_KEY}"),
            "benign: build finished",
        ],
    );
    let resp = mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "anyone_with_link" }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    assert_eq!(minted["preview"]["redactionForced"], json!(true));
    let token = minted["token"].as_str().unwrap().to_string();

    // The grantee stream over /s/<id> is redacted (external scope forces it).
    let msgs = collect_sse_messages(
        &client,
        &format!("{}/s/{}?st={}&after=0", base, session_id, token),
        2,
        Duration::from_secs(4),
    )
    .await;
    let joined = msgs.join("\n");
    assert!(
        !joined.contains(AWS_KEY),
        "external grantee stream MUST redact secrets; got {joined:?}"
    );
    assert!(
        joined.contains("build finished"),
        "benign content should survive redaction; got {joined:?}"
    );

    // The resolve descriptor also reports the grantee stream redacted.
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
    assert_eq!(desc["redacted"], json!(true));

    handle.abort();
}

/// A link minted before a resume / OS-migration still resolves to the same
/// session afterward — the grant is keyed by the preserved session id, so the
/// token survives the leadership change.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_permalink_survives_resume_and_migration() {
    let (base, handle, _sock, mock_control, _stub) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "resume survival");
    push_events(&mock_control, &tenant, &session_id, &["pre.resume.evt"]);

    // Mint the link BEFORE the resume/migration.
    let resp = mint(
        &client,
        &base,
        &session_id,
        json!({ "mode": "view", "scope": "org_members" }),
    )
    .await;
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let token = minted["token"].as_str().unwrap().to_string();

    // The link resolves while running.
    let d1: Value = client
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
    assert_eq!(d1["sessionId"], json!(session_id));

    // Simulate resume / OS-migration: the leader hands off, the session id is
    // preserved, and post-migration activity is appended. (In the mock this is a
    // fresh broadcaster + continued events under the same session id.)
    {
        let (tx, _) = broadcast::channel(128);
        if let Some(mut t) = mock_control.get_tenant_mut(&tenant) {
            t.add_broadcaster(session_id.clone(), tx);
        }
    }
    push_events(&mock_control, &tenant, &session_id, &["post.resume.evt"]);

    // The SAME token still resolves to the SAME session after migration.
    let d2: Value = client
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
    assert_eq!(
        d2["sessionId"],
        json!(session_id),
        "token must survive resume/migration"
    );

    // And the permalink still streams the (now continued) history.
    let msgs = collect_sse_messages(
        &client,
        &format!("{}/s/{}?st={}&after=0", base, session_id, token),
        2,
        Duration::from_secs(4),
    )
    .await;
    assert!(
        msgs.iter().any(|m| m.contains("pre.resume.evt")),
        "post-migration permalink must still replay pre-migration history; got {msgs:?}"
    );

    handle.abort();
}
