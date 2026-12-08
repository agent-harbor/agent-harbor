// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M12** REST e2e test — CLI/TUI share surfaces reuse the
//! WebUI (M5/M6) endpoints with no divergent link shape.
//!
//! `e2e_cli_and_tui_share_reuse_webui_endpoints` proves the open-core reuse:
//! a share minted against the **same** `POST /api/v1/sessions/{id}/shares`
//! endpoint the CLI (`ah session share`) and the TUI Share popup post to (both
//! through `RestClient::create_session_share`, exercised in
//! `ah-cli/tests/session_share.rs` and `ah-tui/tests/share_popup.rs`) is:
//!
//! * minted under the server's configured `service-base-url` origin (M5), so
//!   the permalink is the stable `<origin>/s/<id>?st=<token>` shape the WebUI
//!   mints — not a divergent CLI/TUI-only link;
//! * openable at that same `/s/<id>?st=` route (live SSE replay); and
//! * present in the `GET .../shares` list (the Manage roster the CLI
//!   `share list` and the TUI Manage page read).
//!
//! The mint is issued over HTTP with the identical `MintShareRequest` body the
//! CLI/TUI build, against the real in-process rest-server (a real in-memory
//! `Database`, so the `share_grants` row is genuinely persisted).
//!
//! References:
//! - specs/Session-Sharing.md §"Sharing from the CLI and TUI"
//! - milestones/Session-Sharing.milestones.org M12
//!
//! @tag session-sharing cli tui permalink

mod common;

use std::{collections::HashMap, net::TcpListener, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, TaskInfo, VcsInfo, WorkspaceInfo,
};
use ah_rest_server::{
    Server, ServerConfig,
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

const CONFIGURED_ORIGIN: &str = "https://ah.example.com";

async fn spawn_server_with_origin(
    origin: &str,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    tempfile::TempDir,
    MockControlState,
) {
    let socket_dir = set_unique_socket_dir();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    // Configure the external origin exactly as a self-hosted server / the WebUI
    // deployment would (M5), so minted permalinks carry that origin.
    let config = ServerConfig {
        bind_addr: addr,
        enable_cors: true,
        public_base_url: Some(origin.to_string()),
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

/// A share minted via the CLI/TUI mint path (the same
/// `POST /api/v1/sessions/{id}/shares` the WebUI posts to) is minted under the
/// server's configured origin, is openable at the same `/s/<id>?st=` route, and
/// appears in the `GET .../shares` list — proving CLI/TUI/WebUI share the M5/M6
/// surface with no divergent link shape.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_cli_and_tui_share_reuse_webui_endpoints() {
    let (base, handle, _sock, mock_control) = spawn_server_with_origin(CONFIGURED_ORIGIN).await;
    let client = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "cli/tui share reuse");
    push_events(
        &mock_control,
        &tenant,
        &session_id,
        &["cli.step.one", "cli.step.two"],
    );

    // Mint through the SAME endpoint + request body the CLI (`ah session share`)
    // and the TUI Share popup post via `RestClient::create_session_share`.
    let mint_body = json!({ "mode": "view", "scope": "org_members" });
    let resp = client
        .post(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .json(&mint_body)
        .send()
        .await
        .expect("mint request");
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let minted: Value = resp.json().await.unwrap();
    let token = minted["token"].as_str().expect("token").to_string();
    let permalink = minted["permalink"].as_str().expect("permalink").to_string();
    let grant_id = minted["grant"]["id"].as_str().expect("grant id").to_string();

    // (1) The permalink uses the configured origin and the stable WebUI shape —
    // no divergent CLI/TUI-only link.
    assert_eq!(
        permalink,
        format!("{}/s/{}?st={}", CONFIGURED_ORIGIN, session_id, token),
        "the minted permalink must be the WebUI `<origin>/s/<id>?st=` shape"
    );

    // (2) The same link is openable at the `/s/<id>?st=` route (against the live
    // server bind — the origin is the configured external domain, but the route
    // and token are identical). Replays the recorded history.
    let s_url = format!("{}/s/{}?st={}&after=0", base, session_id, token);
    let streamed = collect_sse_messages(&client, &s_url, 2, Duration::from_secs(4)).await;
    for m in ["cli.step.one", "cli.step.two"] {
        assert!(
            streamed.iter().any(|x| x.contains(m)),
            "the /s permalink must stream the session history; missing {m}; got {streamed:?}"
        );
    }

    // (3) The grant appears in the shares list (the CLI `share list` / TUI Manage
    // roster surface).
    let list: Value = client
        .get(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shares = list["shares"].as_array().expect("shares array");
    assert!(
        shares.iter().any(|g| g["id"].as_str() == Some(grant_id.as_str())),
        "the minted grant must appear in the shares list; got {shares:?}"
    );

    // (4) Revoke via the same endpoint the CLI `share revoke` / TUI Manage use,
    // and confirm the token stops resolving.
    let del = client
        .delete(format!(
            "{}/api/v1/sessions/{}/shares/{}",
            base, session_id, grant_id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);
    let resolve = client
        .get(format!(
            "{}/api/v1/shared/{}?st={}",
            base, session_id, token
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(
        resolve.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a revoked token must stop resolving"
    );

    handle.abort();
}

/// `ah session join <permalink>` terminal counterpart (Session-Sharing "ah
/// session join" S3): a `view` link minted on the server is joined through the
/// **rest-client joiner** the CLI uses — `RestClient::resolve_shared` returns the
/// scoped `SharedViewDescriptor`, and `RestClient::stream_shared_events` (the
/// auth-free `/s/{id}?st=` SSE) replays the seeded session events from cursor 0.
/// This is the terminal analog of `e2e_cli_and_tui_share_reuse_webui_endpoints`,
/// exercising the exact client methods the `join_remote_share` command drives
/// (the TUI render itself is covered headlessly by the `shared_view_join`
/// ah-tui test — the binary path needs a TTY).
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_cli_minted_link_joined_in_tui() {
    use ah_rest_api_contract::sharing::ShareMode;
    use ah_rest_client::{RestClient, auth::AuthConfig};

    let (base, handle, _sock, mock_control) = spawn_server_with_origin(CONFIGURED_ORIGIN).await;
    let http = Client::new();
    let (session_id, tenant) = create_mock_session(&mock_control, "terminal join view share");
    let seeded = ["join.event.one", "join.event.two", "join.event.three"];
    push_events(&mock_control, &tenant, &session_id, &seeded);

    // Mint a `view` share exactly as `ah session share` does.
    let mint_body = json!({ "mode": "view", "scope": "org_members" });
    let minted: Value = http
        .post(format!("{}/api/v1/sessions/{}/shares", base, session_id))
        .json(&mint_body)
        .send()
        .await
        .expect("mint request")
        .json()
        .await
        .expect("mint json");
    let token = minted["token"].as_str().expect("token").to_string();

    // The rest-client joiner points at the live bind (the CLI builds this from
    // the permalink origin / `--server`).
    let client = RestClient::from_url(&base, AuthConfig::default()).expect("rest client");

    // (1) resolve_shared → the scoped descriptor the viewer renders. The `st`
    // token is the sole authorization (no identity headers).
    let descriptor = client
        .resolve_shared(&session_id, &token, Some(ShareMode::View))
        .await
        .expect("resolve_shared");
    assert_eq!(descriptor.session_id, session_id);
    assert_eq!(descriptor.mode, ShareMode::View);
    assert!(descriptor.live, "a running session resolves as live");
    assert!(
        !descriptor.redacted,
        "an org_members (internal) scope is not redaction-forced"
    );

    // (2) stream_shared_events(after=0) → replays the seeded history, exactly the
    // stream the join bridge thread drains into the viewer.
    let mut stream = client
        .stream_shared_events(&session_id, &token, Some(0))
        .await
        .expect("stream_shared_events");

    let mut streamed: Vec<String> = Vec::new();
    let collect = async {
        while streamed.len() < seeded.len() {
            match stream.next().await {
                Some(Ok(event)) => {
                    // Match the seeded messages by their serialized form so the
                    // assertion is independent of the log-event field layout.
                    let json = serde_json::to_string(&event).unwrap_or_default();
                    for m in seeded {
                        if json.contains(m) && !streamed.iter().any(|s| s == m) {
                            streamed.push(m.to_string());
                        }
                    }
                }
                Some(Err(_)) | None => break,
            }
        }
    };
    let _ = timeout(Duration::from_secs(5), collect).await;

    for m in seeded {
        assert!(
            streamed.iter().any(|s| s == m),
            "the joined /s stream must replay seeded event {m}; got {streamed:?}"
        );
    }

    handle.abort();
}
