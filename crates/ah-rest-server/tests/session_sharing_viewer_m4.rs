// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-Only Viewer runtime (Session-Sharing **M4**) REST e2e tests.
//!
//! These exercise the real SSE event stream (`GET /api/v1/sessions/{id}/events`)
//! as the read-only viewer consumes it:
//!
//! * `e2e_late_joiner_replays_then_tails_live` — a viewer joining mid-run
//!   replays the full history from the durable `after=` cursor, then follows
//!   live updates over the same connection.
//! * `test_shared_view_redacts_secrets` — a grantee's shared view
//!   (`?view=shared`) has secret/credential values scrubbed by the server-side
//!   content-redaction filter, while the owner's own view (no param) still sees
//!   them.
//!
//! References:
//! - specs/Session-Sharing.md §"Read-Only Viewer"
//! - milestones/Session-Sharing.milestones.org M4
//!
//! @tag session-sharing viewer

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
use serde_json::Value;
use serial_test::serial;
use tokio::sync::broadcast;
use tokio::time::timeout;
use uuid::Uuid;

// A recognizable secret in each shape the content-redaction filter must catch.
const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const GITHUB_TOKEN: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

async fn spawn_mock_server_with_control() -> (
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
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after epoch")
        .as_nanos();
    let dir = std::path::PathBuf::from("target/test-logs/session-sharing-viewer-m4");
    std::fs::create_dir_all(&dir).expect("create test log dir");
    let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
    std::fs::write(&path, contents).expect("write test log");
    path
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

#[derive(Debug, Clone)]
struct ParsedSseEvent {
    json: Option<Value>,
}

impl ParsedSseEvent {
    fn message(&self) -> Option<&str> {
        self.json.as_ref()?.get("message")?.as_str()
    }
    fn event_type(&self) -> Option<&str> {
        self.json.as_ref()?.get("type")?.as_str()
    }
}

async fn collect_sse_events(
    client: &Client,
    sse_url: &str,
    max_events: usize,
    timeout_duration: Duration,
) -> Vec<ParsedSseEvent> {
    collect_sse_events_from_request(client.get(sse_url), max_events, timeout_duration).await
}

async fn collect_sse_events_from_request(
    request: reqwest::RequestBuilder,
    max_events: usize,
    timeout_duration: Duration,
) -> Vec<ParsedSseEvent> {
    let response = request.send().await.expect("SSE connection");
    assert!(
        response.status().is_success(),
        "SSE connection should succeed"
    );

    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut events: Vec<ParsedSseEvent> = Vec::new();

    let collection_future = async {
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
                    let json = serde_json::from_str::<Value>(&data).ok();
                    events.push(ParsedSseEvent { json });
                    if events.len() >= max_events {
                        return;
                    }
                }
            }
        }
    };

    let _ = timeout(timeout_duration, collection_future).await;
    events
}

fn log_event(message: &str, ts: u64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, message.to_string(), None, ts)
}

/// A viewer joining mid-run replays the full history from the durable `after=`
/// cursor, then follows live updates over the same open connection.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_late_joiner_replays_then_tails_live() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    let (session_id, tenant_key) = create_mock_session(&mock_control, "late joiner test");

    // The run has already produced three events before any viewer connects.
    let base_ts = Utc::now().timestamp_millis() as u64;
    let history = [
        "step.one: cloned repo",
        "step.two: ran build",
        "step.three: build succeeded",
    ];
    if let Some(mut tenant) = mock_control.get_tenant_mut(&tenant_key) {
        for (i, msg) in history.iter().enumerate() {
            tenant.push_event(&session_id, log_event(msg, base_ts + i as u64));
        }
    }

    // A late joiner attaches at `after=0`: it must first replay all history.
    // While the connection stays open, the run continues and two live events
    // are pushed — the viewer must then tail them.
    let sse_url = format!("{}/api/v1/sessions/{}/events?after=0", base_url, session_id);

    let pusher_control = mock_control.clone();
    let pusher_session = session_id.clone();
    let pusher_tenant = tenant_key.clone();
    let live = ["step.four: opened PR", "step.five: PR merged"];
    let event_pusher = tokio::spawn(async move {
        // Give the late joiner time to connect and drain the replayed history.
        tokio::time::sleep(Duration::from_millis(400)).await;
        if let Some(mut tenant) = pusher_control.get_tenant_mut(&pusher_tenant) {
            for (i, msg) in live.iter().enumerate() {
                tenant.push_event(&pusher_session, log_event(msg, base_ts + 100 + i as u64));
            }
        }
    });

    let collected = collect_sse_events(&client, &sse_url, 5, Duration::from_secs(5)).await;
    let _ = event_pusher.await;

    let messages: Vec<String> = collected
        .iter()
        .filter(|e| e.event_type() == Some("log"))
        .filter_map(|e| e.message().map(str::to_string))
        .collect();

    // Full history replayed from the start-of-history cursor, in order.
    for msg in history {
        assert!(
            messages.iter().any(|m| m.contains(msg)),
            "late joiner should replay history event {:?}; got {:?}",
            msg,
            messages
        );
    }
    // Then the live tail arrived on the same connection.
    for msg in live {
        assert!(
            messages.iter().any(|m| m.contains(msg)),
            "late joiner should tail live event {:?}; got {:?}",
            msg,
            messages
        );
    }

    // Ordering: every replayed history event precedes every live event.
    let idx = |needle: &str| messages.iter().position(|m| m.contains(needle)).unwrap();
    assert!(
        idx("step.three") < idx("step.four"),
        "replayed history must precede the live tail; got {:?}",
        messages
    );

    handle.abort();
}

/// The durable `after=<cursor>` cursor lets a reconnecting viewer resume from
/// where it left off instead of re-replaying the whole history.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_viewer_resumes_from_durable_cursor() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    let (session_id, tenant_key) = create_mock_session(&mock_control, "cursor resume test");

    let base_ts = Utc::now().timestamp_millis() as u64;
    let history = ["evt.a", "evt.b", "evt.c", "evt.d"];
    if let Some(mut tenant) = mock_control.get_tenant_mut(&tenant_key) {
        for (i, msg) in history.iter().enumerate() {
            tenant.push_event(&session_id, log_event(msg, base_ts + i as u64));
        }
    }

    // Resume after cursor 2 (events get 1-based cursors): only evt.c and evt.d
    // (cursors 3 and 4) should replay.
    let sse_url = format!("{}/api/v1/sessions/{}/events?after=2", base_url, session_id);
    let collected = collect_sse_events(&client, &sse_url, 2, Duration::from_secs(3)).await;
    let messages: Vec<String> =
        collected.iter().filter_map(|e| e.message().map(str::to_string)).collect();

    assert!(
        messages.iter().any(|m| m.contains("evt.c"))
            && messages.iter().any(|m| m.contains("evt.d")),
        "resume should replay events after the cursor; got {:?}",
        messages
    );
    assert!(
        !messages.iter().any(|m| m.contains("evt.a") || m.contains("evt.b")),
        "resume must not re-replay events before the cursor; got {:?}",
        messages
    );

    handle.abort();
}

/// The public durable-stream contract accepts both the canonical `from` query
/// and browser/EventSource reconnects through `Last-Event-ID`. Query state is
/// explicit and therefore takes precedence over a stale reconnect header.
#[tokio::test]
#[serial(m9_sse)]
async fn e2e_viewer_resumes_from_public_cursor_contract() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();
    let (session_id, tenant_key) = create_mock_session(&mock_control, "public cursor contract");

    let base_ts = Utc::now().timestamp_millis() as u64;
    if let Some(mut tenant) = mock_control.get_tenant_mut(&tenant_key) {
        for (i, message) in ["evt.a", "evt.b", "evt.c", "evt.d"].iter().enumerate() {
            tenant.push_event(&session_id, log_event(message, base_ts + i as u64));
        }
    }

    let endpoint = format!("{}/api/v1/sessions/{}/events", base_url, session_id);
    let from_events = collect_sse_events_from_request(
        client.get(format!("{endpoint}?after=0&from=2")).header("Last-Event-ID", "1"),
        2,
        Duration::from_secs(3),
    )
    .await;
    let header_events = collect_sse_events_from_request(
        client.get(&endpoint).header("Last-Event-ID", "2"),
        2,
        Duration::from_secs(3),
    )
    .await;
    let messages = |events: &[ParsedSseEvent]| {
        events
            .iter()
            .filter_map(|event| event.message().map(str::to_string))
            .collect::<Vec<_>>()
    };
    let from_messages = messages(&from_events);
    let header_messages = messages(&header_events);
    let log = write_test_log(
        "e2e_viewer_resumes_from_public_cursor_contract",
        &format!(
            "from query messages: {from_messages:?}\nLast-Event-ID messages: {header_messages:?}\n"
        ),
    );

    assert_eq!(
        from_messages,
        ["evt.c", "evt.d"],
        "from must override both legacy after and Last-Event-ID; log={}",
        log.display()
    );
    assert_eq!(
        header_messages,
        ["evt.c", "evt.d"],
        "Last-Event-ID must resume after the acknowledged event; log={}",
        log.display()
    );

    handle.abort();
}

/// Secret/credential values are scrubbed from a grantee's shared view
/// (`?view=shared`) by the server-side content-redaction filter, while the
/// owner's own view (no param) still contains them. Both views read the same
/// session's real SSE event stream.
#[tokio::test]
#[serial(m9_sse)]
async fn test_shared_view_redacts_secrets() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    let (session_id, tenant_key) = create_mock_session(&mock_control, "redaction test");

    // The run emitted output containing credentials — recorded verbatim in the
    // owner's stream.
    let base_ts = Utc::now().timestamp_millis() as u64;
    let secret_msgs = [
        format!("configuring deploy with {AWS_KEY}"),
        format!("cloned using token {GITHUB_TOKEN}"),
        "benign: build finished in 3s".to_string(),
    ];
    if let Some(mut tenant) = mock_control.get_tenant_mut(&tenant_key) {
        for (i, msg) in secret_msgs.iter().enumerate() {
            tenant.push_event(&session_id, log_event(msg, base_ts + i as u64));
        }
    }

    // Owner view: no scope param → unredacted.
    let owner_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);
    let owner = collect_sse_events(&client, &owner_url, 3, Duration::from_secs(3)).await;
    let owner_text = owner
        .iter()
        .filter_map(|e| e.message().map(str::to_string))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        owner_text.contains(AWS_KEY),
        "owner view must show the AWS key verbatim; got {owner_text:?}"
    );
    assert!(
        owner_text.contains(GITHUB_TOKEN),
        "owner view must show the GitHub token verbatim; got {owner_text:?}"
    );

    // Grantee (shared) view: `?view=shared` → the redaction filter scrubs
    // secrets while leaving benign content and event structure intact.
    let shared_url = format!(
        "{}/api/v1/sessions/{}/events?view=shared",
        base_url, session_id
    );
    let shared = collect_sse_events(&client, &shared_url, 3, Duration::from_secs(3)).await;
    let shared_text = shared
        .iter()
        .filter_map(|e| e.message().map(str::to_string))
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        !shared_text.contains(AWS_KEY),
        "shared view MUST NOT contain the AWS key; got {shared_text:?}"
    );
    assert!(
        !shared_text.contains(GITHUB_TOKEN),
        "shared view MUST NOT contain the GitHub token; got {shared_text:?}"
    );
    // The stream is still delivered — only the secret values are masked.
    assert!(
        shared_text.contains("[AWS_KEY_REDACTED]") || shared_text.contains("[REDACTED]"),
        "shared view should carry a redaction placeholder; got {shared_text:?}"
    );
    assert!(
        shared_text.contains("build finished in 3s"),
        "shared view should preserve benign content; got {shared_text:?}"
    );
    // The viewer still received all three events (redaction filters content,
    // not delivery).
    assert_eq!(
        shared.iter().filter(|e| e.event_type() == Some("log")).count(),
        3,
        "grantee should receive every event, just redacted"
    );

    handle.abort();
}
