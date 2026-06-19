// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use common::acp::spawn_acp_server_with_limit;
use futures::{SinkExt, StreamExt};
use hyper::StatusCode;
use serde_json::json;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as WsMessage};

mod common;

/// Verifies basic ACP WebSocket transport ping/echo round-trip.
#[tokio::test]
async fn acp_transport_smoke() {
    let (acp_url, handle) = spawn_acp_server_with_limit(4).await;

    let request = json!({
        "id": 1,
        "method": "ping",
        "params": { "echo": "hello" }
    });
    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");
    socket.send(WsMessage::Text(request.to_string())).await.expect("send ping");
    let response = match socket.next().await.expect("response").expect("ws frame") {
        WsMessage::Text(text) => serde_json::from_str::<serde_json::Value>(&text).expect("json"),
        other => panic!("expected text response, got {other:?}"),
    };

    assert_eq!(response.get("id").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(
        response.get("result").and_then(|v| v.get("echo")).and_then(|v| v.as_str()),
        Some("hello")
    );

    handle.abort();
}

/// Verifies ACP WebSocket authentication rejects credentials embedded in the URL.
#[tokio::test]
async fn acp_query_api_key_is_rejected() {
    let (acp_url, handle) = spawn_acp_server_with_limit(4).await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let err = tokio_tungstenite::connect_async(&acp_url)
        .await
        .expect_err("query-string API key must not authenticate");
    match err {
        WsError::Http(response) => {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        other => panic!("expected HTTP 401, got {other:?}"),
    }

    handle.abort();
}

/// Verifies UDS ACP clients cannot create sessions before authenticating when
/// ACP inherits the REST API key/JWT policy.
#[cfg(unix)]
#[tokio::test]
async fn acp_uds_rejects_session_new_before_authenticate() {
    use common::acp::spawn_acp_server;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let socket_dir = tempfile::tempdir().expect("socket dir");
    let socket_path = socket_dir.path().join("acp.sock");
    let configured_socket_path = socket_path.clone();
    let (_acp_url, handle) = spawn_acp_server(
        |cfg| {
            cfg.acp.uds_path = Some(configured_socket_path);
        },
        None,
    )
    .await;

    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        socket_path.exists(),
        "ACP UDS socket was not created at {}",
        socket_path.display()
    );

    let stream = ah_ipc::connect(&socket_path).await.expect("connect ACP UDS");
    let (reader, mut writer) = tokio::io::split(stream);
    let mut lines = BufReader::new(reader).lines();

    writer
        .write_all(
            format!(
                "{}\n",
                json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}})
            )
            .as_bytes(),
        )
        .await
        .expect("write initialize");
    let init_line = lines
        .next_line()
        .await
        .expect("read initialize response")
        .expect("initialize response line");
    let init_response: serde_json::Value =
        serde_json::from_str(&init_line).expect("initialize response json");
    assert_eq!(init_response.get("id").and_then(|v| v.as_i64()), Some(1));
    assert!(
        init_response.get("result").is_some(),
        "initialize should remain available before authentication: {init_response}"
    );

    writer
        .write_all(
            format!(
                "{}\n",
                json!({
                    "id":2,
                    "method":"session/new",
                    "params":{
                        "prompt":"unauthenticated UDS session creation attempt",
                        "agent":"sonnet"
                    }
                })
            )
            .as_bytes(),
        )
        .await
        .expect("write unauthenticated session/new");
    let denied_line = lines
        .next_line()
        .await
        .expect("read denied response")
        .expect("denied response line");
    let denied: serde_json::Value = serde_json::from_str(&denied_line).expect("denied json");

    assert_eq!(denied.get("id").and_then(|v| v.as_i64()), Some(2));
    assert!(
        denied.get("error").is_some(),
        "unauthenticated session/new must be denied: {denied}"
    );
    assert!(
        denied.to_string().contains("authenticate must be called"),
        "denial must identify the missing ACP authentication step: {denied}"
    );
    assert!(
        denied.pointer("/result/sessionId").is_none(),
        "denied response must not expose a session capability: {denied}"
    );

    handle.abort();
}

/// Verifies ACP rate limiting rejects connections exceeding limit.
#[tokio::test]
async fn acp_rate_limit() {
    let (acp_url, handle) = spawn_acp_server_with_limit(1).await;

    // First connection succeeds and holds the permit.
    let (mut socket1, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("first connect");

    // Second connection should hit rate limit.
    let err = tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
        .await
        .unwrap_err();
    match err {
        WsError::Http(response) => {
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        other => panic!("expected HTTP 429, got {other:?}"),
    }

    let _ = socket1.close(None).await;
    handle.abort();
}
