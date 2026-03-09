// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for `ah acp` client in daemon mode (M32).
//!
//! These tests verify the `ah acp` client command's behavior when connecting
//! to a pre-existing access-point daemon (not via auto-spawning).
//!
//! # Test Architecture
//!
//! 1. Spawn `ah agent access-point` as a managed child process (the "daemon")
//! 2. Spawn `ah acp --daemonize never` to connect as a client
//! 3. Communicate with the client via stdin/stdout (ACP JSON-RPC)
//! 4. Kill both processes explicitly in cleanup
//!
//! # Critical: Process Management
//!
//! We NEVER rely on `ah acp --daemonize auto` because auto-daemonization uses
//! `setsid()` to detach the daemon, making it impossible to reliably track and kill.
//!
//! Instead, ALL tests:
//! - Start `ah agent access-point` directly as a managed child process
//! - Use `ah acp --daemonize never` for clients (refuses to spawn daemon)
//!
//! # Test Scenarios
//!
//! - `e2e_acp_client_single`: Single client connects, sends messages, verifies responses
//! - `e2e_acp_client_session_persistence`: Session persists across client reconnects
//! - `e2e_acp_client_multi_concurrent`: Multiple clients work independently
//! - `e2e_acp_client_daemonize_never_failure`: Daemonize=never fails without existing daemon

use acp_client_runs_scenario::access_point_handle::AccessPointHandle;
use acp_client_runs_scenario::acp_client_handle::{AcpClientHandle, drain_until_prompt_response};
use acp_client_runs_scenario::{short_socket_id, short_tmpdir};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::path::PathBuf;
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

/// Test: Single ah acp client connects to managed daemon
///
/// This test verifies basic client functionality:
/// - Client connects to existing daemon via UDS socket
/// - Client sends/receives ACP messages via stdin/stdout
/// - Session persists after client disconnects
/// - Daemon continues running after client exits
#[tokio::test]
async fn e2e_acp_client_single() -> Result<()> {
    init();
    info!("Test: e2e_acp_client_single");

    if cfg!(windows) {
        ci_skip_tracker::skip!("Server lifecycle and Unix domain sockets not supported on Windows");
    }

    // Create temporary directory for test artifacts
    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("sg-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_basic_roundtrip.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!(
        socket = %socket_path.display(),
        scenario = %scenario_path.display(),
        "starting managed daemon (access-point)"
    );

    // Start managed daemon (access-point with mock-agent)
    let mut daemon = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await
        .context("spawn access-point daemon")?;

    daemon.wait_for_ready().await.context("wait for daemon socket")?;
    info!(pid = daemon.pid(), "daemon is ready");

    // Start ah acp client with daemonize=never
    let mut client = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await
        .context("spawn ah acp client")?;

    info!(pid = client.pid(), "ah acp client spawned");

    // Send initialize
    client
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": {"name": "test-client", "version": "1.0.0"}
            }
        }))
        .await?;

    // Receive initialize response
    let init_resp = client.recv_json_rpc().await?;
    assert!(
        init_resp.get("result").is_some(),
        "expected initialize result"
    );
    info!("initialize successful");

    // Send session/new
    client
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "modelId": "mock-model",
                "cwd": workdir.display().to_string(),
                "mcpServers": []
            }
        }))
        .await?;

    // Receive session/new response
    let session_resp = client.recv_json_rpc().await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| anyhow::anyhow!("no sessionId in response"))?;
    info!(session_id, "session created");

    // Send prompt
    client
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{
                    "type": "text",
                    "text": "Test client routing"
                }]
            }
        }))
        .await?;

    // Drain session updates and wait for prompt response
    let updates = drain_until_prompt_response(&mut client, 10).await?;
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

    // Kill client
    client.kill().await?;
    info!("client killed");

    // Verify daemon is still running
    match daemon.try_wait()? {
        Some(status) => {
            bail!("daemon exited unexpectedly with status: {}", status);
        }
        None => {
            info!("verified daemon still running after client exit");
        }
    }

    // Cleanup daemon
    daemon.kill().await?;
    info!("test completed successfully");

    Ok(())
}

/// Test: Client reconnect - Session persistence
///
/// This test verifies that:
/// - Client A creates a session and sends a prompt
/// - Client A disconnects
/// - Client B reconnects and loads the same session
/// - Client B receives the message backlog (session history)
#[tokio::test]
async fn e2e_acp_client_session_persistence() -> Result<()> {
    init();
    info!("Test: e2e_acp_client_session_persistence");

    if cfg!(windows) {
        ci_skip_tracker::skip!("Server lifecycle and Unix domain sockets not supported on Windows");
    }

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("ps-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_multi_client.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting managed daemon for session persistence test");

    // Start managed daemon
    let mut daemon = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    daemon.wait_for_ready().await?;

    // Client A: Create session and send prompt
    let mut client_a = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await?;

    info!(pid = client_a.pid(), "Client A spawned");

    // Initialize
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }))
        .await?;
    client_a.recv_json_rpc().await?;

    // Create session
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }))
        .await?;
    let session_resp = client_a.recv_json_rpc().await?;
    let session_id = session_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id, "Client A created session");

    // Send prompt
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": "Initial session history"}]
            }
        }))
        .await?;

    // Wait for prompt completion
    let initial_updates = drain_until_prompt_response(&mut client_a, 10).await?;
    info!(
        "Client A received {} initial updates",
        initial_updates.len()
    );

    // Disconnect Client A
    client_a.kill().await?;
    info!("Client A disconnected");

    // Give daemon a moment to process
    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

    // Client B: Reconnect and load session
    let mut client_b = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await?;

    info!(pid = client_b.pid(), "Client B spawned");

    // Initialize
    client_b
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }))
        .await?;
    client_b.recv_json_rpc().await?;

    // Load existing session
    client_b
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/load",
            "params": {"sessionId": session_id}
        }))
        .await?;

    let load_resp = client_b.recv_json_rpc().await?;
    assert!(
        load_resp.get("result").is_some(),
        "expected session/load result"
    );
    info!("Client B loaded session");

    // Collect backlog messages
    let mut backlog_messages = Vec::new();
    let backlog_timeout = tokio::time::Duration::from_secs(3);
    let backlog_deadline = tokio::time::Instant::now() + backlog_timeout;

    while tokio::time::Instant::now() < backlog_deadline {
        let remaining = backlog_deadline.saturating_duration_since(tokio::time::Instant::now());
        match client_b.recv_json_rpc_timeout(remaining).await {
            Ok(msg) => {
                if msg.get("method").and_then(|m| m.as_str()) == Some("session/update") {
                    backlog_messages.push(msg);
                    debug!("received backlog message {}", backlog_messages.len());
                } else {
                    // Not a session update, might be done with backlog
                    break;
                }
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

    assert!(
        !backlog_messages.is_empty(),
        "Client B should receive session history from backlog"
    );

    // Verify backlog contains agent_message_chunk updates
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
    client_b.kill().await?;
    daemon.kill().await?;
    info!("session persistence test completed successfully");

    Ok(())
}

/// Test: Multiple concurrent clients
///
/// This test verifies that:
/// - Multiple clients can connect to the same daemon
/// - Each client creates its own session
/// - Sessions are independent (no cross-talk)
/// - Responses are routed correctly to each client
#[tokio::test]
async fn e2e_acp_client_multi_concurrent() -> Result<()> {
    init();
    info!("Test: e2e_acp_client_multi_concurrent");

    if cfg!(windows) {
        ci_skip_tracker::skip!("Server lifecycle and Unix domain sockets not supported on Windows");
    }

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("ml-{}.sock", short_socket_id()));
    let scenario_path = scenarios_dir().join("ap_session_pooling.yaml");
    let workdir = tmpdir.path().join("workdir");
    std::fs::create_dir_all(&workdir)?;

    info!("starting managed daemon for multi-client test");

    // Start managed daemon
    let mut daemon = AccessPointHandle::builder(&socket_path)
        .agent_cmd(format!(
            "mock-agent --scenario {} --cwd {}",
            scenario_path.display(),
            workdir.display()
        ))
        .disable_standard_agents()
        .spawn()
        .await?;

    daemon.wait_for_ready().await?;

    // Start Client A
    let mut client_a = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await?;

    info!(pid = client_a.pid(), "Client A spawned");

    // Initialize Client A
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-a"}}
        }))
        .await?;
    client_a.recv_json_rpc().await?;

    // Create session A
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }))
        .await?;
    let session_a_resp = client_a.recv_json_rpc().await?;
    let session_a_id = session_a_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id = session_a_id, "Client A created session");

    // Start Client B
    let mut client_b = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await?;

    info!(pid = client_b.pid(), "Client B spawned");

    // Initialize Client B
    client_b
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": 1, "clientInfo": {"name": "client-b"}}
        }))
        .await?;
    client_b.recv_json_rpc().await?;

    // Create session B
    client_b
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {"modelId": "mock-model", "cwd": workdir.display().to_string(), "mcpServers": []}
        }))
        .await?;
    let session_b_resp = client_b.recv_json_rpc().await?;
    let session_b_id = session_b_resp
        .get("result")
        .and_then(|r| r.get("sessionId"))
        .and_then(|s| s.as_str())
        .unwrap();
    info!(session_id = session_b_id, "Client B created session");

    // Verify sessions have different IDs
    assert_ne!(
        session_a_id, session_b_id,
        "sessions should have unique IDs"
    );

    // Send prompts to both sessions concurrently
    client_a
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_a_id,
                "prompt": [{"type": "text", "text": "Client A prompt"}]
            }
        }))
        .await?;

    client_b
        .send_json_rpc(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_b_id,
                "prompt": [{"type": "text", "text": "Client B prompt"}]
            }
        }))
        .await?;

    // Both clients should receive responses
    let updates_a = drain_until_prompt_response(&mut client_a, 10).await?;
    let updates_b = drain_until_prompt_response(&mut client_b, 10).await?;

    info!(
        "Client A received {} updates, Client B received {} updates",
        updates_a.len(),
        updates_b.len()
    );

    assert!(
        !updates_a.is_empty() && !updates_b.is_empty(),
        "both clients should receive responses"
    );

    // Verify no cross-talk: updates should only contain their own session IDs
    let has_wrong_session_a = updates_a.iter().any(|u| {
        u.get("params")
            .and_then(|p| p.get("sessionId"))
            .and_then(|s| s.as_str())
            .map(|s| s == session_b_id)
            .unwrap_or(false)
    });

    let has_wrong_session_b = updates_b.iter().any(|u| {
        u.get("params")
            .and_then(|p| p.get("sessionId"))
            .and_then(|s| s.as_str())
            .map(|s| s == session_a_id)
            .unwrap_or(false)
    });

    assert!(
        !has_wrong_session_a,
        "Client A should not receive Client B's session updates"
    );
    assert!(
        !has_wrong_session_b,
        "Client B should not receive Client A's session updates"
    );

    info!("verified no cross-talk between sessions");

    // Cleanup
    client_a.kill().await?;
    client_b.kill().await?;
    daemon.kill().await?;
    info!("multi-client test completed successfully");

    Ok(())
}

/// Test: Daemonize=never failure mode
///
/// This test verifies that:
/// - When no daemon is running
/// - `ah acp --daemonize never` doesn't spawn a daemon
/// - The client keeps retrying (current implementation behavior)
/// - No orphaned daemon processes are created
/// - Socket is not auto-created
#[tokio::test]
async fn e2e_acp_client_daemonize_never_failure() -> Result<()> {
    init();
    info!("Test: e2e_acp_client_daemonize_never_failure");

    if cfg!(windows) {
        ci_skip_tracker::skip!("Server lifecycle and Unix domain sockets not supported on Windows");
    }

    let tmpdir = short_tmpdir()?;
    let socket_path = tmpdir.path().join(format!("ne-{}.sock", short_socket_id()));

    info!(
        socket = %socket_path.display(),
        "attempting to connect to non-existent daemon"
    );

    // Verify socket doesn't exist
    assert!(!socket_path.exists(), "socket should not exist before test");

    // Attempt to start ah acp client with daemonize=never
    // Note: The current implementation may retry connecting rather than exit immediately
    let mut client = AcpClientHandle::builder()
        .endpoint(&socket_path)
        .daemonize_never()
        .spawn()
        .await
        .context("spawn ah acp client")?;

    let pid = client.pid();
    info!(pid, "ah acp client spawned");

    // Give it a moment to potentially auto-spawn a daemon (which it shouldn't do)
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    // Verify socket was NOT created (daemon was not auto-spawned)
    assert!(
        !socket_path.exists(),
        "socket should not be created with daemonize=never"
    );

    info!("verified no daemon was auto-spawned (socket doesn't exist)");

    // Verify the client process is still running (waiting/retrying)
    // This is the current implementation behavior
    match client.try_wait()? {
        Some(status) => {
            info!(
                exit_code = status.code(),
                "client exited (may be expected in future implementations)"
            );
        }
        None => {
            info!("client is still running (retrying connection as expected)");
        }
    }

    // Kill the client process explicitly
    client.kill().await?;
    info!("client killed successfully");

    // Verify socket was never created
    assert!(!socket_path.exists(), "socket should not exist after test");

    // Check for orphaned daemon processes
    // If daemonize=never worked correctly, there should be no daemon process
    // We can verify this by checking the socket was never created
    info!("verified no orphaned daemon processes (socket never existed)");

    info!("test completed successfully");

    Ok(())
}
