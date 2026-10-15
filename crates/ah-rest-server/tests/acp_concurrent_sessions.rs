// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use common::acp::{set_unique_socket_dir, spawn_acp_server_basic};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use serde_json::json;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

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
    panic!("response with id {} not received", target_id);
}

async fn expect_session_log(
    socket: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    session_id: &str,
    needle: &str,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = msg.expect("frame");
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("method").and_then(|v| v.as_str()) != Some("session/update") {
                    continue;
                }
                if let Some(sid) = value.pointer("/params/sessionId").and_then(|v| v.as_str()) {
                    assert_eq!(sid, session_id, "session/update leaked across clients");
                }
                // Delivered human prompts are typed user input (`content`);
                // other records are logs (`message`).
                let text = value
                    .pointer("/params/event/content")
                    .or_else(|| value.pointer("/params/event/message"))
                    .and_then(|v| v.as_str());
                if let Some(msg) = text {
                    if msg.contains(needle) {
                        return;
                    }
                }
            }
        }
    }
    panic!("did not observe log with needle {needle}");
}

/// Verifies concurrent ACP clients have isolated session scopes.
#[tokio::test]
async fn acp_clients_isolate_sessions() {
    let _guard = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;

    let (mut c1, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect c1");
    let (mut c2, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect c2");

    // Initialize both clients
    for (id, sock) in [(1, &mut c1), (101, &mut c2)] {
        sock.send(WsMessage::Text(
            json!({"id":id,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send init");
    }
    read_response(&mut c1, 1).await;
    read_response(&mut c2, 101).await;

    // Each creates its own session
    c1.send(WsMessage::Text(
        json!({
            "id":2,
            "method":"session/new",
            "params":{"prompt":"client-one prompt","agent":"sonnet"}
        })
        .to_string(),
    ))
    .await
    .expect("c1 new");
    c2.send(WsMessage::Text(
        json!({
            "id":102,
            "method":"session/new",
            "params":{"prompt":"client-two prompt","agent":"sonnet"}
        })
        .to_string(),
    ))
    .await
    .expect("c2 new");

    let s1 = read_response(&mut c1, 2)
        .await
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();
    let s2 = read_response(&mut c2, 102)
        .await
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .unwrap()
        .to_string();

    // Each client sends a prompt; responses should stay scoped to its session.
    c1.send(WsMessage::Text(
        json!({
            "id":3,
            "method":"session/prompt",
            "params":{"sessionId":s1,"message":"hello from client-one"}
        })
        .to_string(),
    ))
    .await
    .expect("c1 prompt");
    c2.send(WsMessage::Text(
        json!({
            "id":103,
            "method":"session/prompt",
            "params":{"sessionId":s2,"message":"hi from client-two"}
        })
        .to_string(),
    ))
    .await
    .expect("c2 prompt");

    let _ = read_response(&mut c1, 3).await;
    let _ = read_response(&mut c2, 103).await;

    let (r1, r2) = tokio::join!(
        expect_session_log(&mut c1, &s1, "client-one"),
        expect_session_log(&mut c2, &s2, "client-two")
    );
    let _ = (r1, r2);

    handle.abort();
}
