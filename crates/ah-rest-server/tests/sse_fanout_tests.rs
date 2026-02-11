// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE Event Fan-out Integration Tests
//!
//! These tests verify that the REST SSE `/events` endpoint correctly fans out
//! session events to multiple concurrent HTTP clients. The broadcast-based
//! architecture should ensure:
//!
//! 1. All connected clients receive the same events
//! 2. Late joiners receive historical events (backlog) before live events
//! 3. Client disconnection does not affect other subscribers
//! 4. Event ordering is consistent across all clients
//!
//! @tag sse
//! @tag fanout
//! @tag rest-api
//! @tag integration

mod common;

use std::collections::HashMap;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionLogLevel,
};
use ah_rest_server::models::{InMemorySessionStore, SessionStore};
use ah_rest_server::state::AppState;
use ah_rest_server::{Server, ServerConfig};
use futures::StreamExt;
use reqwest::Client;
use serial_test::serial;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// Allocate an ephemeral port for testing.
fn free_port() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

/// Spawn a minimal REST server suitable for SSE fanout testing.
///
/// Returns the base URL and a handle to abort the server when done.
async fn spawn_test_server() -> (String, Arc<dyn SessionStore>, JoinHandle<()>) {
    let rest_addr = free_port();

    let config = ServerConfig {
        bind_addr: rest_addr,
        api_key: Some("secret".into()),
        enable_cors: true,
        ..ServerConfig::default()
    };

    let db = ah_local_db::Database::open_in_memory().await.expect("db");
    let session_store: Arc<dyn SessionStore> = Arc::new(InMemorySessionStore::new());
    let app_state = AppState {
        db: Arc::new(db),
        config: config.clone(),
        session_store: session_store.clone(),
        task_controller: None,
        agent_catalog: Arc::new(ah_core::agent_catalog::RemoteAgentCatalog::default_catalog()),
        mock_control_state: None,
    };

    let server = Server::with_state(config, app_state).await.expect("server");
    let base_url = format!("http://{}", rest_addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    // Wait for server to be ready
    wait_for_health(&base_url).await;

    (base_url, session_store, handle)
}

/// Wait for the server's health endpoint to respond successfully.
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
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Create a sample task request for testing.
fn sample_task_request(prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        tenant_id: Some("tenant-test".into()),
        project_id: Some("project-test".into()),
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("main".into()),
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
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
        }],
        delivery: None,
        output: ah_rest_api_contract::OutputConfig::default(),
        task_executor: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
    }
}

/// Spawn an SSE client that collects events and streams them via a channel.
///
/// The client signals when it's connected via `connected_tx` (sends `true` on success,
/// `false` on failure). Events are streamed as they arrive via `event_tx`.
/// When done (timeout or max events reached), sends a termination signal via closing the channel.
async fn spawn_sse_client_streaming(
    base_url: String,
    session_id: String,
    connected_tx: mpsc::Sender<bool>,
    event_tx: mpsc::Sender<SessionEvent>,
    max_events: usize,
    timeout_secs: u64,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let client = Client::new();
        let url = format!("{}/api/v1/sessions/{}/events", base_url, session_id);

        let response = match client.get(&url).header("Authorization", "Bearer secret").send().await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("SSE client failed to connect: {}", e);
                let _ = connected_tx.send(false).await;
                return;
            }
        };

        // Signal that we're connected
        let _ = connected_tx.send(true).await;

        let mut stream = response.bytes_stream();
        let mut buffer = Vec::new();
        let mut event_count = 0;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
        while tokio::time::Instant::now() < deadline && event_count < max_events {
            match timeout(Duration::from_millis(200), stream.next()).await {
                Ok(Some(chunk)) => {
                    let chunk = match chunk {
                        Ok(c) => c,
                        Err(_) => break,
                    };
                    buffer.extend_from_slice(&chunk);

                    // Parse SSE frames from the buffer
                    while let Some(pos) = find_frame_boundary(&buffer) {
                        let frame: Vec<u8> = buffer.drain(..pos + 2).collect();
                        if let Some(event) = parse_sse_frame(&frame) {
                            event_count += 1;
                            if event_tx.send(event).await.is_err() {
                                return; // Receiver dropped
                            }
                            if event_count >= max_events {
                                break;
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(_) => continue, // Timeout, check deadline
            }
        }
    })
}

/// Collect all events from an event channel until it closes or timeout.
async fn collect_events_from_channel(
    mut rx: mpsc::Receiver<SessionEvent>,
    timeout_duration: Duration,
) -> Vec<SessionEvent> {
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout_duration;

    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => events.push(event),
            Ok(None) => break,  // Channel closed
            Err(_) => continue, // Timeout, check deadline
        }
    }

    events
}

/// Find the boundary between SSE frames (double newline).
fn find_frame_boundary(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|window| window == b"\n\n")
}

/// Parse an SSE frame and extract the SessionEvent from the data field.
fn parse_sse_frame(frame: &[u8]) -> Option<SessionEvent> {
    let text = String::from_utf8_lossy(frame);
    let mut data_lines = Vec::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            data_lines.push(value.trim_start());
        }
    }
    if data_lines.is_empty() {
        return None;
    }
    let payload = data_lines.join("\n");
    serde_json::from_str(&payload).ok()
}

/// Get the timestamp from a session event for ordering verification.
fn event_timestamp(event: &SessionEvent) -> u64 {
    event.timestamp()
}

/// Create a log event with a specific message for testing.
fn make_log_event(message: &str) -> SessionEvent {
    SessionEvent::log(
        SessionLogLevel::Info,
        message.to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    )
}

/// Helper to extract log messages from session events.
fn extract_log_messages(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            if let SessionEvent::Log(log) = e {
                Some(String::from_utf8_lossy(&log.message).to_string())
            } else {
                None
            }
        })
        .collect()
}

// =============================================================================
// Test Cases
// =============================================================================

/// Test 1: Multiple clients receive the same events
///
/// This test verifies that when multiple SSE clients subscribe to the same
/// session's event stream, all clients receive identical events.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_multiple_clients_receive_same_event() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session via the session store directly
    let request = sample_task_request("Multi-client SSE fanout test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn three concurrent SSE clients and wait for them to connect
    let num_clients = 3;
    let max_events_per_client = 10;

    let mut client_handles = Vec::new();
    let mut event_receivers = Vec::new();

    for _ in 0..num_clients {
        let (connected_tx, mut connected_rx) = mpsc::channel(1);
        let (event_tx, event_rx) = mpsc::channel(32);

        let h = spawn_sse_client_streaming(
            base_url.clone(),
            session_id.clone(),
            connected_tx,
            event_tx,
            max_events_per_client,
            5, // timeout_secs
        )
        .await;

        // Wait for client to confirm connection
        let connected = timeout(Duration::from_secs(2), connected_rx.recv())
            .await
            .expect("connection timeout")
            .unwrap_or(false);
        assert!(connected, "Client should connect successfully");

        client_handles.push(h);
        event_receivers.push(event_rx);
    }

    // Small delay to ensure all clients have subscribed to the broadcast
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events into the session
    let test_messages = ["Event Alpha", "Event Beta", "Event Gamma"];
    for msg in &test_messages {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add event");
        // Small delay between events to ensure ordering
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from all clients
    let mut all_client_events = Vec::new();
    for rx in event_receivers {
        let events = collect_events_from_channel(rx, Duration::from_millis(500)).await;
        all_client_events.push(events);
    }

    // Verify all clients received events
    for (i, events) in all_client_events.iter().enumerate() {
        assert!(
            !events.is_empty(),
            "Client {} should have received events",
            i
        );
    }

    let client0_logs = extract_log_messages(&all_client_events[0]);

    // Verify all clients received the same log messages
    for (i, events) in all_client_events.iter().enumerate().skip(1) {
        let client_logs = extract_log_messages(events);
        assert_eq!(
            client0_logs, client_logs,
            "Client {} should have received the same log events as client 0",
            i
        );
    }

    // Verify all test messages were received
    for msg in &test_messages {
        assert!(
            client0_logs.iter().any(|log| log.contains(msg)),
            "All clients should have received message: {}",
            msg
        );
    }

    // Cleanup
    for h in client_handles {
        h.abort();
    }
    handle.abort();
}

/// Test 2: Late joiner receives backlog before live events
///
/// This test verifies that a client joining after some events have already
/// been emitted receives the historical events (backlog) before any new live events.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_late_joiner_receives_backlog() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Late joiner backlog test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject backlog events BEFORE any client connects
    let backlog_messages = ["Backlog Event 1", "Backlog Event 2"];
    for msg in &backlog_messages {
        session_store
            .add_session_event(&session_id, make_log_event(msg))
            .await
            .expect("add backlog event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Now connect a late joiner
    let (connected_tx, mut connected_rx) = mpsc::channel(1);
    let (event_tx, event_rx) = mpsc::channel(32);

    let client_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx,
        event_tx,
        10,
        5,
    )
    .await;

    // Wait for client to connect
    let connected = timeout(Duration::from_secs(2), connected_rx.recv())
        .await
        .expect("connection timeout")
        .unwrap_or(false);
    assert!(connected, "Late joiner should connect successfully");

    // Give the client time to receive backlog
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Now inject a live event
    session_store
        .add_session_event(&session_id, make_log_event("Live Event After Join"))
        .await
        .expect("add live event");

    // Give time for event to propagate
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Collect events
    let events = collect_events_from_channel(event_rx, Duration::from_millis(500)).await;
    let log_messages = extract_log_messages(&events);

    // Verify backlog events were received
    for msg in &backlog_messages {
        assert!(
            log_messages.iter().any(|log| log.contains(msg)),
            "Late joiner should have received backlog message: {}. Got: {:?}",
            msg,
            log_messages
        );
    }

    // Verify live event was also received
    assert!(
        log_messages.iter().any(|log| log.contains("Live Event After Join")),
        "Late joiner should have received live event after joining. Got: {:?}",
        log_messages
    );

    // Verify ordering: backlog events should come before live event
    let backlog1_pos = log_messages.iter().position(|m| m.contains("Backlog Event 1"));
    let backlog2_pos = log_messages.iter().position(|m| m.contains("Backlog Event 2"));
    let live_pos = log_messages.iter().position(|m| m.contains("Live Event After Join"));

    if let (Some(b1), Some(b2), Some(live)) = (backlog1_pos, backlog2_pos, live_pos) {
        assert!(
            b1 < live && b2 < live,
            "Backlog events should precede live events"
        );
        assert!(
            b1 < b2,
            "Backlog events should maintain their original order"
        );
    }

    // Cleanup
    client_handle.abort();
    handle.abort();
}

/// Test 3: Client disconnect does not affect other subscribers
///
/// This test verifies that when one SSE client disconnects, other connected
/// clients continue to receive events normally without interruption.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_client_disconnect_doesnt_affect_others() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Client disconnect isolation test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn two clients with proper connection confirmation
    let (connected_tx1, mut connected_rx1) = mpsc::channel(1);
    let (event_tx1, _event_rx1) = mpsc::channel(32);

    let (connected_tx2, mut connected_rx2) = mpsc::channel(1);
    let (event_tx2, event_rx2) = mpsc::channel(32);

    let client1_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx1,
        event_tx1,
        10,
        5,
    )
    .await;

    let client2_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx2,
        event_tx2,
        10,
        5,
    )
    .await;

    // Wait for both clients to connect
    let connected1 = timeout(Duration::from_secs(2), connected_rx1.recv())
        .await
        .expect("client 1 connection timeout")
        .unwrap_or(false);
    let connected2 = timeout(Duration::from_secs(2), connected_rx2.recv())
        .await
        .expect("client 2 connection timeout")
        .unwrap_or(false);
    assert!(connected1 && connected2, "Both clients should connect");

    // Small delay to ensure subscriptions are active
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject first event - both clients should receive it
    session_store
        .add_session_event(&session_id, make_log_event("Event Before Disconnect"))
        .await
        .expect("add event");

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Disconnect client 1 by aborting its handle
    client1_handle.abort();

    // Wait a bit to ensure the disconnect is processed
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject second event - only client 2 should receive it
    session_store
        .add_session_event(&session_id, make_log_event("Event After Disconnect"))
        .await
        .expect("add event after disconnect");

    // Give client 2 time to receive the event
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from client 2
    let events2 = collect_events_from_channel(event_rx2, Duration::from_millis(500)).await;
    let client2_logs = extract_log_messages(&events2);

    // Verify client 2 received the event after client 1 disconnected
    assert!(
        client2_logs.iter().any(|log| log.contains("Event After Disconnect")),
        "Client 2 should continue receiving events after client 1 disconnects. Got: {:?}",
        client2_logs
    );

    // Cleanup
    client2_handle.abort();
    handle.abort();
}

/// Test 4: Event ordering is consistent across clients
///
/// This test verifies that when multiple events are emitted in rapid succession,
/// all clients receive them in the exact same order, maintaining causal consistency.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_event_ordering_consistent_across_clients() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Event ordering consistency test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn multiple clients with proper connection confirmation
    let num_clients = 4;
    let num_events = 10;

    let mut client_handles = Vec::new();
    let mut event_receivers = Vec::new();

    for _ in 0..num_clients {
        let (connected_tx, mut connected_rx) = mpsc::channel(1);
        let (event_tx, event_rx) = mpsc::channel(32);

        let h = spawn_sse_client_streaming(
            base_url.clone(),
            session_id.clone(),
            connected_tx,
            event_tx,
            num_events + 5,
            5,
        )
        .await;

        // Wait for client to connect
        let connected = timeout(Duration::from_secs(2), connected_rx.recv())
            .await
            .expect("connection timeout")
            .unwrap_or(false);
        assert!(connected, "Client should connect successfully");

        client_handles.push(h);
        event_receivers.push(event_rx);
    }

    // Small delay to ensure all clients have subscribed
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events in a specific order with incrementing sequence numbers
    for i in 0..num_events {
        session_store
            .add_session_event(&session_id, make_log_event(&format!("Sequence-{:03}", i)))
            .await
            .expect("add event");
        // Very short delay to stress-test ordering under rapid emission
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Give time for all events to propagate
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Collect events from all clients
    let mut all_client_events = Vec::new();
    for rx in event_receivers {
        let events = collect_events_from_channel(rx, Duration::from_millis(500)).await;
        all_client_events.push(events);
    }

    // Extract sequence numbers from log messages for each client
    fn extract_sequence_numbers(events: &[SessionEvent]) -> Vec<i32> {
        events
            .iter()
            .filter_map(|e| {
                if let SessionEvent::Log(log) = e {
                    let msg = String::from_utf8_lossy(&log.message);
                    if let Some(seq_str) = msg.strip_prefix("Sequence-") {
                        seq_str.parse::<i32>().ok()
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect()
    }

    let client0_sequences = extract_sequence_numbers(&all_client_events[0]);

    // Verify we received a reasonable number of events
    assert!(
        client0_sequences.len() >= num_events / 2,
        "Client 0 should have received at least half of the events, got {}",
        client0_sequences.len()
    );

    // Verify ordering is strictly increasing for client 0
    for window in client0_sequences.windows(2) {
        assert!(
            window[0] < window[1],
            "Events should be in strictly increasing order: {} should come before {}",
            window[0],
            window[1]
        );
    }

    // Verify all clients have the same ordering
    for (i, events) in all_client_events.iter().enumerate().skip(1) {
        let client_sequences = extract_sequence_numbers(events);

        // Both clients should have received events
        if client_sequences.is_empty() {
            continue; // Skip empty results (might have timed out)
        }

        // Find the common events between client 0 and this client
        let common_events: Vec<i32> = client_sequences
            .iter()
            .filter(|seq| client0_sequences.contains(seq))
            .copied()
            .collect();

        // The common events should be in the same relative order
        for window in common_events.windows(2) {
            let pos0_first = client0_sequences.iter().position(|&x| x == window[0]);
            let pos0_second = client0_sequences.iter().position(|&x| x == window[1]);

            if let (Some(p1), Some(p2)) = (pos0_first, pos0_second) {
                assert!(
                    p1 < p2,
                    "Client {} has different ordering than client 0 for events {} and {}",
                    i,
                    window[0],
                    window[1]
                );
            }
        }
    }

    // Cleanup
    for h in client_handles {
        h.abort();
    }
    handle.abort();
}

/// Test 5: Verify timestamp monotonicity across fanned-out events
///
/// This test ensures that timestamps in events are monotonically increasing
/// and consistent across all subscribers.
///
/// @tag sse
/// @tag fanout
/// @tag rest-api
/// @tag integration
#[tokio::test]
#[serial(sse_fanout)]
async fn test_sse_timestamp_monotonicity() {
    let (base_url, session_store, handle) = spawn_test_server().await;

    // Create a session
    let request = sample_task_request("Timestamp monotonicity test");
    let session_ids = session_store.create_session(&request).await.expect("create session");
    let session_id = session_ids.first().expect("session id").clone();

    // Give the broadcaster time to be set up
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Spawn two clients with proper connection confirmation
    let (connected_tx1, mut connected_rx1) = mpsc::channel(1);
    let (event_tx1, event_rx1) = mpsc::channel(32);

    let (connected_tx2, mut connected_rx2) = mpsc::channel(1);
    let (event_tx2, event_rx2) = mpsc::channel(32);

    let client1_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx1,
        event_tx1,
        10,
        5,
    )
    .await;

    let client2_handle = spawn_sse_client_streaming(
        base_url.clone(),
        session_id.clone(),
        connected_tx2,
        event_tx2,
        10,
        5,
    )
    .await;

    // Wait for both clients to connect
    let connected1 = timeout(Duration::from_secs(2), connected_rx1.recv())
        .await
        .expect("client 1 connection timeout")
        .unwrap_or(false);
    let connected2 = timeout(Duration::from_secs(2), connected_rx2.recv())
        .await
        .expect("client 2 connection timeout")
        .unwrap_or(false);
    assert!(connected1 && connected2, "Both clients should connect");

    // Small delay to ensure subscriptions are active
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Inject events with small delays to ensure distinct timestamps
    for i in 0..5 {
        session_store
            .add_session_event(
                &session_id,
                make_log_event(&format!("Timestamp test {}", i)),
            )
            .await
            .expect("add event");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Give time for events to propagate
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Collect events from both clients
    let events1 = collect_events_from_channel(event_rx1, Duration::from_millis(500)).await;
    let events2 = collect_events_from_channel(event_rx2, Duration::from_millis(500)).await;

    // Extract timestamps from both clients
    let timestamps1: Vec<u64> = events1.iter().map(event_timestamp).collect();
    let timestamps2: Vec<u64> = events2.iter().map(event_timestamp).collect();

    // Verify timestamps are monotonically non-decreasing for both clients
    for window in timestamps1.windows(2) {
        assert!(
            window[0] <= window[1],
            "Timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    for window in timestamps2.windows(2) {
        assert!(
            window[0] <= window[1],
            "Timestamps should be monotonically non-decreasing: {} > {}",
            window[0],
            window[1]
        );
    }

    // Verify that corresponding events have the same timestamps
    // Find events that are present in both streams (by comparing log messages)
    let common_count = std::cmp::min(events1.len(), events2.len());
    for i in 0..common_count {
        let ts1 = event_timestamp(&events1[i]);
        let ts2 = event_timestamp(&events2[i]);

        // Same event should have same timestamp (within a small tolerance for clock drift)
        // In practice, the same SessionEvent object is broadcast, so timestamps should match exactly
        if matches!(
            (&events1[i], &events2[i]),
            (SessionEvent::Log(_), SessionEvent::Log(_))
        ) {
            assert_eq!(
                ts1, ts2,
                "Same event should have identical timestamp across clients"
            );
        }
    }

    // Cleanup
    client1_handle.abort();
    client2_handle.abort();
    handle.abort();
}
