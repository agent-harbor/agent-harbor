// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Passthrough follow-mode smoke test.
//! Simulates a recorder session socket, launches the follower CLI (`ah show-sandbox-execution`),
//! injects input from the follower, and ensures echoed output is seen by the follower. This
//! exercises the session-socket framing (PtyData + InjectInput) end-to-end.

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_ipc::IpcListener;
use anyhow::Result;
use std::process::Stdio;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

/// Verifies session-socket framing for PTY data and input injection.
#[tokio::test]
async fn passthrough_follow_mode() -> Result<()> {
    let dir = tempdir()?;
    let socket_path = dir.path().join("session.sock");

    let mut listener = IpcListener::bind(&socket_path)?;

    // Session socket server: send backlog, then echo injected input back as PTY data.
    let server = tokio::spawn(async move {
        let mut stream = listener.accept().await.expect("accept follower");

        // Send backlog READY
        TaskManagerMessage::PtyData(b"READY\n".to_vec())
            .write_to(&mut stream)
            .await
            .expect("write backlog");

        // Wait for injected input, then echo it back. Ignore other messages (e.g., resizes).
        while let Ok(msg) = TaskManagerMessage::read_from(&mut stream).await {
            if let TaskManagerMessage::InjectInput(bytes) = msg {
                let mut echoed = b"CONFIRM:".to_vec();
                echoed.extend_from_slice(&bytes);
                TaskManagerMessage::PtyData(echoed).write_to(&mut stream).await.ok();
                break;
            }
        }
    });

    // Resolve the ah binary from the workspace build directory. `ah-test-paths`
    // honors CARGO_TARGET_DIR, which the devshell relocates out of the worktree;
    // a literal `../../target/debug` join always misses there, which would make
    // the skip below unconditional and silently void this smoke test.
    let Some(ah_path) = ah_test_paths::find_executable("ah") else {
        // `just test-rust` may not build the workspace `ah` binary on all targets.
        // Skip this smoke test when the follower CLI is unavailable.
        return Ok(());
    };

    // Launch follower CLI against the fake session socket.
    let mut child = Command::new(ah_path)
        .arg("show-sandbox-execution")
        .arg("echo dummy")
        .arg("--session-socket")
        .arg(&socket_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn follower");

    // Feed confirmation + prompt text
    let mut stdin = child.stdin.take().expect("stdin");
    tokio::spawn(async move {
        let _ = stdin.write_all(b"yes\n").await;
    });

    // Collect follower stdout
    let mut stdout = child.stdout.take().expect("stdout");
    let mut buf = Vec::new();
    stdout.read_to_end(&mut buf).await?;
    let out = String::from_utf8_lossy(&buf);

    server.await.expect("server task");

    assert!(out.contains("READY"), "follower should receive backlog");
    assert!(
        out.contains("CONFIRM:yes"),
        "follower should receive echoed injected input"
    );

    Ok(())
}
