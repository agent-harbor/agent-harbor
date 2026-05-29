// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use common::acp::{set_unique_socket_dir, spawn_acp_server_basic};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use serde_json::json;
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

/// Verifies session/new response includes model catalog with available models.
#[tokio::test]
async fn acp_session_new_includes_model_catalog() {
    let _guard = set_unique_socket_dir();
    let (acp_url, handle) = spawn_acp_server_basic().await;

    let (mut socket, _) =
        tokio_tungstenite::connect_async(common::acp::acp_request_with_api_key(&acp_url))
            .await
            .expect("connect");

    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("send initialize");
    read_response(&mut socket, 1).await;

    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"collect model catalog",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/new");
    let created = read_response(&mut socket, 2).await;
    let models = created.pointer("/result/models/availableModels").cloned();
    let current = created
        .pointer("/result/models/currentModelId")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let available = models.expect("models block present");
    assert!(
        available.as_array().map(|a| !a.is_empty()).unwrap_or(false),
        "availableModels should be a non-empty array"
    );
    let current = current.expect("currentModelId present");
    let in_available = available.as_array().unwrap().iter().any(|m| {
        m.pointer("/modelId")
            .and_then(|v| v.as_str())
            .map(|id| id == current)
            .unwrap_or(false)
    });
    assert!(
        in_available,
        "current model should be one of the available models"
    );

    // Ensure load echoes model state too.
    let session_id = created
        .pointer("/result/sessionId")
        .and_then(|v| v.as_str())
        .expect("session id");
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/load",
                "params":{"sessionId":session_id}
            })
            .to_string(),
        ))
        .await
        .expect("send session/load");
    let loaded = read_response(&mut socket, 3).await;
    let load_models = loaded.pointer("/result/models/availableModels").cloned();
    assert!(
        load_models
            .as_ref()
            .and_then(|v| v.as_array())
            .map(|a| !a.is_empty())
            .unwrap_or(false),
        "load response should include availableModels"
    );

    handle.abort();
}
