// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! N5d: in-memory transport test that drives both ends of the M13e1
//! protocol — `ah-recorder::passthrough_recorder::serve_follower` (server
//! side) and `ah-cli::show_execution::run_follower` (client side) — over a
//! `tokio::io::duplex` pair, with no Unix domain socket and no PTY
//! involved.
//!
//! This is the load-bearing assertion that the M13e1 protocol/transport
//! split is real: if both sides can drive a session over a pure in-memory
//! transport, then plugging in M13e2's QUIC tunnel is trivial.

use ah_cli::show_execution::{FollowerStdio, run_follower};
use ah_passthrough_protocol::ServerToFollower;
use ah_recorder::passthrough_recorder::{SessionBacklog, SessionHub, serve_follower};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, duplex};
use tokio::sync::{broadcast, mpsc};
use tokio::time::timeout;

/// End-to-end smoke: server + client both driven over `duplex`. The test
/// exercises:
///
/// - Backlog replay reaches the client's stdout.
/// - Live PTY output reaches the client's stdout.
/// - Client stdin is forwarded to the server's `inject_rx`.
/// - A terminal `ExitCode` cleanly tears the client down.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_session_over_duplex() {
    // Server-side state
    let (broadcast_tx, _seed) = broadcast::channel::<Vec<u8>>(64);
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(64, 64 * 1024)));
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

    // Pre-seed backlog so a late-joining client sees prior output.
    {
        let mut bg = backlog.lock().expect("lock");
        bg.push(ServerToFollower::PtyData(b"backlog-bytes\n".to_vec()).to_length_prefixed_bytes());
    }

    let hub = Arc::new(SessionHub {
        tx: broadcast_tx.clone(),
        backlog,
        inject_tx,
        resize_tx,
        send_timeout_ms: 1000,
    });

    // Two duplex pairs: one is the protocol stream between server and
    // client; the other two are the client's "stdio" — we drive them from
    // the test so we can write keystrokes to the client and read back what
    // the client thinks is its stdout.
    let (server_stream, client_stream) = duplex(64 * 1024);
    let (mut test_drives_stdin, client_stdin) = duplex(8192);
    let (client_stdout, mut test_reads_stdout) = duplex(64 * 1024);

    // Server side
    let server_task = tokio::spawn(serve_follower(server_stream, hub));

    // Client side
    let client_task = tokio::spawn(async move {
        let stdio = FollowerStdio {
            stdin: client_stdin,
            stdout: client_stdout,
        };
        run_follower(client_stream, stdio).await
    });

    // The client should write the backlog frame's PTY data to its stdout.
    let mut buf = vec![0u8; 64];
    let n = timeout(Duration::from_secs(2), test_reads_stdout.read(&mut buf))
        .await
        .expect("backlog stdout read timeout")
        .expect("backlog stdout read");
    assert!(
        std::str::from_utf8(&buf[..n])
            .unwrap_or("")
            .contains("backlog-bytes"),
        "expected backlog bytes in client stdout, got {:?}",
        &buf[..n]
    );

    // Broadcast a live PTY frame and confirm the client writes it to stdout.
    broadcast_tx
        .send(ServerToFollower::PtyData(b"live-bytes\n".to_vec()).to_length_prefixed_bytes())
        .expect("broadcast live");

    let mut acc = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let mut buf = vec![0u8; 64];
        match timeout(Duration::from_millis(500), test_reads_stdout.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                acc.push_str(&String::from_utf8_lossy(&buf[..n]));
                if acc.contains("live-bytes") {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(
        acc.contains("live-bytes"),
        "expected live bytes in client stdout, got {:?}",
        acc
    );

    // Write keystrokes to the client's stdin; assert they arrive on the
    // server's inject_rx as the original bytes.
    use tokio::io::AsyncWriteExt;
    test_drives_stdin
        .write_all(b"typed-input\n")
        .await
        .expect("write stdin");
    test_drives_stdin.flush().await.expect("flush stdin");

    let injected = timeout(Duration::from_secs(2), inject_rx.recv())
        .await
        .expect("inject_rx timeout")
        .expect("inject channel closed");
    assert_eq!(injected, b"typed-input\n");

    // Send a terminal ExitCode frame; the client's reader task should
    // observe it and exit, which causes `run_follower` to return.
    broadcast_tx
        .send(ServerToFollower::ExitCode(0).to_length_prefixed_bytes())
        .expect("broadcast exit");

    let _ = timeout(Duration::from_secs(5), client_task)
        .await
        .expect("client_task did not finish in time");

    // Tear down server task by closing the protocol stream.
    drop(test_drives_stdin);
    drop(test_reads_stdout);
    let _ = timeout(Duration::from_secs(5), server_task).await;
}
