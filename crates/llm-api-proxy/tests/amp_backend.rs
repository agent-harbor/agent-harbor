// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Proxy-level tests for the amp RivetKit / thread-actor backend.
//!
//! These mount the SAME shared `amp_poc_backend::amp_proto` server core that
//! `llm-api-proxy`'s `maybe_add_amp_backend` mounts on the live proxy router,
//! and drive the full amp bootstrap + tool_lease → approval → result flow with
//! a synthetic WS client standing in for amp (so no real `amp` binary is
//! needed here — the real-amp parity proof is the native-TUI e2e in
//! `tests/e2e-tests/acp-client-runs-scenario`). This locks the shared protocol
//! module the proxy depends on.

use std::net::SocketAddr;

use amp_poc_backend::amp_proto::{AmpProtoConfig, AmpState, amp_routes};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Bind the shared amp routes on an ephemeral port and return the address.
async fn spawn_amp_server(marker: Option<std::path::PathBuf>) -> SocketAddr {
    // This test drives the standalone approval flow, which has no scenario
    // roles and no workspace to resolve a relative tool path against.
    // Defaulted rather than spelled out, so a field added for the
    // scenario-driven host does not break this test.
    let state = AmpState::new(AmpProtoConfig {
        marker,
        framelog: None,
        scenario_tools: Vec::new(),
        ..Default::default()
    });
    let app = amp_routes(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// The HTTP bootstrap endpoints amp hits before opening any WebSocket must
/// return the shapes amp requires (see SPEC.md).
#[tokio::test]
async fn amp_http_bootstrap_shapes() {
    let addr = spawn_amp_server(None).await;
    let base = format!("http://{addr}");
    let client = reqwest::Client::new();

    // getUserInfo -> ok + email/features top-level on result.
    let v: serde_json::Value = client
        .post(format!("{base}/api/internal?getUserInfo"))
        .body("{}")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["result"]["email"], "auth-bypass-user@example.com");
    assert!(v["result"]["features"].is_array());

    // thread-actors -> threadId + wsToken + ownerUserId + numeric threadVersion.
    let v: serde_json::Value = client
        .post(format!("{base}/api/thread-actors"))
        .body(r#"{"executorType":"local-client","agentMode":"smart"}"#)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(v["threadId"].as_str().unwrap().starts_with("T-"));
    assert!(v["wsToken"].is_string());
    assert!(v["ownerUserId"].is_string());
    assert!(v["threadVersion"].is_number());

    // actors metadata -> clientEndpoint pointing back at us under /actors.
    let v: serde_json::Value = client
        .get(format!("{base}/actors/metadata?namespace=default"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ep = v["clientEndpoint"].as_str().unwrap();
    assert!(ep.ends_with("/actors"), "clientEndpoint was {ep}");
}

/// Drive the thread-actor JSON-RPC WebSocket exactly the way amp does and assert
/// the server leases the Bash tool, then on an accepted approval reports the
/// tool result back and (fallback) touches the marker. This exercises the
/// tool_lease → approval → executor_tool_result state machine end-to-end.
#[tokio::test]
async fn amp_thread_actor_tool_lease_approval_roundtrip() {
    let marker = tempfile::TempDir::new().unwrap();
    let marker_path = marker.path().join("marker");
    let addr = spawn_amp_server(Some(marker_path.clone())).await;

    // Connect to the thread-actor raw JSON WS (same path amp dials).
    let url = format!(
        "ws://{addr}/actors/gateway/threadActor/websocket/?rvt-namespace=default&rvt-method=get&rvt-key=T-test"
    );
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&url).await.unwrap();

    // 1. executor_connect (JSON-RPC request) -> expect executor_connected result.
    ws.send(WsMessage::Text(
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "executor_connect",
            "params": { "clientId": "test-exec" }
        })
        .to_string(),
    ))
    .await
    .unwrap();

    // 2. client_append_user_msg -> kicks the mock turn -> server sends tool_lease.
    ws.send(WsMessage::Text(
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "2",
            "method": "client_append_user_msg",
            "params": { "content": "please run a shell command", "messageId": "M-x" }
        })
        .to_string(),
    ))
    .await
    .unwrap();

    // Read frames until we see the tool_lease notification.
    let mut leased_tool_call_id: Option<String> = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await;
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let text = match msg {
            WsMessage::Text(t) => t.to_string(),
            WsMessage::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            _ => continue,
        };
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v["method"] == "tool_lease" {
            assert_eq!(v["params"]["toolName"], "Bash");
            let cmd = v["params"]["args"]["cmd"].as_str().unwrap();
            assert!(
                cmd.contains("touch") && cmd.contains("marker"),
                "leased cmd was {cmd}"
            );
            leased_tool_call_id = v["params"]["toolCallId"].as_str().map(|s| s.to_string());
            break;
        }
    }
    let tool_call_id = leased_tool_call_id.expect("server never sent a tool_lease");

    // 3. Approve it (client_tool_approval_response accepted:true).
    ws.send(WsMessage::Text(
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "3",
            "method": "client_tool_approval_response",
            "params": { "toolCallId": tool_call_id, "accepted": true }
        })
        .to_string(),
    ))
    .await
    .unwrap();

    // 4. Expect executor_tool_result back from the server.
    let mut saw_result = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next()).await;
        let msg = match next {
            Ok(Some(Ok(m))) => m,
            _ => break,
        };
        let text = match msg {
            WsMessage::Text(t) => t.to_string(),
            WsMessage::Binary(b) => String::from_utf8_lossy(&b).to_string(),
            _ => continue,
        };
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v["method"] == "executor_tool_result" {
            saw_result = true;
            break;
        }
    }
    assert!(saw_result, "server never reported executor_tool_result");

    // The fallback tool-run touched the marker (on the real amp path amp runs it
    // itself; here the synthetic client relies on the server-side fallback).
    assert!(marker_path.exists(), "marker file was not created");
}
