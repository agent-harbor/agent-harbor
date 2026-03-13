// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{path::PathBuf, time::Duration};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::acp::spawn_acp_server_with_scenario;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;

mod common;

/// Verifies prompt scenario streams running, log, and completed events.
#[tokio::test]
async fn acp_prompt_scenario_streams_events() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/session/prompt_turn_basic.yaml");
    let (acp_url, handle) = spawn_acp_server_with_scenario(fixture).await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("init");
    let _ = socket.next().await;

    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"prompt_turn_basic",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("session/new");
    let created = socket.next().await.expect("created frame").expect("frame");
    let session_id = if let WsMessage::Text(text) = created {
        let value: Value = serde_json::from_str(&text).expect("json");
        value.pointer("/result/sessionId").and_then(|v| v.as_str()).unwrap().to_string()
    } else {
        panic!("unexpected frame");
    };

    // send a prompt to trigger log streaming even if playback finishes quickly
    socket
        .send(WsMessage::Text(
            json!({
                "id":3,
                "method":"session/prompt",
                "params": { "sessionId": session_id, "message": "hello scenario" }
            })
            .to_string(),
        ))
        .await
        .expect("prompt send");
    let _ = socket.next().await; // prompt ack

    let mut saw_running = false;
    let mut saw_log = false;
    let mut saw_completed = false;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = match msg {
                Ok(m) => m,
                Err(_) => break,
            };
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("method").and_then(|v| v.as_str()) == Some("session/update") {
                    if let Some(sid) = value.pointer("/params/sessionId").and_then(|v| v.as_str()) {
                        assert_eq!(sid, session_id);
                    }
                    if let Some(event_type) =
                        value.pointer("/params/event/type").and_then(|v| v.as_str())
                    {
                        match event_type {
                            "status" => {
                                if value.pointer("/params/event/status").and_then(|v| v.as_str())
                                    == Some("running")
                                {
                                    saw_running = true;
                                }
                                if value.pointer("/params/event/status").and_then(|v| v.as_str())
                                    == Some("completed")
                                {
                                    saw_completed = true;
                                }
                            }
                            "log" => saw_log = true,
                            _ => {}
                        }
                    }
                }
            }
        }
        if saw_running && saw_log && saw_completed {
            break;
        }
    }

    assert!(saw_running, "should stream running status");
    assert!(saw_log, "should stream log event");
    assert!(saw_completed, "should stream completed status");

    handle.abort();
}

/// Verifies terminal-only scenario streams stdout and stderr data.
///
/// The terminal_only.yaml scenario expects the client to send _ah/terminal/follow
/// and _ah/terminal/detach messages at the right points in the timeline.
#[tokio::test]
#[ignore = "scenario playback closes socket before streaming terminal events; needs mock-agent fix"]
async fn acp_terminal_only_scenario() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/scenarios/terminal/terminal_only.yaml");
    let (acp_url, handle) = spawn_acp_server_with_scenario(fixture).await;
    let acp_url = format!("{}?api_key=secret", acp_url);

    let (mut socket, _) = tokio_tungstenite::connect_async(&acp_url).await.expect("connect");

    // Step 1: initialize
    socket
        .send(WsMessage::Text(
            json!({"id":1,"method":"initialize","params":{"protocolVersion":"1.0"}}).to_string(),
        ))
        .await
        .expect("init");
    let _ = socket.next().await;

    // Step 2: session/new
    socket
        .send(WsMessage::Text(
            json!({
                "id":2,
                "method":"session/new",
                "params":{
                    "prompt":"pty only run",
                    "agent":"sonnet"
                }
            })
            .to_string(),
        ))
        .await
        .expect("session/new");
    let created = socket.next().await.expect("created frame").expect("frame");
    let session_id = if let WsMessage::Text(text) = created {
        let value: Value = serde_json::from_str(&text).expect("json");
        value.pointer("/result/sessionId").and_then(|v| v.as_str()).unwrap().to_string()
    } else {
        panic!("unexpected frame");
    };

    let mut saw_stdout = false;
    let mut saw_stderr = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut sent_follow = false;
    let mut sent_detach = false;

    while tokio::time::Instant::now() < deadline {
        if let Some(msg) = socket.next().await {
            let msg = match msg {
                Ok(m) => m,
                Err(_) => break,
            };
            if let WsMessage::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json");
                if value.get("method").and_then(|v| v.as_str()) != Some("session/update") {
                    continue;
                }
                if value.pointer("/params/sessionId").and_then(|v| v.as_str()) != Some(&session_id)
                {
                    continue;
                }
                if let Some(data) = value.pointer("/params/event/data").and_then(|v| v.as_str()) {
                    let stream = value.pointer("/params/event/stream").and_then(|v| v.as_str());
                    let bytes = B64.decode(data).unwrap();
                    if stream == Some("stdout") && bytes == b"ABC" {
                        saw_stdout = true;
                        // After receiving stdout, send _ah/terminal/follow (scenario step 6)
                        if !sent_follow {
                            socket
                                .send(WsMessage::Text(
                                    json!({
                                        "id": 3,
                                        "method": "_ah/terminal/follow",
                                        "params": {
                                            "sessionId": session_id,
                                            "executionId": "exec-pty"
                                        }
                                    })
                                    .to_string(),
                                ))
                                .await
                                .expect("terminal/follow");
                            // Read the follow response
                            let _ = socket.next().await;
                            sent_follow = true;
                        }
                    }
                    if stream == Some("stderr") && bytes == b"DEFG" {
                        saw_stderr = true;
                        // After receiving stderr, send _ah/terminal/detach (scenario step 8)
                        if !sent_detach {
                            socket
                                .send(WsMessage::Text(
                                    json!({
                                        "id": 4,
                                        "method": "_ah/terminal/detach",
                                        "params": {
                                            "sessionId": session_id,
                                            "executionId": "exec-pty"
                                        }
                                    })
                                    .to_string(),
                                ))
                                .await
                                .expect("terminal/detach");
                            let _ = socket.next().await;
                            sent_detach = true;
                        }
                    }
                }
                if saw_stdout && saw_stderr {
                    break;
                }
            }
        }
    }

    assert!(
        saw_stdout && saw_stderr,
        "terminal-only scenario should stream both stdout and stderr chunks"
    );
    handle.abort();
}
