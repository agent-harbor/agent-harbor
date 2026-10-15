// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use common::acp::spawn_acp_server_basic;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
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

/// Verifies session/prompt round-trip echoes the message as a typed user-input event.
#[tokio::test]
async fn acp_prompt_round_trip() {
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
                    "prompt":"wire prompt handling",
                    "agent":"sonnet"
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
        .expect("session id")
        .to_string();

    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params":{
                    "sessionId":session_id,
                    "message":"please run the tests"
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");

    let prompt_ack = read_response(&mut socket, 3).await;
    assert_eq!(
        prompt_ack.pointer("/result/accepted").and_then(|v| v.as_bool()),
        Some(true)
    );

    // Expect the log event to flow back via session/update
    let update = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(msg) = socket.next().await {
                let msg = msg.expect("frame");
                if let WsMessage::Text(text) = msg {
                    let value: Value = serde_json::from_str(&text).expect("json");
                    // An accepted human prompt is echoed as typed user input
                    // (it keeps its role instead of a "user: " log line).
                    if value.get("method").and_then(|v| v.as_str()) == Some("session/update")
                        && value.pointer("/params/event/type").and_then(|v| v.as_str())
                            == Some("user_input")
                    {
                        if let Some(message) =
                            value.pointer("/params/event/content").and_then(|v| v.as_str())
                        {
                            if message.contains("please run the tests") {
                                return value;
                            }
                        }
                    }
                }
            }
        }
    })
    .await
    .expect("session/update timeout");

    assert_eq!(
        update.pointer("/params/event/type").and_then(|v| v.as_str()),
        Some("user_input")
    );
    assert_eq!(
        update.pointer("/params/event/content").and_then(|v| v.as_str()),
        Some("please run the tests"),
        "the delivered prompt is echoed verbatim"
    );

    handle.abort();
}

/// Gate-then-nudge parity: drive the documented schema-validation nudge
/// (`specs/Long-Horizon-Task-Execution.md:1915`) through the same
/// `session/prompt` plumbing a reviewer nudge can travel, and assert the
/// nudge body lands intact on the prompt subscriber (it is echoed back as a
/// `session/update` log event). The nudge text is `formatReviewerNudge` in
/// `ah-lib/loops/review-gates.ts`; the budget arithmetic is the review
/// loop's and is pinned by `ah-lib/tests/review-fan-out.test.ts`; this test
/// pins the *transport* — that the spec-mandated nudge text survives the
/// REST → `TaskManagerMessage::SendPrompt` → ACP `session/prompt` round
/// trip without being mangled.
#[tokio::test]
async fn acp_prompt_carries_reviewer_schema_nudge_verbatim() {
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
                    "prompt":"start reviewer",
                    "agent":"sonnet"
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
        .expect("session id")
        .to_string();

    // Spec-mandated nudge text (Long-Horizon-Task-Execution.md:1915). Keep
    // this string in sync with `formatReviewerNudge` in
    // `ah-lib/loops/review-gates.ts`.
    let output_file = "/tmp/ah_review_result.json";
    let validation_errors = "missing 'verdict' field";
    let nudge = format!(
        "System Error: The output file `{output_file}` was not found or contains invalid JSON. \
         Please ensure you write the final report to this file matching the required schema. \
         Errors: {validation_errors}"
    );

    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message": nudge.clone()
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");

    let prompt_ack = read_response(&mut socket, 3).await;
    assert_eq!(
        prompt_ack.pointer("/result/accepted").and_then(|v| v.as_bool()),
        Some(true)
    );

    let update = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(msg) = socket.next().await {
                let msg = msg.expect("frame");
                if let WsMessage::Text(text) = msg {
                    let value: Value = serde_json::from_str(&text).expect("json");
                    // An accepted human prompt is echoed as typed user input
                    // (it keeps its role instead of a "user: " log line).
                    if value.get("method").and_then(|v| v.as_str()) == Some("session/update")
                        && value.pointer("/params/event/type").and_then(|v| v.as_str())
                            == Some("user_input")
                    {
                        if let Some(message) =
                            value.pointer("/params/event/content").and_then(|v| v.as_str())
                        {
                            if message.contains("System Error") {
                                return value;
                            }
                        }
                    }
                }
            }
        }
    })
    .await
    .expect("session/update timeout while waiting for nudge echo");

    let echoed = update
        .pointer("/params/event/content")
        .and_then(|v| v.as_str())
        .expect("session/update content");
    assert_eq!(echoed, nudge, "nudge must be echoed verbatim");
    assert!(
        echoed.contains("System Error"),
        "nudge echo missing 'System Error' prefix: {echoed}"
    );
    assert!(
        echoed.contains("valid JSON"),
        "nudge echo missing 'valid JSON' substring: {echoed}"
    );
    assert!(
        echoed.contains(output_file),
        "nudge echo missing output file path {output_file}: {echoed}"
    );
    assert!(
        echoed.contains(validation_errors),
        "nudge echo missing validation errors substring: {echoed}"
    );

    handle.abort();
}

/// Verifies session/prompt rejects when context limit is exceeded.
#[tokio::test]
async fn acp_prompt_rejects_on_context_limit() {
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

    let base_prompt = "A".repeat(15_000);
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt": base_prompt,
                    "agent":"sonnet"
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
        .expect("session id")
        .to_string();

    let second_turn = "second-turn-too-long".repeat(80); // ~1.9k chars
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params":{
                    "sessionId": session_id,
                    "message": second_turn
                }
            })
            .to_string(),
        ))
        .await
        .expect("send session/prompt");

    let prompt_ack = read_response(&mut socket, 3).await;
    assert_eq!(
        prompt_ack.pointer("/result/accepted").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(
        prompt_ack.pointer("/result/stopReason").and_then(|v| v.as_str()),
        Some("context_limit")
    );
    let limit = prompt_ack
        .pointer("/result/limitChars")
        .and_then(|v| v.as_u64())
        .expect("limitChars");
    let used = prompt_ack
        .pointer("/result/usedChars")
        .and_then(|v| v.as_u64())
        .expect("usedChars");
    assert!(used > limit, "rejected prompt should exceed context budget");

    // ensure the rejected prompt did not get echoed back as delivered user input
    let echoed = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            if let Some(msg) = socket.next().await {
                let msg = msg.expect("frame");
                if let WsMessage::Text(text) = msg {
                    let value: Value = serde_json::from_str(&text).expect("json");
                    // An accepted human prompt is echoed as typed user input
                    // (it keeps its role instead of a "user: " log line).
                    if value.get("method").and_then(|v| v.as_str()) == Some("session/update")
                        && value.pointer("/params/event/type").and_then(|v| v.as_str())
                            == Some("user_input")
                    {
                        if let Some(message) =
                            value.pointer("/params/event/content").and_then(|v| v.as_str())
                        {
                            if message.contains("second-turn-too-long") {
                                return Some(value);
                            }
                        }
                    }
                }
            } else {
                return None;
            }
        }
    })
    .await;
    assert!(
        echoed.is_err(),
        "rejected prompt should not be recorded as session/update user input"
    );

    handle.abort();
}
