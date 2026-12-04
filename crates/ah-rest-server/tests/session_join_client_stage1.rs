// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session join` Stage 1 — rest-client joiner methods exercised against the
//! live in-process rest-server handlers.
//!
//! Mints a `view` share (the same `POST /api/v1/sessions/{id}/shares` the CLI/TUI
//! use), then proves the new [`RestClient`] joiner methods work end-to-end:
//!
//! * `resolve_shared` returns the scoped [`SharedViewDescriptor`]; and
//! * `stream_shared_events` yields the seeded session events over the stable
//!   `/s/<id>?st=` permalink route.
//!
//! @tag session-sharing session-join permalink

mod common;

use std::{collections::HashMap, net::TcpListener, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::sharing::{MintShareRequest, ShareMode, ShareScope};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    mock_control::{MockControlState, TenantKey},
    mock_dependencies::MockServerDependencies,
};
use chrono::Utc;
use common::acp::set_unique_socket_dir;
use futures::StreamExt;
use serial_test::serial;
use tokio::sync::broadcast;
use uuid::Uuid;

const CONFIGURED_ORIGIN: &str = "https://ah.example.com";

async fn spawn_server() -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
) {
    let socket_dir = set_unique_socket_dir();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        public_base_url: Some(CONFIGURED_ORIGIN.to_string()),
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let mock_control = deps.mock_control_state.clone();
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
            panic!("server did not become healthy at {}", healthz);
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

/// The rest-client joiner methods resolve a minted `view` share and stream its
/// seeded events over the `/s/` permalink route.
#[tokio::test]
#[serial(m9_sse)]
async fn client_resolves_and_streams_a_view_share() {
    let (base, handle, _sock, mock_control) = spawn_server().await;
    let (session_id, tenant) = create_mock_session(&mock_control, "join stage1 client");
    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &["join.step.one", "join.step.two"],
    );

    let client = RestClient::from_url(&base, AuthConfig::default()).expect("client");

    // Mint a `view` / `org_members` share via the same endpoint the CLI/TUI use.
    let minted = client
        .create_session_share(
            &session_id,
            &MintShareRequest {
                mode: ShareMode::View,
                scope: ShareScope::OrgMembers,
                expires_at: None,
                max_drivers: None,
                approval_policy: None,
            },
        )
        .await
        .expect("mint view share");
    let token = minted.token.clone();

    // (1) `resolve_shared` returns the scoped descriptor.
    let descriptor =
        client.resolve_shared(&session_id, &token, None).await.expect("resolve shared");
    assert_eq!(descriptor.session_id, session_id);
    assert_eq!(descriptor.mode, ShareMode::View);
    assert_eq!(descriptor.scope, ShareScope::OrgMembers);
    assert!(descriptor.live, "the mock session is Running");
    assert!(
        !descriptor.redacted,
        "org_members is internal — no forced redaction"
    );

    // (2) `stream_shared_events` yields the seeded events over `/s/`.
    let mut stream = client
        .stream_shared_events(&session_id, &token, Some(0))
        .await
        .expect("stream shared events");

    // Read until both seeded events arrived or the stream ended. No wall-clock
    // bound: a 5-second `timeout` here used to give up on a loaded host and
    // then fail the assertion below as if the history had not been replayed.
    // A stream that stops early is reported with its error; one that never
    // delivers is a hang, which nextest's per-test timeout reports.
    let mut seen: Vec<String> = Vec::new();
    let mut ended = None;
    while seen.len() < 2 {
        match stream.next().await {
            Some(Ok(event)) => {
                let v = serde_json::to_value(&event).expect("event json");
                if let Some(m) = v.get("message").and_then(|m| m.as_str()) {
                    seen.push(m.to_string());
                }
            }
            Some(Err(error)) => {
                ended = Some(format!("stream error: {error}"));
                break;
            }
            None => {
                ended = Some("stream closed".to_string());
                break;
            }
        }
    }

    for m in ["join.step.one", "join.step.two"] {
        assert!(
            seen.iter().any(|x| x.contains(m)),
            "the /s permalink stream must replay the seeded history; missing {m}; got {seen:?} \
             ({})",
            ended.as_deref().unwrap_or("stream still open")
        );
    }

    // (3) A revoked / invalid token surfaces as a server error (fail-closed).
    let bogus = client.resolve_shared(&session_id, "not-a-real-token", None).await;
    assert!(bogus.is_err(), "an invalid token must not resolve");

    handle.abort();
}
