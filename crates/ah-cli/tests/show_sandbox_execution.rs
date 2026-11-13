// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_process_output::ReliableOutput;
use std::process::Command;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::task;

/// Tests show-sandbox-execution replays backlog and exits on socket close.
#[tokio::test]
async fn show_execution_replays_backlog_and_exits_on_close() {
    let dir = TempDir::new().expect("tmpdir");
    let socket_path = dir.path().join("session.sock");

    let listener = UnixListener::bind(&socket_path).expect("bind session socket");

    // Serve one follower connection: send backlog (PTY + CommandChunk) then close.
    let server = task::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let frames = vec![
            TaskManagerMessage::PtyData(b"HELLO".to_vec()),
            TaskManagerMessage::CommandChunk(ah_core::task_manager_wire::CommandChunkPayload {
                execution_id: b"exec-1".to_vec(),
                stream: 0,
                data: b" WORLD".to_vec(),
            }),
        ];
        for msg in frames {
            if msg.write_to(&mut stream).await.is_err() {
                break;
            }
        }
    });

    let socket_clone = socket_path.clone();
    let output = tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
        cmd.arg("show-sandbox-execution")
            .arg("echo test")
            .arg("--session-socket")
            .arg(&socket_clone)
            .arg("--id")
            .arg("exec-1")
            .arg("--session")
            .arg("sess-1");
        cmd.reliable_output()
    })
    .await
    .expect("spawn blocking join")
    .expect("run show-sandbox-execution");

    server.await.expect("server task");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("HELLO WORLD"),
        "stdout should replay backlog"
    );
}
