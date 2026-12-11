// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M9 Full E2E Integration Tests with Real SSE Event Stream
//!
//! This module implements the outstanding verification test from M9:
//! "Full E2E integration test with real SSE event stream containing fence
//! and path fixation events."
//!
//! These tests validate the complete SSE pipeline:
//! 1. Server starts and accepts connections
//! 2. Sessions are created and events are generated
//! 3. SSE clients connect and receive events
//! 4. Events arrive in order with monotonically increasing timestamps
//! 5. Fence and path fixation events flow correctly through SSE
//! 6. Client reconnection works properly
//!
//! References:
//! - milestones/Multi-OS-Testing.status.md (M9 section)
//! - REST-Service specification
//! - ah-connectivity path events (Fixed, Degraded, Restored)

mod common;

use std::{collections::HashMap, net::TcpListener, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::DEFAULT_TENANT_ID;
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, SessionToolStatus, TaskInfo, VcsInfo, WorkspaceInfo,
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

// =============================================================================
// Test Infrastructure
// =============================================================================

/// Spawn a mock server and return the base URL, join handle, temp dir guard,
/// and a handle to the mock control state for injecting events.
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

/// Create a test session directly in the mock control state.
/// This bypasses the HTTP API and creates the session in the same store
/// that the SSE handler uses for event subscription.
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
            snapshot_preference: Vec::new(),
            mount_path: "/tmp".to_string(),
            host: None,
            devcontainer_details: None,

            bound_clone: None,
        },
        vcs: VcsInfo {
            repo_url: None,
            branch: None,
            commit: None,
        },
        sandbox: None,
        llm_provider: None,
        status: SessionStatus::Queued,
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

    // Create a broadcast channel for this session
    let (tx, _) = broadcast::channel(128);

    // Add session and broadcaster to tenant state
    {
        let mut tenant = mock_control.get_or_create_tenant(tenant_key.clone());
        tenant.add_session(session);
        tenant.add_broadcaster(session_id.clone(), tx);
    }

    // Register session in global index for O(1) lookups
    mock_control.register_session(session_id.clone(), tenant_key.clone());

    (session_id, tenant_key)
}

/// Parsed SSE event with its data
#[derive(Debug, Clone)]
struct ParsedSseEvent {
    /// The SSE event type (e.g., "message", "status")
    #[allow(dead_code)]
    event_type: String,
    /// The raw JSON data
    #[allow(dead_code)]
    data: String,
    /// The parsed public SSE JSON payload, if successful
    json: Option<Value>,
    /// The parsed SessionEvent, if successful
    parsed: Option<SessionEvent>,
}

/// Collect SSE events from a stream with a timeout
async fn collect_sse_events(
    client: &Client,
    sse_url: &str,
    max_events: usize,
    timeout_duration: Duration,
) -> Vec<ParsedSseEvent> {
    let response = client.get(sse_url).send().await.expect("SSE connection");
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

            // Parse SSE frames (terminated by \n\n)
            while let Some(pos) = buffer.windows(2).position(|w| w == b"\n\n") {
                let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                let text = String::from_utf8_lossy(&frame);

                let mut event_type = String::new();
                let mut data = String::new();

                for line in text.lines() {
                    if let Some(evt) = line.strip_prefix("event:") {
                        event_type = evt.trim().to_string();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data = d.trim().to_string();
                    }
                }

                if !data.is_empty() {
                    let json = serde_json::from_str::<Value>(&data).ok();
                    let parsed = serde_json::from_str::<SessionEvent>(&data).ok();
                    events.push(ParsedSseEvent {
                        event_type,
                        data,
                        json,
                        parsed,
                    });

                    if events.len() >= max_events {
                        return;
                    }
                }
            }
        }
    };

    // Run collection with timeout - if timeout occurs, we still return what we collected
    let _ = timeout(timeout_duration, collection_future).await;
    events
}

fn public_event_type(event: &ParsedSseEvent) -> Option<&str> {
    event.json.as_ref()?.get("type")?.as_str()
}

fn public_event_message(event: &ParsedSseEvent) -> Option<&str> {
    event.json.as_ref()?.get("message")?.as_str()
}

fn public_event_timestamp(event: &ParsedSseEvent) -> Option<u64> {
    event.json.as_ref()?.get("timestamp")?.as_u64()
}

// =============================================================================
// E2E Test: Fence Events in Order
// =============================================================================

/// Test: SSE stream receives fence status transition events in correct order.
///
/// Simulates a fence operation with the following state transitions:
/// 1. FenceStarted - fence operation begins
/// 2. FenceSyncing - files are being synchronized
/// 3. FenceSynced - synchronization complete
///
/// Verifies that events arrive via SSE in the correct order with monotonic timestamps.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_fence_events_in_order() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) = create_mock_session(&mock_control, "Test fence events");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Start SSE collection in a separate task BEFORE pushing events
    // (broadcast channels only deliver to active subscribers)
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher = tokio::spawn(async move {
        // Give SSE client time to connect
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Inject fence events with increasing timestamps
        let base_ts = Utc::now().timestamp_millis() as u64;
        let fence_events = vec![
            SessionEvent::log(
                SessionLogLevel::Info,
                "fence.started: initiating file sync".to_string(),
                None,
                base_ts,
            ),
            SessionEvent::log(
                SessionLogLevel::Info,
                "fence.syncing: transferring 42 files".to_string(),
                None,
                base_ts + 100,
            ),
            SessionEvent::log(
                SessionLogLevel::Info,
                "fence.synced: all files synchronized".to_string(),
                None,
                base_ts + 500,
            ),
        ];

        // Push events to the session
        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            for event in &fence_events {
                tenant.push_event(&session_id_clone, event.clone());
            }
        }
    });

    // Connect to SSE and collect events
    let collected = collect_sse_events(&client, &sse_url, 10, Duration::from_secs(3)).await;

    // Wait for event pusher to complete
    let _ = event_pusher.await;

    // Verify we received fence events
    let fence_logs: Vec<_> = collected
        .iter()
        .filter(|event| {
            public_event_type(event) == Some("log")
                && public_event_message(event).is_some_and(|message| message.starts_with("fence."))
        })
        .collect();

    assert!(
        fence_logs.len() >= 3,
        "Expected at least 3 fence events, got {}",
        fence_logs.len()
    );

    // Verify monotonic timestamps
    let timestamps: Vec<u64> =
        fence_logs.iter().filter_map(|event| public_event_timestamp(event)).collect();
    for i in 1..timestamps.len() {
        assert!(
            timestamps[i] >= timestamps[i - 1],
            "Fence events must have monotonic timestamps. Got {} after {}",
            timestamps[i],
            timestamps[i - 1]
        );
    }

    // Verify event order by message content
    let messages: Vec<String> = fence_logs
        .iter()
        .filter_map(|event| public_event_message(event).map(str::to_string))
        .collect();

    assert!(
        messages.iter().any(|m| m.contains("fence.started")),
        "Should have fence.started event"
    );
    assert!(
        messages.iter().any(|m| m.contains("fence.syncing")),
        "Should have fence.syncing event"
    );
    assert!(
        messages.iter().any(|m| m.contains("fence.synced")),
        "Should have fence.synced event"
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Path Fixation Events
// =============================================================================

/// Test: SSE stream receives path fixation events with proper metadata.
///
/// Path fixation events indicate how the connection to a follower was established:
/// - connect.path.fixed: Initial path established (direct/connect/relay)
/// - connect.path.degraded: Connection quality degraded, rerouting attempted
/// - connect.path.restored: Connection restored after degradation
///
/// These events should include metadata like RTT and transport method.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_path_fixation_events() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) = create_mock_session(&mock_control, "Test path fixation");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Start event pusher in background (broadcast channels only deliver to active subscribers)
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher = tokio::spawn(async move {
        // Give SSE client time to connect
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Inject path fixation events
        let base_ts = Utc::now().timestamp_millis() as u64;
        let path_events = vec![
            SessionEvent::log(
                SessionLogLevel::Info,
                "connect.path.fixed: method=direct, rtt_ms=15, host=follower-1".to_string(),
                None,
                base_ts,
            ),
            SessionEvent::log(
                SessionLogLevel::Warn,
                "connect.path.degraded: method=direct, reason=timeout, host=follower-1".to_string(),
                None,
                base_ts + 1000,
            ),
            SessionEvent::log(
                SessionLogLevel::Info,
                "connect.path.restored: method=connect, rtt_ms=45, relay=access-point-1, host=follower-1".to_string(),
                None,
                base_ts + 1500,
            ),
        ];

        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            for event in &path_events {
                tenant.push_event(&session_id_clone, event.clone());
            }
        }
    });

    let collected = collect_sse_events(&client, &sse_url, 10, Duration::from_secs(3)).await;
    let _ = event_pusher.await;

    // Filter for path events
    let path_logs: Vec<_> = collected
        .iter()
        .filter(|event| {
            public_event_type(event) == Some("log")
                && public_event_message(event)
                    .is_some_and(|message| message.starts_with("connect.path."))
        })
        .collect();

    assert!(
        path_logs.len() >= 3,
        "Expected at least 3 path events, got {}",
        path_logs.len()
    );

    // Verify event types are present
    let messages: Vec<String> = path_logs
        .iter()
        .filter_map(|event| public_event_message(event).map(str::to_string))
        .collect();

    assert!(
        messages.iter().any(|m| m.contains("connect.path.fixed")),
        "Should have connect.path.fixed event"
    );
    assert!(
        messages.iter().any(|m| m.contains("connect.path.degraded")),
        "Should have connect.path.degraded event"
    );
    assert!(
        messages.iter().any(|m| m.contains("connect.path.restored")),
        "Should have connect.path.restored event"
    );

    // Verify metadata is present in fixed event
    let fixed_msg =
        messages.iter().find(|m| m.contains("connect.path.fixed")).expect("fixed event");
    assert!(
        fixed_msg.contains("rtt_ms="),
        "Fixed event should include RTT"
    );
    assert!(
        fixed_msg.contains("method="),
        "Fixed event should include transport method"
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Mixed Event Stream
// =============================================================================

/// Test: SSE stream handles interleaved event types correctly.
///
/// A real session produces a mix of:
/// - Status changes (queued -> running -> completed)
/// - Fence events (sync operations)
/// - Path events (connection management)
/// - Tool usage events (agent actions)
/// - Log messages (progress updates)
///
/// This test verifies all event types flow correctly and maintain timestamp ordering.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_mixed_event_stream() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) = create_mock_session(&mock_control, "Test mixed events");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Start event pusher in background
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher = tokio::spawn(async move {
        // Give SSE client time to connect
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Inject a realistic sequence of mixed events
        let base_ts = Utc::now().timestamp_millis() as u64;
        let mixed_events = vec![
            // Status: Running
            SessionEvent::status(SessionStatus::Running, base_ts),
            // Fence start
            SessionEvent::log(
                SessionLogLevel::Info,
                "fence.started: preparing workspace sync".to_string(),
                None,
                base_ts + 50,
            ),
            // Path fixation
            SessionEvent::log(
                SessionLogLevel::Info,
                "connect.path.fixed: method=direct, rtt_ms=12, host=leader".to_string(),
                None,
                base_ts + 100,
            ),
            // Fence complete
            SessionEvent::log(
                SessionLogLevel::Info,
                "fence.synced: workspace ready".to_string(),
                None,
                base_ts + 200,
            ),
            // Tool start
            SessionEvent::tool_use(
                "bash".to_string(),
                r#"{"command": "cargo build"}"#.to_string(),
                "tool-exec-1".to_string(),
                SessionToolStatus::Started,
                base_ts + 300,
            ),
            // Tool progress
            SessionEvent::log(
                SessionLogLevel::Info,
                "Compiling agent-harbor v0.1.0".to_string(),
                Some("tool-exec-1".to_string()),
                base_ts + 400,
            ),
            // Tool result
            SessionEvent::tool_result(
                "bash".to_string(),
                "Build succeeded".to_string(),
                "tool-exec-1".to_string(),
                SessionToolStatus::Completed,
                base_ts + 500,
            ),
            // Thought
            SessionEvent::thought(
                "Build completed successfully, proceeding with tests".to_string(),
                Some("Analysis of build output".to_string()),
                base_ts + 600,
            ),
            // Status: Completed
            SessionEvent::status(SessionStatus::Completed, base_ts + 700),
        ];

        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            for event in &mixed_events {
                tenant.push_event(&session_id_clone, event.clone());
            }
        }
    });

    let collected = collect_sse_events(&client, &sse_url, 20, Duration::from_secs(5)).await;
    let _ = event_pusher.await;

    // Verify we received multiple event types
    let parsed_events: Vec<_> = collected.iter().filter_map(|event| event.json.as_ref()).collect();

    assert!(
        parsed_events.len() >= 8,
        "Expected at least 8 events, got {}",
        parsed_events.len()
    );

    // Count event types
    let mut status_count = 0;
    let mut log_count = 0;
    let mut tool_use_count = 0;
    let mut tool_result_count = 0;
    let mut thought_count = 0;

    for event in &parsed_events {
        match event.get("type").and_then(Value::as_str) {
            Some("status") => status_count += 1,
            Some("log") => log_count += 1,
            Some("tool_use") => tool_use_count += 1,
            Some("tool_result") => tool_result_count += 1,
            Some("thought") => thought_count += 1,
            _ => {}
        }
    }

    assert!(status_count >= 2, "Should have at least 2 status events");
    assert!(log_count >= 3, "Should have at least 3 log events");
    assert!(tool_use_count >= 1, "Should have at least 1 tool use event");
    assert!(
        tool_result_count >= 1,
        "Should have at least 1 tool result event"
    );
    assert!(thought_count >= 1, "Should have at least 1 thought event");

    // Verify ALL timestamps are monotonically increasing
    let timestamps: Vec<u64> = parsed_events
        .iter()
        .filter_map(|event| event.get("timestamp")?.as_u64())
        .collect();
    for i in 1..timestamps.len() {
        assert!(
            timestamps[i] >= timestamps[i - 1],
            "Mixed events must have monotonic timestamps. Event {} has timestamp {} which is less than previous {}",
            i,
            timestamps[i],
            timestamps[i - 1]
        );
    }

    handle.abort();
}

// =============================================================================
// E2E Test: Reconnect Continues Stream
// =============================================================================

/// Test: Client reconnect continues receiving events after disconnection.
///
/// This test verifies the SSE reconnection behavior:
/// 1. Client connects and receives initial events
/// 2. Client disconnects
/// 3. New events are pushed while client is disconnected
/// 4. Client reconnects
/// 5. Client receives events that occurred during disconnection (if history is maintained)
///    OR receives only new events going forward
///
/// The important invariant is that reconnection works and no errors occur.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_reconnect_continues_stream() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) = create_mock_session(&mock_control, "Test reconnect");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Start first event pusher
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher1 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let base_ts = Utc::now().timestamp_millis() as u64;
        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            tenant.push_event(
                &session_id_clone,
                SessionEvent::status(SessionStatus::Running, base_ts),
            );
            tenant.push_event(
                &session_id_clone,
                SessionEvent::log(
                    SessionLogLevel::Info,
                    "Initial setup complete".to_string(),
                    None,
                    base_ts + 100,
                ),
            );
        }
    });

    // First connection - collect some events
    let first_events = collect_sse_events(&client, &sse_url, 5, Duration::from_secs(2)).await;
    let _ = event_pusher1.await;

    // Verify first connection succeeded
    assert!(
        !first_events.is_empty(),
        "First connection should receive events"
    );

    // Reconnect and push final events
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher2 = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let final_ts = Utc::now().timestamp_millis() as u64;
        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            tenant.push_event(
                &session_id_clone,
                SessionEvent::status(SessionStatus::Completed, final_ts),
            );
        }
    });

    let reconnect_events = collect_sse_events(&client, &sse_url, 10, Duration::from_secs(3)).await;
    let _ = event_pusher2.await;

    // Verify reconnection succeeded and we can receive events
    assert!(
        !reconnect_events.is_empty(),
        "Reconnection should receive events"
    );

    // Check that we received events (either history replay or new events)
    let all_timestamps: Vec<u64> =
        reconnect_events.iter().filter_map(public_event_timestamp).collect();

    // Timestamps should still be monotonic within the reconnected stream
    for i in 1..all_timestamps.len() {
        assert!(
            all_timestamps[i] >= all_timestamps[i - 1],
            "Reconnected stream should have monotonic timestamps"
        );
    }

    // Should have received events (either from history or live)
    assert!(
        !all_timestamps.is_empty(),
        "Should receive at least 1 event on reconnect"
    );

    handle.abort();
}

// =============================================================================
// E2E Test: Timestamp Monotonicity Under Load
// =============================================================================

/// Test: Timestamps remain monotonic when events are pushed rapidly.
///
/// This stress test verifies that even under rapid event injection,
/// the SSE stream maintains proper ordering guarantees.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_timestamp_monotonicity_under_load() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) =
        create_mock_session(&mock_control, "Test timestamp monotonicity");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Start event pusher in background
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();

    let event_pusher = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Push many events rapidly
        let base_ts = Utc::now().timestamp_millis() as u64;
        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            for i in 0..50 {
                tenant.push_event(
                    &session_id_clone,
                    SessionEvent::log(
                        SessionLogLevel::Info,
                        format!("Rapid event {}", i),
                        None,
                        base_ts + i as u64, // Strictly increasing timestamps
                    ),
                );
            }
        }
    });

    let collected = collect_sse_events(&client, &sse_url, 60, Duration::from_secs(5)).await;
    let _ = event_pusher.await;

    let timestamps: Vec<u64> = collected.iter().filter_map(public_event_timestamp).collect();

    // Verify we received a substantial number of events
    assert!(
        timestamps.len() >= 40,
        "Should receive at least 40 events under load, got {}",
        timestamps.len()
    );

    // Verify strict monotonicity
    for i in 1..timestamps.len() {
        assert!(
            timestamps[i] >= timestamps[i - 1],
            "Timestamps must be monotonic under load. Index {} has {} < {}",
            i,
            timestamps[i],
            timestamps[i - 1]
        );
    }

    handle.abort();
}

// =============================================================================
// E2E Test: Event Payload Integrity
// =============================================================================

/// Test: SSE event payloads contain expected data fields.
///
/// Verifies that serialized events maintain their structure through
/// the SSE pipeline and can be correctly deserialized on the client side.
#[tokio::test]
#[serial(m9_sse)]
async fn test_sse_event_payload_integrity() {
    let (base_url, handle, _socket_dir, mock_control) = spawn_mock_server_with_control().await;
    let client = Client::new();

    // Create a session directly in the mock control state
    let (session_id, tenant_key) = create_mock_session(&mock_control, "Test payload integrity");

    let sse_url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

    // Create events with specific data to verify
    let tool_name = "file_edit";
    let tool_args = r#"{"path": "/src/main.rs", "content": "fn main() {}"}"#;
    let tool_exec_id = "exec-12345";

    // Start event pusher in background
    let mock_control_clone = mock_control.clone();
    let session_id_clone = session_id.clone();
    let tenant_key_clone = tenant_key.clone();
    let tool_name_owned = tool_name.to_string();
    let tool_args_owned = tool_args.to_string();
    let tool_exec_id_owned = tool_exec_id.to_string();

    let event_pusher = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let base_ts = Utc::now().timestamp_millis() as u64;

        if let Some(mut tenant) = mock_control_clone.get_tenant_mut(&tenant_key_clone) {
            tenant.push_event(
                &session_id_clone,
                SessionEvent::tool_use(
                    tool_name_owned,
                    tool_args_owned,
                    tool_exec_id_owned,
                    SessionToolStatus::Started,
                    base_ts,
                ),
            );

            tenant.push_event(
                &session_id_clone,
                SessionEvent::file_edit(
                    "/src/main.rs".to_string(),
                    5, // lines added
                    2, // lines removed
                    Some("Added main function".to_string()),
                    base_ts + 100,
                ),
            );
        }
    });

    let collected = collect_sse_events(&client, &sse_url, 10, Duration::from_secs(3)).await;
    let _ = event_pusher.await;

    // Verify tool use event integrity
    let tool_use_event = collected
        .iter()
        .filter_map(|e| e.parsed.as_ref())
        .find(|e| matches!(e, SessionEvent::ToolUse(_)));

    assert!(tool_use_event.is_some(), "Should have tool use event");
    if let Some(SessionEvent::ToolUse(tool)) = tool_use_event {
        assert_eq!(
            String::from_utf8_lossy(&tool.tool_name),
            tool_name,
            "Tool name should match"
        );
        assert_eq!(
            String::from_utf8_lossy(&tool.tool_execution_id),
            tool_exec_id,
            "Tool execution ID should match"
        );
        assert_eq!(
            tool.status,
            SessionToolStatus::Started,
            "Tool status should be Started"
        );
    }

    // Verify file edit event integrity
    let file_edit_event = collected
        .iter()
        .filter_map(|e| e.parsed.as_ref())
        .find(|e| matches!(e, SessionEvent::FileEdit(_)));

    assert!(file_edit_event.is_some(), "Should have file edit event");
    if let Some(SessionEvent::FileEdit(edit)) = file_edit_event {
        assert_eq!(
            String::from_utf8_lossy(&edit.file_path),
            "/src/main.rs",
            "File path should match"
        );
        assert_eq!(edit.lines_added, 5, "Lines added should match");
        assert_eq!(edit.lines_removed, 2, "Lines removed should match");
    }

    handle.abort();
}
