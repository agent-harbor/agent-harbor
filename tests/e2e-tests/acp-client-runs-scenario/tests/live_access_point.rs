// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! E2E tests for Agent Harbor Access-Point in direct mode (M31).
//!
//! These tests verify the access-point's hybrid ACP mode where:
//! - `ah agent access-point` is started manually (not via `ah acp` auto-daemon)
//! - mock-agent is used as the downstream agent
//! - Tests manage the process lifecycle directly for predictable behavior
//!
//! # Test Architecture
//!
//! 1. Spawn `ah agent access-point` as a child process
//! 2. Connect to its UDS socket using raw tokio UnixStream
//! 3. Send ACP JSON-RPC messages directly (not via `ah acp`)
//! 4. Kill the process explicitly in cleanup
//!
//! # Test Scenarios
//!
//! - Basic round-trip: Verify messages route correctly through access-point
//! - Session pooling: Multiple sessions share a single agent process
//! - Multi-client join: Multiple clients can join and observe the same session
//! - ID translation: Request/response IDs are translated to prevent collisions
//! - Message backlog: Late-joining clients receive complete session history

use acp_client_runs_scenario::access_point_handle::AccessPointHandle;
use acp_client_runs_scenario::{short_socket_id, short_tmpdir};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{debug, info};

/// Initialize test tracing
fn init() {
    let _ = tracing_subscriber::fmt()
        .with_test_writer()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("debug")),
        )
        .try_init();
}

/// Get the path to the scenarios directory
fn scenarios_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/scenarios/access-point")
}

/// Helper to send a JSON-RPC message on a writer
async fn send_json_rpc(
    writer: &mut (impl tokio::io::AsyncWriteExt + Unpin),
    msg: Value,
) -> Result<()> {
    let line = serde_json::to_string(&msg)?;
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    Ok(())
}

/// Helper to receive a JSON-RPC message from a buffered reader
async fn recv_json_rpc(
    reader: &mut BufReader<impl tokio::io::AsyncReadExt + Unpin>,
) -> Result<Value> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if line.is_empty() {
        bail!("stream closed");
    }
    let msg: Value = serde_json::from_str(&line)?;
    Ok(msg)
}

/// Helper to wait for a specific method in the stream (unused but may be useful for future tests)
#[allow(dead_code)]
async fn wait_for_method(
    reader: &mut BufReader<impl tokio::io::AsyncReadExt + Unpin>,
    expected_method: &str,
    timeout_secs: u64,
) -> Result<Value> {
    let timeout_duration = std::time::Duration::from_secs(timeout_secs);
    let deadline = tokio::time::Instant::now() + timeout_duration;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("timeout waiting for method: {}", expected_method);
        }

        match tokio::time::timeout(remaining, recv_json_rpc(reader)).await {
            Ok(Ok(msg)) => {
                if let Some(method) = msg.get("method").and_then(|m| m.as_str()) {
                    if method == expected_method {
                        return Ok(msg);
                    }
                    debug!(
                        "skipping method: {} (waiting for {})",
                        method, expected_method
                    );
                } else if msg.get("result").is_some() || msg.get("error").is_some() {
                    debug!(
                        "skipping response (waiting for method: {})",
                        expected_method
                    );
                }
            }
            Ok(Err(e)) => bail!("error reading from stream: {}", e),
            Err(_) => bail!("timeout waiting for method: {}", expected_method),
        }
    }
}

/// Helper to drain session updates until prompt response
async fn drain_until_prompt_response(
    reader: &mut BufReader<impl tokio::io::AsyncReadExt + Unpin>,
    timeout_secs: u64,
) -> Result<Vec<Value>> {
    let mut updates = Vec::new();
    let timeout_duration = std::time::Duration::from_secs(timeout_secs);
    let deadline = tokio::time::Instant::now() + timeout_duration;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            bail!("timeout waiting for prompt response");
        }

        match tokio::time::timeout(remaining, recv_json_rpc(reader)).await {
            Ok(Ok(msg)) => {
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    updates.push(msg);
                } else if msg.get("result").is_some() {
                    // This is the prompt response
                    debug!("received prompt response after {} updates", updates.len());
                    return Ok(updates);
                }
            }
            Ok(Err(e)) => bail!("error reading from stream: {}", e),
            Err(_) => bail!("timeout waiting for prompt response"),
        }
    }
}

/// Verifies basic access-point routing: initialize, session/new, prompt/response.
#[tokio::test]
async fn e2e_access_point_basic_roundtrip() -> Result<()> {
    init();
    info!("Test: e2e_access_point_basic_roundtrip");

    // Create temporary directory for test artifacts
    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("ap-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_basic_roundtrip.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!(
        socket = %socket_path.display(),
        scenario = %scenario_path.display(),
        "starting access-point with mock-agent"
    );

    // Start access-point with mock-agent as downstream
    let mut ap_handle = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await
        .context("spawn access-point")?;

    // Wait for socket to be ready
    ap_handle.wait_for_ready().await.context("wait for access-point socket")?;

    // Connect to the socket
    let stream = ap_handle.connect().await?;
    let (read, write) = tokio::io::split(stream);
    let mut reader = BufReader::new(read);
    let mut writer = write;

    // Send initialize
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientInfo": {"name": "test-client", "version": "1.0.0"}
        }
    });
    send_json_rpc(&mut writer, init_req).await?;

    // Receive initialize response
    let init_resp = recv_json_rpc(&mut reader).await?;
    assert!(
        init_resp.get("result").is_some(),
        "expected initialize result"
    );
    info!("initialize successful");

    // Send session/new
    let session_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "session/new",
        "params": {
            "modelId": "mock-model",
            "cwd": workdir.display().to_string(),
            "mcpServers": []
        }
    });
    send_json_rpc(&mut writer, session_req).await?;

    // Receive session/new response
    let session_resp = recv_json_rpc(&mut reader).await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| anyhow::anyhow!("no sessionId in response"))?;
    info!(session_id, "session created");

    // Send prompt
    let prompt_req = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "session/prompt",
        "params": {
            "sessionId": session_id,
            "prompt": [{
                "type": "text",
                "text": "Test access-point routing"
            }]
        }
    });
    send_json_rpc(&mut writer, prompt_req).await?;

    // Drain session updates and wait for prompt response
    let updates = drain_until_prompt_response(&mut reader, 10).await?;
    info!("received {} session updates", updates.len());

    // Verify we got agent message chunks
    let has_agent_message = updates.iter().any(|u| {
        u.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|upd| upd.get("sessionUpdate"))
            .and_then(|su| su.as_str())
            == Some("agent_message_chunk")
    });
    assert!(has_agent_message, "expected agent_message_chunk updates");
    info!("verified agent message chunks received");

    // Cleanup
    ap_handle.kill().await?;
    info!("test completed successfully");

    Ok(())
}

/// Verifies multiple sessions share a single agent process via pooling.
#[tokio::test]
async fn e2e_access_point_session_pooling() -> Result<()> {
    init();
    info!("Test: e2e_access_point_session_pooling");

    // This test verifies that multiple sessions can share a single agent process.
    // The access-point pools agent processes by prefix/binary, so both sessions
    // should route to the same mock-agent instance.

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("pl-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_session_pooling.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting access-point for session pooling test");

    // Start access-point
    let mut ap_handle = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    ap_handle.wait_for_ready().await?;

    // Create Session A
    let stream_a = ap_handle.connect().await?;
    let (read_a, write_a) = tokio::io::split(stream_a);
    let mut reader_a = BufReader::new(read_a);
    let mut writer_a = write_a;

    // Initialize client A
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_a).await?;

    // Create session A
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;
    let session_a_resp = recv_json_rpc(&mut reader_a).await?;
    let session_a_id = session_a_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id = session_a_id, "Session A created");

    // Create Session B (different connection)
    let stream_b = ap_handle.connect().await?;
    let (read_b, write_b) = tokio::io::split(stream_b);
    let mut reader_b = BufReader::new(read_b);
    let mut writer_b = write_b;

    // Initialize client B
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_b).await?;

    // Create session B
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;
    let session_b_resp = recv_json_rpc(&mut reader_b).await?;
    let session_b_id = session_b_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id = session_b_id, "Session B created");

    // Verify both sessions have different IDs
    assert_ne!(
        session_a_id, session_b_id,
        "sessions should have unique IDs"
    );

    // Send prompts to both sessions
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_a_id,
                "prompt": [{"type": "text", "text": "Session A prompt"}]
            }
        }),
    )
    .await?;

    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_b_id,
                "prompt": [{"type": "text", "text": "Session B prompt"}]
            }
        }),
    )
    .await?;

    // Both sessions should receive responses (routed through same agent process)
    let updates_a = drain_until_prompt_response(&mut reader_a, 10).await?;
    let updates_b = drain_until_prompt_response(&mut reader_b, 10).await?;

    info!(
        "Session A received {} updates, Session B received {} updates",
        updates_a.len(),
        updates_b.len()
    );

    assert!(
        !updates_a.is_empty() && !updates_b.is_empty(),
        "both sessions should receive responses"
    );

    // Cleanup
    ap_handle.kill().await?;
    info!("session pooling test completed successfully");

    Ok(())
}

/// Verifies multiple clients can join same session via session/load.
#[tokio::test]
async fn e2e_access_point_multi_client_join() -> Result<()> {
    init();
    info!("Test: e2e_access_point_multi_client_join");

    // This test verifies that multiple clients can join the same session using session/load.
    // Client B should receive the backlog and then live updates from Client A.

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("jn-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_multi_client.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting access-point for multi-client join test");

    let mut ap_handle = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    ap_handle.wait_for_ready().await?;

    // Client A creates session
    let stream_a = ap_handle.connect().await?;
    let (read_a, write_a) = tokio::io::split(stream_a);
    let mut reader_a = BufReader::new(read_a);
    let mut writer_a = write_a;

    // Initialize and create session
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_a).await?;

    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;
    let session_resp = recv_json_rpc(&mut reader_a).await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id, "Client A created session");

    // Client A sends first prompt
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": "Client A creates session"}]
            }
        }),
    )
    .await?;

    // Wait for initial response
    let updates_a1 = drain_until_prompt_response(&mut reader_a, 10).await?;
    info!("Client A received {} initial updates", updates_a1.len());

    // Client B joins the session using session/load
    let stream_b = ap_handle.connect().await?;
    let (read_b, write_b) = tokio::io::split(stream_b);
    let mut reader_b = BufReader::new(read_b);
    let mut writer_b = write_b;

    // Initialize client B
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_b).await?;

    // Load existing session
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": {"sessionId": session_id}
        }),
    )
    .await?;

    // Receive session/load response
    let load_resp = recv_json_rpc(&mut reader_b).await?;
    assert!(
        load_resp.get("result").is_some(),
        "expected session/load result"
    );
    info!("Client B loaded session");

    // Client B should receive backlog messages
    let mut backlog_count = 0;
    let backlog_timeout = tokio::time::Duration::from_secs(2);
    let backlog_deadline = tokio::time::Instant::now() + backlog_timeout;

    while tokio::time::Instant::now() < backlog_deadline {
        match tokio::time::timeout(
            backlog_deadline.saturating_duration_since(tokio::time::Instant::now()),
            recv_json_rpc(&mut reader_b),
        )
        .await
        {
            Ok(Ok(msg)) => {
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    backlog_count += 1;
                    debug!("Client B received backlog message {}", backlog_count);
                } else {
                    // Not a session update, might be done with backlog
                    break;
                }
            }
            Ok(Err(e)) => {
                debug!("Error reading backlog: {}", e);
                break;
            }
            Err(_) => {
                debug!("Backlog timeout reached");
                break;
            }
        }
    }

    info!("Client B received {} backlog messages", backlog_count);
    assert!(
        backlog_count > 0,
        "client B should receive session history from backlog"
    );

    // Client A sends another message - Client B should receive it live
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": "Client A sends another message"}]
            }
        }),
    )
    .await?;

    // Both clients should receive the updates
    let updates_a2 = drain_until_prompt_response(&mut reader_a, 10).await?;
    info!(
        "Client A received {} updates for second prompt",
        updates_a2.len()
    );

    // Client B should also receive updates (broadcast)
    let mut client_b_updates = Vec::new();
    let update_timeout = tokio::time::Duration::from_secs(3);
    let update_deadline = tokio::time::Instant::now() + update_timeout;

    while tokio::time::Instant::now() < update_deadline {
        match tokio::time::timeout(
            update_deadline.saturating_duration_since(tokio::time::Instant::now()),
            recv_json_rpc(&mut reader_b),
        )
        .await
        {
            Ok(Ok(msg)) => {
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    client_b_updates.push(msg);
                } else if msg.get("result").is_some() {
                    // Prompt response - stop collecting
                    break;
                }
            }
            Ok(Err(e)) => {
                debug!("Error reading updates: {}", e);
                break;
            }
            Err(_) => {
                debug!("Update timeout reached");
                break;
            }
        }
    }

    info!("Client B received {} live updates", client_b_updates.len());
    assert!(
        !client_b_updates.is_empty(),
        "client B should receive live broadcast updates"
    );

    // Cleanup
    ap_handle.kill().await?;
    info!("multi-client join test completed successfully");

    Ok(())
}

/// Verifies request/response IDs are translated to prevent collisions.
#[tokio::test]
async fn e2e_access_point_id_translation() -> Result<()> {
    init();
    info!("Test: e2e_access_point_id_translation");

    // This test verifies that request/response IDs are correctly translated by the access-point
    // to prevent collisions when multiple clients use the same request IDs.

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("id-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_basic_roundtrip.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting access-point for ID translation test");

    let mut ap_handle = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    ap_handle.wait_for_ready().await?;

    // Create two clients that will use the same request IDs
    let stream_a = ap_handle.connect().await?;
    let (read_a, write_a) = tokio::io::split(stream_a);
    let mut reader_a = BufReader::new(read_a);
    let mut writer_a = write_a;

    let stream_b = ap_handle.connect().await?;
    let (read_b, write_b) = tokio::io::split(stream_b);
    let mut reader_b = BufReader::new(read_b);
    let mut writer_b = write_b;

    // Both clients send initialize with ID 1
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }),
    )
    .await?;

    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }),
    )
    .await?;

    // Both should receive responses with their original ID (1)
    let resp_a = recv_json_rpc(&mut reader_a).await?;
    let resp_b = recv_json_rpc(&mut reader_b).await?;

    let id_a = resp_a.get("id").and_then(|v| v.as_i64());
    let id_b = resp_b.get("id").and_then(|v| v.as_i64());

    assert_eq!(id_a, Some(1), "Client A should receive response with ID 1");
    assert_eq!(id_b, Some(1), "Client B should receive response with ID 1");

    info!("verified ID translation: both clients got correct response IDs");

    // Both clients create sessions with the same request ID
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;

    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;

    // Both should receive their own session/new responses
    let session_resp_a = recv_json_rpc(&mut reader_a).await?;
    let session_resp_b = recv_json_rpc(&mut reader_b).await?;

    let session_id_a = session_resp_a
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    let session_id_b = session_resp_b
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();

    assert_ne!(
        session_id_a, session_id_b,
        "sessions should have unique IDs despite same request IDs"
    );

    info!(
        "ID translation working correctly: {} != {}",
        session_id_a, session_id_b
    );

    // Cleanup
    ap_handle.kill().await?;
    info!("ID translation test completed successfully");

    Ok(())
}

/// Verifies message backlog is sent to late-joining clients via session/load.
#[tokio::test]
async fn e2e_access_point_message_backlog() -> Result<()> {
    init();
    info!("Test: e2e_access_point_message_backlog");

    // This test verifies that the access-point maintains a message backlog per session
    // and sends it to late-joining clients via session/load.

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("bl-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_multi_client.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting access-point for message backlog test");

    let mut ap_handle = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    ap_handle.wait_for_ready().await?;

    // Client A creates session and generates some history
    let stream_a = ap_handle.connect().await?;
    let (read_a, write_a) = tokio::io::split(stream_a);
    let mut reader_a = BufReader::new(read_a);
    let mut writer_a = write_a;

    // Initialize
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_a).await?;

    // Create session
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }),
    )
    .await?;
    let session_resp = recv_json_rpc(&mut reader_a).await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id, "created session for backlog test");

    // Send prompt to generate history
    send_json_rpc(
        &mut writer_a,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": "Generate some history"}]
            }
        }),
    )
    .await?;

    // Drain updates to complete the prompt
    let initial_updates = drain_until_prompt_response(&mut reader_a, 10).await?;
    info!(
        "generated {} session updates as history",
        initial_updates.len()
    );

    // Now disconnect Client A
    drop(writer_a);
    drop(reader_a);
    info!("Client A disconnected");

    // Client B joins late and should receive the backlog
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    let stream_b = ap_handle.connect().await?;
    let (read_b, write_b) = tokio::io::split(stream_b);
    let mut reader_b = BufReader::new(read_b);
    let mut writer_b = write_b;

    // Initialize Client B
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }),
    )
    .await?;
    recv_json_rpc(&mut reader_b).await?;

    // Load the session
    send_json_rpc(
        &mut writer_b,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": {"sessionId": session_id}
        }),
    )
    .await?;

    // Receive session/load response
    let load_resp = recv_json_rpc(&mut reader_b).await?;
    assert!(
        load_resp.get("result").is_some(),
        "expected session/load result"
    );

    // Collect backlog messages
    let mut backlog_messages = Vec::new();
    let backlog_timeout = tokio::time::Duration::from_secs(3);
    let backlog_deadline = tokio::time::Instant::now() + backlog_timeout;

    while tokio::time::Instant::now() < backlog_deadline {
        match tokio::time::timeout(
            backlog_deadline.saturating_duration_since(tokio::time::Instant::now()),
            recv_json_rpc(&mut reader_b),
        )
        .await
        {
            Ok(Ok(msg)) => {
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    backlog_messages.push(msg);
                    debug!("received backlog message {}", backlog_messages.len());
                } else {
                    // Not a session update, stop collecting backlog
                    break;
                }
            }
            Ok(Err(e)) => {
                debug!("error reading backlog: {}", e);
                break;
            }
            Err(_) => {
                // Timeout - backlog complete
                break;
            }
        }
    }

    info!(
        "Client B received {} backlog messages",
        backlog_messages.len()
    );

    // Verify backlog is not empty and contains expected session updates
    assert!(
        !backlog_messages.is_empty(),
        "late-joining client should receive message backlog"
    );

    // Verify we received agent_message_chunk updates in backlog
    let has_agent_chunks = backlog_messages.iter().any(|msg| {
        msg.get("params")
            .and_then(|p| p.get("update"))
            .and_then(|u| u.get("sessionUpdate"))
            .and_then(|su| su.as_str())
            == Some("agent_message_chunk")
    });

    assert!(
        has_agent_chunks,
        "backlog should contain agent_message_chunk updates"
    );

    // Cleanup
    ap_handle.kill().await?;
    info!("message backlog test completed successfully");

    Ok(())
}
