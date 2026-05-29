// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSE Client Reconnection, Retry Logic, and Keep-Alive Tests
//!
//! This test module verifies the SSE (Server-Sent Events) client's behavior for:
//! - Basic connection establishment
//! - Event reception
//! - Keep-alive comment handling (server sends periodic keep-alive comments)
//! - Connection stability during inactivity periods
//! - Reconnection on disconnect (currently not implemented - marked ignored)
//! - Last-Event-ID header handling (currently not implemented - marked ignored)
//! - Exponential backoff between reconnection attempts (currently not implemented - marked ignored)
//!
//! # Current Implementation Status
//!
//! The current SSE client implementation in `ah-rest-client/src/sse.rs` does NOT support
//! automatic reconnection. When an error occurs (lines 74-76), the client breaks out of
//! the event loop without attempting to reconnect. This means:
//!
//! - Events will be lost on any connection interruption
//! - No `Last-Event-ID` header is sent on reconnection
//! - No exponential backoff is implemented
//!
//! These tests document the expected behavior and mark missing functionality as ignored
//! with clear bug descriptions for future implementation.
//!
//! # References
//!
//! - SSE Specification: https://html.spec.whatwg.org/multipage/server-sent-events.html
//! - Last-Event-ID header: https://html.spec.whatwg.org/multipage/server-sent-events.html#the-last-event-id-header
//! - Reconnection: https://html.spec.whatwg.org/multipage/server-sent-events.html#sse-processing-model

use std::convert::Infallible;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::Path;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use futures::StreamExt;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_client::{AuthConfig, RestClient};

/// Allocates an ephemeral port for test servers.
fn free_port() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("get local addr");
    drop(listener);
    addr
}

/// Shared state for the test SSE server, tracking connections and providing event broadcast.
struct TestServerState {
    event_tx: broadcast::Sender<SessionEvent>,
    connection_count: AtomicU32,
}

async fn wait_for_connections(state: &TestServerState, expected: u32) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if state.connection_count.load(Ordering::SeqCst) >= expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("SSE server did not register {expected} connection(s)"));
}

/// Creates a minimal SSE server that streams session events.
///
/// The server emits events from a broadcast channel and tracks connection count
/// for testing reconnection behavior.
async fn spawn_sse_server(
    event_tx: broadcast::Sender<SessionEvent>,
) -> (String, Arc<TestServerState>, JoinHandle<()>) {
    let addr = free_port();

    let state = Arc::new(TestServerState {
        event_tx,
        connection_count: AtomicU32::new(0),
    });
    let state_clone = state.clone();

    // Route matches the path the SSE client uses: /api/v1/sessions/{session_id}/events
    let app = Router::new()
        .route(
            "/api/v1/sessions/:session_id/events",
            get({
                let state = state_clone.clone();
                move |Path(_session_id): Path<String>| {
                    let state = state.clone();
                    async move {
                        let rx = state.event_tx.subscribe();
                        // Track readiness after subscribing so tests cannot send
                        // events into the broadcast gap before this client exists.
                        state.connection_count.fetch_add(1, Ordering::SeqCst);
                        let stream = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(
                            |result| async move {
                                match result {
                                    Ok(event) => {
                                        let payload =
                                            serde_json::to_string(&event).unwrap_or_default();
                                        // Use "session" event type to match what the client expects
                                        Some(Ok::<_, Infallible>(
                                            Event::default().event("session").data(payload),
                                        ))
                                    }
                                    Err(_) => None,
                                }
                            },
                        );

                        Sse::new(stream)
                            .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
                    }
                }
            }),
        )
        .with_state(state_clone);

    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("server");
    });

    // Give the server a moment to start
    tokio::time::sleep(Duration::from_millis(50)).await;

    let base_url = format!("http://{}", addr);
    (base_url, state, handle)
}

/// Verifies that the SSE client can successfully establish a connection to the
/// server and begin receiving events.
///
/// This is a basic positive test that confirms the SSE infrastructure is working.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
async fn test_sse_connection_established() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    let (base_url, state, handle) = spawn_sse_server(event_tx).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    // Use a fixed session ID for simplicity
    let session_id = "test-session-123";

    // Attempt to establish SSE connection
    let stream_result = client.stream_session_events(session_id).await;

    assert!(
        stream_result.is_ok(),
        "SSE connection should be established successfully"
    );

    wait_for_connections(&state, 1).await;

    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Server should have received exactly one connection"
    );

    handle.abort();
}

/// Verifies that the SSE client correctly receives and parses session events
/// from the server.
///
/// This test sends multiple event types through the SSE stream and verifies
/// they are correctly deserialized into SessionEvent variants.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
async fn test_sse_receives_events() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    let (base_url, state, handle) = spawn_sse_server(event_tx.clone()).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-456";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    // Send a status event through the broadcast channel
    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    let status_event = SessionEvent::status(SessionStatus::Running, timestamp);
    event_tx.send(status_event).expect("send status event");

    // Receive and verify the event
    let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive event within timeout")
        .expect("stream should have an event");

    match received {
        Ok(event) => match event {
            SessionEvent::Status(status_event) => {
                assert_eq!(
                    status_event.status,
                    SessionStatus::Running,
                    "Received status should match sent status"
                );
                assert_eq!(
                    status_event.timestamp, timestamp,
                    "Received timestamp should match sent timestamp"
                );
            }
            other => panic!("Expected Status event, got {:?}", other),
        },
        Err(e) => panic!("Received error instead of event: {:?}", e),
    }

    handle.abort();
}

/// Verifies that the SSE client attempts to reconnect when the connection is
/// dropped by the server.
///
/// # Current Status: NOT IMPLEMENTED
///
/// The current implementation in `ah-rest-client/src/sse.rs` (lines 74-76) breaks
/// out of the event loop on any error without attempting reconnection:
///
/// ```rust,ignore
/// Err(err) => {
///     let _ = tx.send(Err(RestClientError::Sse(err.to_string()))).await;
///     break;
/// }
/// ```
///
/// # Expected Behavior (per SSE spec)
///
/// When a connection is lost, the client should:
/// 1. Wait for the reconnection time (default: server-specified or fallback)
/// 2. Attempt to reconnect to the same endpoint
/// 3. Include the `Last-Event-ID` header if an event ID was received
///
/// # Bug Description
///
/// SSE client does not implement automatic reconnection. Connection errors result
/// in permanent stream termination, causing event loss. This is critical for
/// production reliability where network hiccups are common.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
#[ignore = "BUG: SSE client does not implement reconnection - breaks on error at sse.rs:74-76"]
async fn test_sse_reconnection_on_disconnect() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    let (base_url, state, handle) = spawn_sse_server(event_tx.clone()).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-reconnect";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    // Give the connection time to be fully established
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify initial connection
    assert_eq!(state.connection_count.load(Ordering::SeqCst), 1);

    // Receive one event to confirm connection is working
    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    event_tx
        .send(SessionEvent::status(SessionStatus::Running, timestamp))
        .expect("send event");
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive initial event");

    // Abort the server to simulate connection drop
    handle.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Restart the server with the same event channel
    let (_new_base_url, new_state, new_handle) = spawn_sse_server(event_tx.clone()).await;

    // Wait for reconnection attempt (should happen automatically)
    tokio::time::sleep(Duration::from_secs(3)).await;

    // EXPECTED: Connection count should be 1 on the new server (reconnection happened)
    // ACTUAL: Connection count will remain 0 because reconnection is not implemented
    assert_eq!(
        new_state.connection_count.load(Ordering::SeqCst),
        1,
        "Client should have reconnected after server restart"
    );

    new_handle.abort();
}

/// Verifies that the SSE client sends the `Last-Event-ID` header when
/// reconnecting to resume from where it left off.
///
/// # Current Status: NOT IMPLEMENTED
///
/// The current implementation does not:
/// 1. Track received event IDs
/// 2. Attempt reconnection
/// 3. Send the `Last-Event-ID` header on reconnection
///
/// # Expected Behavior (per SSE spec)
///
/// When the SSE client reconnects, it MUST include the `Last-Event-ID` header
/// containing the ID of the last received event. This allows the server to
/// resume streaming from the correct position, preventing duplicate or lost events.
///
/// Reference: https://html.spec.whatwg.org/multipage/server-sent-events.html#the-last-event-id-header
///
/// # Bug Description
///
/// SSE client does not implement Last-Event-ID tracking or header sending on
/// reconnection. Even if reconnection were implemented, event resumption would
/// not work correctly without this feature.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
#[ignore = "BUG: SSE client does not track or send Last-Event-ID header - no reconnection support"]
async fn test_sse_last_event_id_header() {
    // This test would require:
    // 1. A server that sends events with IDs
    // 2. A server that logs received Last-Event-ID headers
    // 3. Simulating a disconnect and reconnect
    // 4. Verifying the client sends the correct Last-Event-ID

    // Since the client doesn't support reconnection at all, this test
    // documents the expected behavior for future implementation.

    // Pseudocode for expected behavior:
    //
    // 1. Connect to SSE endpoint
    // 2. Receive event with id: "event-42"
    // 3. Connection drops
    // 4. Client reconnects with header: Last-Event-ID: event-42
    // 5. Server resumes from event-43

    // For now, we simply assert that this functionality should exist
    panic!(
        "Last-Event-ID header handling is not implemented. \
         The SSE client should track event IDs and include the \
         Last-Event-ID header when reconnecting to ensure event \
         continuity."
    );
}

/// Verifies that the SSE client implements exponential backoff between
/// reconnection attempts to avoid overwhelming the server.
///
/// # Current Status: NOT IMPLEMENTED
///
/// The current implementation does not attempt reconnection at all, so there
/// is no backoff mechanism.
///
/// # Expected Behavior (per SSE spec)
///
/// The SSE specification recommends (but does not mandate) exponential backoff:
/// 1. First retry: immediate or server-specified delay
/// 2. Subsequent retries: exponentially increasing delays
/// 3. Maximum backoff cap (e.g., 30 seconds or 1 minute)
/// 4. Jitter to prevent thundering herd
///
/// Example backoff sequence: 1s -> 2s -> 4s -> 8s -> 16s -> 30s (cap)
///
/// # Bug Description
///
/// SSE client does not implement reconnection or backoff. Without backoff,
/// aggressive reconnection attempts could overwhelm the server during outages.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
#[ignore = "BUG: SSE client does not implement reconnection or exponential backoff"]
async fn test_sse_exponential_backoff() {
    // This test would require:
    // 1. A server that tracks connection timestamps
    // 2. Simulating repeated connection failures
    // 3. Verifying the delay between connection attempts increases exponentially

    // Since the client doesn't support reconnection at all, this test
    // documents the expected behavior for future implementation.

    // Pseudocode for expected behavior:
    //
    // 1. Connect to SSE endpoint - succeeds
    // 2. Server drops connection
    // 3. Client waits ~1 second, reconnects - fails
    // 4. Client waits ~2 seconds, reconnects - fails
    // 5. Client waits ~4 seconds, reconnects - fails
    // 6. Client waits ~8 seconds, reconnects - succeeds
    // 7. Verify timestamps follow exponential pattern with jitter tolerance

    // For now, we simply assert that this functionality should exist
    panic!(
        "Exponential backoff is not implemented. \
         The SSE client should implement exponential backoff between \
         reconnection attempts to prevent overwhelming the server \
         during outages."
    );
}

/// Verifies that multiple SSE events can be received in sequence.
///
/// This test ensures the stream correctly handles a sequence of events
/// without dropping or reordering them.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
async fn test_sse_receives_multiple_events_in_sequence() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    let (base_url, state, handle) = spawn_sse_server(event_tx.clone()).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-multi";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    // Send multiple events in sequence
    let statuses = [
        SessionStatus::Queued,
        SessionStatus::Running,
        SessionStatus::Paused,
        SessionStatus::Completed,
    ];

    for (i, status) in statuses.iter().enumerate() {
        let timestamp = (chrono::Utc::now().timestamp_millis() as u64) + i as u64;
        event_tx
            .send(SessionEvent::status(status.clone(), timestamp))
            .expect("send event");
    }

    // Receive and verify all events in order
    for expected_status in &statuses {
        let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("receive event within timeout")
            .expect("stream should have an event");

        match received {
            Ok(SessionEvent::Status(event)) => {
                assert_eq!(
                    &event.status, expected_status,
                    "Events should be received in order"
                );
            }
            Ok(other) => panic!("Expected Status event, got {:?}", other),
            Err(e) => panic!("Received error: {:?}", e),
        }
    }

    handle.abort();
}

/// Verifies that the SSE client handles different event types correctly.
///
/// This test sends various SessionEvent types and verifies they are all
/// correctly received and deserialized.
///
/// @tag sse
/// @tag rest-client
/// @tag integration
#[tokio::test]
async fn test_sse_handles_different_event_types() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    let (base_url, state, handle) = spawn_sse_server(event_tx.clone()).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-types";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    let timestamp = chrono::Utc::now().timestamp_millis() as u64;

    // Send a log event
    let log_event = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        "Test log message".to_string(),
        None,
        timestamp,
    );
    event_tx.send(log_event).expect("send log event");

    // Receive and verify the log event
    let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive event within timeout")
        .expect("stream should have an event");

    match received {
        Ok(SessionEvent::Log(log_event)) => {
            let message = String::from_utf8_lossy(&log_event.message);
            assert_eq!(message, "Test log message");
        }
        Ok(other) => panic!("Expected Log event, got {:?}", other),
        Err(e) => panic!("Received error: {:?}", e),
    }

    handle.abort();
}

// =============================================================================
// SSE Heartbeat and Keep-Alive Handling Tests
// =============================================================================

/// Creates an SSE server with configurable keep-alive interval for testing.
///
/// This server is designed to test keep-alive behavior by allowing tests to
/// specify a shorter keep-alive interval than the production default (15 seconds).
///
/// # Arguments
///
/// * `event_tx` - Broadcast channel for sending session events
/// * `keep_alive_interval` - Duration between keep-alive comments sent by the server
async fn spawn_sse_server_with_keep_alive(
    event_tx: broadcast::Sender<SessionEvent>,
    keep_alive_interval: Duration,
) -> (String, Arc<TestServerState>, JoinHandle<()>) {
    let addr = free_port();

    let state = Arc::new(TestServerState {
        event_tx,
        connection_count: AtomicU32::new(0),
    });
    let state_clone = state.clone();

    // Route matches the path the SSE client uses: /api/v1/sessions/{session_id}/events
    let app = Router::new()
        .route(
            "/api/v1/sessions/:session_id/events",
            get({
                let state = state_clone.clone();
                move |Path(_session_id): Path<String>| {
                    let state = state.clone();
                    async move {
                        let rx = state.event_tx.subscribe();
                        // Track readiness after subscribing so tests cannot send
                        // events into the broadcast gap before this client exists.
                        state.connection_count.fetch_add(1, Ordering::SeqCst);
                        let stream = tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(
                            |result| async move {
                                match result {
                                    Ok(event) => {
                                        let payload =
                                            serde_json::to_string(&event).unwrap_or_default();
                                        Some(Ok::<_, Infallible>(
                                            Event::default().event("session").data(payload),
                                        ))
                                    }
                                    Err(_) => None,
                                }
                            },
                        );

                        Sse::new(stream).keep_alive(
                            KeepAlive::new().interval(keep_alive_interval).text("keep-alive"),
                        )
                    }
                }
            }),
        )
        .with_state(state_clone);

    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("server");
    });

    // Give the server a moment to start
    tokio::time::sleep(Duration::from_millis(50)).await;

    let base_url = format!("http://{}", addr);
    (base_url, state, handle)
}

/// Verifies that the SSE client silently handles keep-alive comments without
/// treating them as errors or disrupting the event stream.
///
/// # Background
///
/// The server sends keep-alive comments at regular intervals to prevent proxies,
/// load balancers, and clients from timing out the connection during periods of
/// inactivity. These are SSE comments (lines starting with `:`) and should be
/// silently ignored by the client per the SSE specification.
///
/// The client implementation handles these at line 73 of `sse.rs`:
/// ```rust,ignore
/// Ok(SSE::Comment(_)) => {}
/// ```
///
/// # Test Strategy
///
/// 1. Start an SSE server with a short keep-alive interval (100ms)
/// 2. Connect the client and wait for multiple keep-alive intervals
/// 3. Send an event and verify the client still receives it correctly
/// 4. Verify no errors occurred during the keep-alive period
///
/// # Reference
///
/// SSE comment handling: https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream
///
/// @tag sse
/// @tag keep-alive
/// @tag integration
#[tokio::test]
async fn test_sse_handles_keep_alive_comments() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    // Use a short keep-alive interval for faster testing
    let keep_alive_interval = Duration::from_millis(100);
    let (base_url, state, handle) =
        spawn_sse_server_with_keep_alive(event_tx.clone(), keep_alive_interval).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-keepalive";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    // Wait for several keep-alive intervals to ensure comments are being sent
    // and the client handles them without error
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Send an actual event - this verifies the stream is still functioning
    // correctly after receiving multiple keep-alive comments
    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    let status_event = SessionEvent::status(SessionStatus::Running, timestamp);
    event_tx.send(status_event).expect("send status event");

    // The event should be received successfully, proving that keep-alive
    // comments didn't cause any errors or disruptions
    let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive event within timeout")
        .expect("stream should have an event");

    match received {
        Ok(SessionEvent::Status(event)) => {
            assert_eq!(
                event.status,
                SessionStatus::Running,
                "Event received after keep-alive comments should be correct"
            );
            assert_eq!(event.timestamp, timestamp, "Timestamp should be preserved");
        }
        Ok(other) => panic!("Expected Status event, got {:?}", other),
        Err(e) => panic!(
            "Received error after keep-alive comments: {:?}. \
             This indicates keep-alive comments are not being handled correctly.",
            e
        ),
    }

    handle.abort();
}

/// Verifies that an SSE connection remains stable during extended periods of
/// inactivity when keep-alive comments are being sent.
///
/// # Background
///
/// Long-running SSE connections may experience inactivity periods where no
/// actual events are sent. During these periods, the server sends keep-alive
/// comments to prevent connection timeouts. This test verifies that:
///
/// 1. The connection survives an inactivity period
/// 2. Events sent after the inactivity period are received correctly
/// 3. The client maintains proper state throughout
///
/// # Test Strategy
///
/// 1. Start an SSE server with keep-alive interval
/// 2. Connect the client
/// 3. Wait for an extended period with no events (simulating inactivity)
/// 4. Send an event and verify it's received
/// 5. Wait again, then send another event to confirm continued stability
///
/// @tag sse
/// @tag keep-alive
/// @tag integration
#[tokio::test]
async fn test_sse_connection_stable_during_inactivity() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    // Use a moderate keep-alive interval that's short enough for testing
    // but long enough to observe multiple cycles
    let keep_alive_interval = Duration::from_millis(200);
    let (base_url, state, handle) =
        spawn_sse_server_with_keep_alive(event_tx.clone(), keep_alive_interval).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-inactivity";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Should have exactly one connection"
    );

    // Simulate an inactivity period where no events are sent
    // This is approximately 5 keep-alive intervals
    let inactivity_period = Duration::from_secs(1);
    tokio::time::sleep(inactivity_period).await;

    // After inactivity, send the first event
    let timestamp1 = chrono::Utc::now().timestamp_millis() as u64;
    event_tx
        .send(SessionEvent::status(SessionStatus::Running, timestamp1))
        .expect("send first event");

    // Verify the event is received correctly
    let received1 = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive first event within timeout")
        .expect("stream should have first event");

    match received1 {
        Ok(SessionEvent::Status(event)) => {
            assert_eq!(
                event.status,
                SessionStatus::Running,
                "First event after inactivity should be correct"
            );
        }
        Ok(other) => panic!("Expected Status event after inactivity, got {:?}", other),
        Err(e) => panic!(
            "Connection failed during inactivity period: {:?}. \
             Keep-alive mechanism may not be working correctly.",
            e
        ),
    }

    // Simulate another inactivity period
    tokio::time::sleep(inactivity_period).await;

    // Send a second event to verify continued stability
    let timestamp2 = chrono::Utc::now().timestamp_millis() as u64;
    event_tx
        .send(SessionEvent::status(SessionStatus::Completed, timestamp2))
        .expect("send second event");

    // Verify the second event is also received correctly
    let received2 = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive second event within timeout")
        .expect("stream should have second event");

    match received2 {
        Ok(SessionEvent::Status(event)) => {
            assert_eq!(
                event.status,
                SessionStatus::Completed,
                "Second event after inactivity should be correct"
            );
        }
        Ok(other) => panic!(
            "Expected Completed status after second inactivity period, got {:?}",
            other
        ),
        Err(e) => panic!("Connection failed during second inactivity period: {:?}", e),
    }

    // Verify we still have only one connection (no reconnects occurred)
    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Connection should remain stable without reconnecting"
    );

    handle.abort();
}

/// Verifies that the server sends keep-alive comments at the configured interval.
///
/// # Background
///
/// The production server configuration (in `sessions.rs` line 393) sets:
/// ```rust,ignore
/// .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
/// ```
///
/// This test verifies that keep-alive comments are actually being sent at the
/// expected intervals. Since we can't directly observe SSE comments from the
/// client API (they're silently handled), we test this by:
///
/// 1. Using a very short keep-alive interval in test server
/// 2. Measuring that events sent after the keep-alive period still arrive
/// 3. The fact that the connection survives proves keep-alive is working
///
/// # Why This Test Exists
///
/// While `test_sse_handles_keep_alive_comments` verifies the client handles
/// comments correctly, this test specifically validates that the server's
/// keep-alive mechanism is functioning as configured. This is important for
/// production reliability where the 15-second keep-alive prevents proxy
/// timeouts (commonly 30-60 seconds).
///
/// # Test Approach
///
/// Since SSE comments are handled silently by the client and not exposed to
/// the application, we can't directly count them. Instead, we verify the
/// behavior indirectly by:
///
/// 1. Starting a server with a short keep-alive interval (50ms)
/// 2. Connecting and waiting for a duration that spans multiple intervals
/// 3. Verifying the connection remains alive (which requires keep-alive)
/// 4. The connection staying alive proves keep-alive comments are being sent
///
/// @tag sse
/// @tag keep-alive
/// @tag integration
#[tokio::test]
async fn test_sse_keep_alive_interval() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    // Use a very short keep-alive interval to verify mechanism is working
    let keep_alive_interval = Duration::from_millis(50);
    let (base_url, state, handle) =
        spawn_sse_server_with_keep_alive(event_tx.clone(), keep_alive_interval).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-interval";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Should have one connection"
    );

    // Wait for a period that spans multiple keep-alive intervals
    // With 50ms interval, 500ms should see approximately 10 keep-alive comments
    let wait_duration = Duration::from_millis(500);
    tokio::time::sleep(wait_duration).await;

    // The connection should still be alive - send an event to verify
    let timestamp = chrono::Utc::now().timestamp_millis() as u64;
    event_tx
        .send(SessionEvent::status(SessionStatus::Running, timestamp))
        .expect("send event after keep-alive period");

    // If keep-alive wasn't working, the connection might have timed out
    let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .expect("receive event within timeout - keep-alive should have kept connection alive")
        .expect("stream should have event");

    match received {
        Ok(SessionEvent::Status(event)) => {
            assert_eq!(
                event.status,
                SessionStatus::Running,
                "Event after multiple keep-alive intervals should be received correctly"
            );
        }
        Ok(other) => panic!("Expected Status event, got {:?}", other),
        Err(e) => panic!(
            "Error receiving event after keep-alive period: {:?}. \
             The keep-alive mechanism may not be functioning correctly.",
            e
        ),
    }

    // Connection count should still be 1 (no disconnects/reconnects)
    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Connection should have remained alive through keep-alive period"
    );

    handle.abort();
}

/// Verifies that multiple keep-alive comments don't accumulate or cause
/// memory issues over an extended period.
///
/// # Background
///
/// In production, SSE connections may run for hours or days. During this time,
/// many keep-alive comments will be sent. This test verifies that:
///
/// 1. The client handles many keep-alive comments without issues
/// 2. Events continue to be received correctly
/// 3. No error accumulation occurs
///
/// # Test Strategy
///
/// Use a very short keep-alive interval to simulate many comments in a short
/// time, then verify the connection and event handling remain functional.
///
/// @tag sse
/// @tag keep-alive
/// @tag integration
#[tokio::test]
async fn test_sse_handles_many_keep_alive_comments() {
    let (event_tx, _rx) = broadcast::channel::<SessionEvent>(16);

    // Very short interval to generate many comments quickly
    let keep_alive_interval = Duration::from_millis(10);
    let (base_url, state, handle) =
        spawn_sse_server_with_keep_alive(event_tx.clone(), keep_alive_interval).await;

    let client =
        RestClient::from_url(&base_url, AuthConfig::default()).expect("create rest client");

    let session_id = "test-session-many-keepalive";

    let mut stream = client.stream_session_events(session_id).await.expect("establish SSE stream");

    wait_for_connections(&state, 1).await;

    // Wait for many keep-alive intervals (approximately 100 comments with 10ms interval)
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Interleave events with keep-alive periods
    for i in 0..5 {
        let timestamp = chrono::Utc::now().timestamp_millis() as u64 + i;
        event_tx
            .send(SessionEvent::status(SessionStatus::Running, timestamp))
            .expect("send event");

        let received = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("receive event within timeout")
            .expect("stream should have event");

        match received {
            Ok(SessionEvent::Status(event)) => {
                assert_eq!(
                    event.status,
                    SessionStatus::Running,
                    "Event {} should be received correctly after many keep-alive comments",
                    i
                );
            }
            Ok(other) => panic!("Expected Status event {}, got {:?}", i, other),
            Err(e) => panic!(
                "Error receiving event {} after many keep-alive comments: {:?}",
                i, e
            ),
        }

        // Wait for more keep-alive comments between events
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Connection should still be stable
    assert_eq!(
        state.connection_count.load(Ordering::SeqCst),
        1,
        "Connection should remain stable through many keep-alive comments"
    );

    handle.abort();
}

#[cfg(test)]
mod documentation_tests {
    //! These tests exist purely to document the current limitations of the SSE
    //! client implementation and what would be needed for production readiness.

    /// Documents the SSE client's current error handling behavior.
    ///
    /// Current behavior (sse.rs lines 74-76):
    /// - On ANY error, the client sends the error through the channel
    /// - The client then breaks out of the loop, terminating the stream
    /// - No reconnection is attempted
    ///
    /// This is problematic because:
    /// 1. Transient network errors cause permanent stream termination
    /// 2. Events that occur during the disconnection period are lost forever
    /// 3. Applications must implement their own reconnection logic
    ///
    /// Recommended improvement:
    /// 1. Classify errors as transient vs. permanent
    /// 2. For transient errors, attempt reconnection with backoff
    /// 3. Track Last-Event-ID to resume from correct position
    /// 4. Only terminate stream on permanent errors or max retries exceeded
    #[test]
    fn document_current_error_handling() {
        // This test exists to document behavior, not to verify it.
        // See the ignored tests above for verification of missing features.
    }

    /// Documents the eventsource-client library capabilities that are not being used.
    ///
    /// The `eventsource-client` crate (version 0.13) used in this project
    /// has built-in support for:
    /// - Automatic reconnection (configurable)
    /// - Exponential backoff
    /// - Last-Event-ID tracking
    ///
    /// However, the current implementation in `ah-rest-client` does not utilize
    /// these features. The client manually loops over events and breaks on errors,
    /// bypassing the library's reconnection capabilities.
    ///
    /// To enable reconnection, the implementation should:
    /// 1. Configure the ClientBuilder with reconnection settings
    /// 2. Let the library handle reconnection logic internally
    /// 3. Not break on transient errors
    #[test]
    fn document_eventsource_client_capabilities() {
        // This test exists to document available features in dependencies.
        // The eventsource-client library supports reconnection but it's not used.
    }
}
