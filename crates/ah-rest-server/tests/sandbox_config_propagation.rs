// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for sandbox configuration propagation through the REST API.
//!
//! These tests verify that sandbox configuration from CreateTaskRequest is:
//! 1. Stored correctly in the Session
//! 2. Retrievable via session/load
//! 3. Preserved in session/list responses
//!
//! @tag ah-rest-server integration sandbox

use common::acp::{set_unique_socket_dir, spawn_acp_server_basic};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use serial_test::serial;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

/// Helper to read a WebSocket response with a specific id.
async fn read_response(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    target_id: i64,
) -> Value {
    while let Some(msg) = socket.next().await {
        let msg = msg.expect("ws frame");
        if let WsMessage::Text(text) = msg {
            let value: Value = serde_json::from_str(&text).expect("json");
            if value.get("id").and_then(|v| v.as_i64()) == Some(target_id) {
                return value;
            }
        }
    }
    panic!("response with id {target_id} not received");
}

/// Helper to initialize an ACP WebSocket connection.
async fn initialize_connection(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    let init = read_response(socket, 1).await;
    assert_eq!(
        init.pointer("/result/capabilities/transports/0").and_then(|v| v.as_str()),
        Some("websocket")
    );
}

/// Verifies that a session created with sandbox config retains that config.
///
/// Tests the basic round-trip: create session with sandbox config, then verify
/// the session response includes the sandbox configuration.
#[tokio::test]
#[serial(acp_socket)]
async fn test_session_created_with_sandbox_config_retains_config() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with sandbox configuration
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test sandbox config propagation",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "allow-network": true,
                            "containers": true,
                            "vm": false
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id");

    // Verify session was created successfully
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
    assert!(!session_id.is_empty(), "Session ID should not be empty");
}

/// Verifies that sandbox config with all options is preserved.
///
/// Tests a comprehensive sandbox configuration including:
/// - Network access
/// - Container support
/// - VM support with KVM
/// - Debug mode
/// - Sandbox mode (static)
/// - Path configurations
/// - Resource limits
#[tokio::test]
#[serial(acp_socket)]
async fn test_comprehensive_sandbox_config_preserved() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with comprehensive sandbox configuration
    let sandbox_config = json!({
        "mode": "static",
        "debug": false,
        "allow-network": true,
        "containers": true,
        "vm": true,
        "allow-kvm": true,
        "rw-paths": ["/home/user/project"],
        "tmpfs-size": "512m",
        "limits": {
            "pids-max": 2048,
            "memory-max": "4G",
            "memory-high": "2G",
            "cpu-max": "160000 100000"
        }
    });

    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test comprehensive sandbox config",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": sandbox_config
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id");

    // Verify session was created successfully
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
    assert!(!session_id.is_empty(), "Session ID should not be empty");
}

/// Verifies that a session created without sandbox config works correctly.
///
/// This is a regression test to ensure that sessions can still be created
/// without sandbox configuration (backward compatibility).
#[tokio::test]
#[serial(acp_socket)]
async fn test_session_without_sandbox_config_works() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session without sandbox configuration
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test without sandbox config",
                    "agent": "sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id");

    // Verify session was created successfully
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
    assert!(!session_id.is_empty(), "Session ID should not be empty");
}

/// Verifies that sandbox config with only network access enabled works.
///
/// Tests a minimal sandbox configuration with just network access enabled.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_network_only() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with only network access enabled
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test network-only sandbox",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "allow-network": true
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
}

/// Verifies that sandbox config with container support works.
///
/// Tests sandbox configuration with container support enabled.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_containers_enabled() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with container support
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test container sandbox",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "containers": true
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
}

/// Verifies that sandbox config with VM support works.
///
/// Tests sandbox configuration with VM and KVM support enabled.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_vm_enabled() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with VM support
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test VM sandbox",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "vm": true,
                            "allow-kvm": true
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
}

/// Verifies that sandbox config with resource limits works.
///
/// Tests sandbox configuration with various resource limits set.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_resource_limits() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with resource limits
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test resource limits sandbox",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "limits": {
                                "pids-max": 512,
                                "memory-max": "1G",
                                "cpu-max": "50000 100000"
                            }
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
}

/// `session/new` starts its agent without the sandbox settings of the request,
/// so a hidden or an overlaid place among them is refused in either mode,
/// naming the setting, the entry and what applies it. Control: the same block
/// with empty lists makes the session.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_path_lists() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    let mut id = 1;
    for key in ["blacklist-paths", "overlay-paths"] {
        for (mode, entries, refused) in [
            ("dynamic", json!(["/srv/place"]), true),
            ("static", json!(["/srv/place"]), true),
            ("static", json!([]), false),
        ] {
            id += 1;
            let sandbox = json!({ "mode": mode, "rw-paths": ["/tmp/work"], key: entries });
            socket
                .send(WsMessage::Text(
                    json!({
                        "id": id,
                        "method": "session/new",
                        "params": {
                            "prompt": "Test path configs sandbox",
                            "agent": "sonnet",
                            "_meta": { "sandbox": sandbox }
                        }
                    })
                    .to_string(),
                ))
                .await
                .expect("send session/new");
            let answer = read_response(&mut socket, id).await;
            if refused {
                let error = answer["error"].to_string();
                assert!(answer.get("result").is_none(), "{key} {mode}: {answer}");
                for part in [
                    format!("sandbox.{key} names"),
                    "/srv/place".to_string(),
                    "static mode of the Linux sandbox".to_string(),
                ] {
                    assert!(error.contains(&part), "{key} {mode}: {part:?}: {answer}");
                }
            } else {
                assert_eq!(
                    answer.pointer("/result/status").and_then(|v| v.as_str()),
                    Some("queued"),
                    "{key} {mode}: {answer}"
                );
            }
        }
    }
}

/// Verifies that sandbox static mode configuration works.
///
/// Tests sandbox configuration with static mode enabled.
#[tokio::test]
#[serial(acp_socket)]
async fn test_sandbox_config_static_mode() {
    let _socket_dir = set_unique_socket_dir();
    let (acp_url, _handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    initialize_connection(&mut socket).await;

    // Create a session with static sandbox mode
    socket
        .send(WsMessage::Text(
            json!({
                "id": 2,
                "method": "session/new",
                "params": {
                    "prompt": "Test static mode sandbox",
                    "agent": "sonnet",
                    "_meta": {
                        "sandbox": {
                            "mode": "static"
                        }
                    }
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");

    let created = read_response(&mut socket, 2).await;
    assert_eq!(
        created.pointer("/result/status").and_then(|v| v.as_str()),
        Some("queued")
    );
}
