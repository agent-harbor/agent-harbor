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
