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

use ah_cli::predictive_echo::{PREDICTED_STYLE_PREFIX, STYLE_RESET};
use ah_cli::show_execution::{
    FollowerOptions, FollowerStdio, PredictionMode, PredictionTransport, run_follower,
    run_follower_with_options,
};
use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_recorder::passthrough_recorder::{SessionBacklog, SessionHub, serve_follower};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::sync::{broadcast, mpsc, oneshot};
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
        bg.push(
            ServerToFollower::PtyData(b"backlog-bytes\n".to_vec()).to_length_prefixed_bytes(),
            b"backlog-bytes\n".len(),
        );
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
        std::str::from_utf8(&buf[..n]).unwrap_or("").contains("backlog-bytes"),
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
    test_drives_stdin.write_all(b"typed-input\n").await.expect("write stdin");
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

/// M13f N6f: with a high measured tunnel RTT, auto prediction renders a
/// printable keystroke locally before the server echo is released, then
/// reconciles that prediction when the delayed echo arrives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn predictive_echo_renders_before_delayed_server_echo_and_reconciles() {
    let (mut server_stream, client_stream) = duplex(64 * 1024);
    let (mut test_drives_stdin, client_stdin) = duplex(8192);
    let (client_stdout, mut test_reads_stdout) = duplex(64 * 1024);

    let (rtt_probe_done_tx, rtt_probe_done_rx) = oneshot::channel::<()>();
    let (server_saw_input_tx, server_saw_input_rx) = oneshot::channel::<()>();
    let (release_echo_tx, release_echo_rx) = oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        let mut rtt_probe_done_tx = Some(rtt_probe_done_tx);
        let mut server_saw_input_tx = Some(server_saw_input_tx);
        let mut release_echo_rx = Some(release_echo_rx);

        loop {
            match FollowerToServer::read_from(&mut server_stream).await {
                // The viewer's screen-backlog request is for the recorder; this
                // fake server has no backlog to choose between.
                Ok(FollowerToServer::RequestScreenBacklog) => {}
                Ok(FollowerToServer::Ping(id)) => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    ServerToFollower::Pong(id)
                        .write_to(&mut server_stream)
                        .await
                        .expect("write pong");
                    if let Some(tx) = rtt_probe_done_tx.take() {
                        let _ = tx.send(());
                    }
                }
                Ok(FollowerToServer::Keystrokes(bytes)) => {
                    if let Some(tx) = server_saw_input_tx.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release_echo_rx.take() {
                        let _ = rx.await;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    ServerToFollower::PtyData(bytes)
                        .write_to(&mut server_stream)
                        .await
                        .expect("write delayed echo");
                    ServerToFollower::ExitCode(0)
                        .write_to(&mut server_stream)
                        .await
                        .expect("write exit");
                    break;
                }
                Ok(FollowerToServer::Resize { .. } | FollowerToServer::Other(_)) => {}
                Err(_) => break,
            }
        }
    });

    let follower_task = tokio::spawn(async move {
        let stdio = FollowerStdio {
            stdin: client_stdin,
            stdout: client_stdout,
        };
        run_follower_with_options(
            client_stream,
            stdio,
            FollowerOptions {
                prediction_mode: PredictionMode::Auto,
                prediction_transport: PredictionTransport::RemoteViaDaemon,
                prediction_threshold: Duration::from_millis(15),
                prediction_rtt_timeout: Duration::from_secs(1),
                backlog_floor_tx: None,
                exit_status_tx: None,
                control_rx: None,
                resize_sink: None,
                request_screen_backlog: false,
                ..FollowerOptions::default()
            },
        )
        .await
    });

    timeout(Duration::from_secs(2), rtt_probe_done_rx)
        .await
        .expect("RTT probe did not complete")
        .expect("RTT probe sender dropped");

    test_drives_stdin.write_all(b"x").await.expect("write local stdin");
    test_drives_stdin.flush().await.expect("flush local stdin");

    let mut predicted = Vec::new();
    predicted.extend_from_slice(PREDICTED_STYLE_PREFIX);
    predicted.push(b'x');
    predicted.extend_from_slice(STYLE_RESET);
    let local_echo = read_until_contains_bytes(
        &mut test_reads_stdout,
        &predicted,
        Duration::from_millis(50),
    )
    .await;
    assert!(
        local_echo.windows(predicted.len()).any(|w| w == predicted),
        "expected predicted byte before server echo, got {:?}",
        String::from_utf8_lossy(&local_echo)
    );

    timeout(Duration::from_secs(1), server_saw_input_rx)
        .await
        .expect("server did not receive keystroke")
        .expect("server input sender dropped");
    release_echo_tx.send(()).expect("release delayed echo");

    let promotion =
        read_until_contains_bytes(&mut test_reads_stdout, b"\x08x", Duration::from_secs(2)).await;
    assert!(
        promotion.windows(2).any(|w| w == b"\x08x"),
        "expected promotion bytes after delayed server echo, got {:?}",
        String::from_utf8_lossy(&promotion)
    );

    let mut full_stdout = local_echo;
    full_stdout.extend_from_slice(&promotion);

    let follower_result = timeout(Duration::from_secs(5), follower_task)
        .await
        .expect("follower did not exit")
        .expect("follower task panicked");
    follower_result.expect("follower failed");

    let mut tail = Vec::new();
    timeout(
        Duration::from_secs(1),
        test_reads_stdout.read_to_end(&mut tail),
    )
    .await
    .expect("stdout did not close")
    .expect("read stdout tail");
    full_stdout.extend_from_slice(&tail);

    let final_render = render_terminal_text(&full_stdout);
    assert_eq!(
        final_render,
        "x",
        "final rendered stdout must contain one confirmed echo without duplicate predicted/server \
         characters; raw stdout was {:?}",
        String::from_utf8_lossy(&full_stdout)
    );

    timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server did not exit")
        .expect("server task panicked");
}

async fn read_until_contains_bytes(
    reader: &mut tokio::io::DuplexStream,
    needle: &[u8],
    deadline: Duration,
) -> Vec<u8> {
    let stop_at = tokio::time::Instant::now() + deadline;
    let mut acc = Vec::new();
    while tokio::time::Instant::now() < stop_at {
        let mut buf = vec![0u8; 128];
        let remaining = stop_at.saturating_duration_since(tokio::time::Instant::now());
        match timeout(remaining, reader.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                acc.extend_from_slice(&buf[..n]);
                if acc.windows(needle.len()).any(|w| w == needle) {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    acc
}

fn render_terminal_text(bytes: &[u8]) -> String {
    let mut cells = Vec::new();
    let mut cursor = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        match bytes[index] {
            b'\x1b' => {
                index = skip_escape_sequence(bytes, index);
            }
            b'\x08' => {
                cursor = cursor.saturating_sub(1);
                index += 1;
            }
            b'\r' => {
                cursor = 0;
                index += 1;
            }
            b'\n' => {
                if cursor == cells.len() {
                    cells.push(b'\n');
                } else if cursor < cells.len() {
                    cells[cursor] = b'\n';
                }
                cursor += 1;
                index += 1;
            }
            byte if byte >= b' ' => {
                if cursor == cells.len() {
                    cells.push(byte);
                } else if cursor < cells.len() {
                    cells[cursor] = byte;
                }
                cursor += 1;
                index += 1;
            }
            _ => {
                index += 1;
            }
        }
    }

    String::from_utf8(cells).expect("test output is ASCII")
}

fn skip_escape_sequence(bytes: &[u8], start: usize) -> usize {
    if bytes.get(start + 1) == Some(&b'[') {
        let mut index = start + 2;
        while index < bytes.len() {
            if (0x40..=0x7e).contains(&bytes[index]) {
                return index + 1;
            }
            index += 1;
        }
        return bytes.len();
    }

    (start + 1).min(bytes.len())
}
