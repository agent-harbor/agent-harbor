// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A follower's resize reaches the agent's PTY (specs/WebUI-Terminal-Size.md,
//! TSIZE-AREQ5: the server sets the PTY to the effective grid of the active
//! viewers, and the agent sees it through `SIGWINCH`).
//!
//! The recorder used to log "PTY resize requested but not yet implemented" for
//! a locally spawned session and drop the size, so the WebUI's minimum-of-
//! viewers rule never reached the agent; the two-page browser test
//! (`webui/e2e-tests/webui-term/test_webui_terminal_sizes_to_the_smallest_active_viewer.spec.ts`)
//! found it. A remote session forwards the resize instead
//! (`tests/pty_source_remote.rs`).
//!
//! No mocks: a real shell on a real PTY under the real passthrough recorder,
//! a real follower on the real session socket. The shell traps `SIGWINCH` and
//! prints the size `stty` reads from its own terminal, which is the ground
//! truth of what the PTY was set to.

#![cfg(unix)]

use ah_passthrough_protocol::FollowerToServer;
use ah_recorder::passthrough_recorder::{PassthroughRecorder, PassthroughRecorderConfig};
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tokio::time::timeout;

#[tokio::test(flavor = "current_thread")]
async fn a_follower_resize_reaches_the_spawned_pty() {
    let dir = tempfile::tempdir().unwrap();
    let ahr_path = dir.path().join("recording.ahr");
    let socket = dir.path().join("session.sock");
    let trapped = dir.path().join("trapped");
    let config = PassthroughRecorderConfig {
        command: "/bin/sh".to_string(),
        // Announce readiness, then wait for one SIGWINCH and print the size.
        args: vec![
            "-c".into(),
            format!(
                "trap 'echo SIZE=$(stty size); exit 0' WINCH; : > '{}'; \
                 i=0; while [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done; echo NO-WINCH",
                trapped.display()
            ),
        ],
        pty_cols: 80,
        pty_rows: 24,
        out_file: Some(ahr_path.clone()),
        session_socket_path: Some(socket.clone()),
        session_socket_grace_period_ms: 0,
        ..Default::default()
    };

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let mut recorder = PassthroughRecorder::start(config).await.unwrap();
            let follower = tokio::task::spawn_local(async move {
                // The socket appears once the recorder serves followers.
                let stream = loop {
                    if let Ok(stream) = tokio::net::UnixStream::connect(&socket).await {
                        break stream;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                };
                // The shell creates `trapped` once its trap is installed; a
                // SIGWINCH before that would be ignored and lost.
                while !trapped.exists() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                let (_read, mut write) = tokio::io::split(stream);
                FollowerToServer::Resize {
                    cols: 132,
                    rows: 50,
                }
                .write_to(&mut write)
                .await
                .expect("send resize");
                write.flush().await.expect("flush");
                // Hold the connection until the shell has answered.
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
            timeout(Duration::from_secs(60), recorder.run())
                .await
                .expect("recorder timed out")
                .expect("recorder failed");
            follower.abort();
        })
        .await;

    let mut reader = ah_recorder::AhrReader::new(&ahr_path).expect("open ahr");
    let output: Vec<u8> = reader
        .read_all_events()
        .expect("read events")
        .into_iter()
        .filter_map(|event| match event {
            ah_recorder::AhrEvent::Data { data, .. } => Some(data),
            _ => None,
        })
        .flatten()
        .collect();
    let output = String::from_utf8_lossy(&output);
    assert!(
        output.contains("SIZE=50 132"),
        "the shell saw the follower's size on its PTY: {output:?}"
    );
    assert!(
        !output.contains("NO-WINCH"),
        "the agent got SIGWINCH: {output:?}"
    );
}
