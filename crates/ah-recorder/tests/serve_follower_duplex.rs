// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! N5d in-memory transport test for `serve_follower`.
//!
//! Drives the recorder-side session-socket protocol (M13e1's
//! [`ah_recorder::passthrough_recorder::serve_follower`]) against a
//! `tokio::io::duplex` pair. No Unix domain socket, no PTY — just the typed
//! protocol over an in-memory byte stream. This is the foundation that
//! M13e2's QUIC tunnel will ride on, so exercising the protocol with no
//! socket at all is the load-bearing assertion that the transport surface
//! is truly the smallest necessary.

use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_recorder::passthrough_recorder::{SessionBacklog, SessionHub, serve_follower};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::duplex;
use tokio::sync::{broadcast, mpsc};
use tokio::time::timeout;

/// End-to-end protocol smoke over an in-memory transport:
///
/// 1. Pre-seed the backlog with a `PtyData` frame and a `Resize` frame so
///    the late-joining follower exercises backlog replay.
/// 2. Spawn `serve_follower` on one half of a duplex pair.
/// 3. From the other half, decode the backlog frames in order.
/// 4. Broadcast a live `PtyData` frame; assert the follower sees it.
/// 5. Send a `FollowerToServer::Keystrokes` frame from the follower side;
///    assert it surfaces on the recorder's `inject_rx`.
/// 6. Send a `FollowerToServer::Resize`; assert it surfaces on `resize_rx`
///    and is rebroadcast onto the live channel (so peers see geometry
///    changes).
/// 7. Send a `FollowerToServer::Ping`; assert `serve_follower` replies with
///    the matching `ServerToFollower::Pong`.
/// 8. Broadcast a terminal `ExitCode`; assert the follower decodes it as
///    `ServerToFollower::ExitCode`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_follower_full_session_over_duplex() {
    let (tx, _rx_seed) = broadcast::channel::<Vec<u8>>(64);
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(64, 64 * 1024)));
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, mut resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

    // Pre-seed backlog with two frames in arrival order. Backlog stores
    // already-length-prefixed bytes (the same encoding `serve_follower`
    // emits on the wire), so we frame them with the typed encoder.
    {
        let mut bg = backlog.lock().expect("lock backlog");
        bg.push(ServerToFollower::PtyData(b"backlog-line\n".to_vec()).to_length_prefixed_bytes());
        bg.push(
            ServerToFollower::Resize {
                cols: 100,
                rows: 30,
            }
            .to_length_prefixed_bytes(),
        );
    }

    let hub = Arc::new(SessionHub {
        tx: tx.clone(),
        backlog: backlog.clone(),
        inject_tx,
        resize_tx,
        send_timeout_ms: 1000,
    });

    let (server_side, mut client_side) = duplex(64 * 1024);

    // Hand the server-side duplex half to `serve_follower`. The client
    // side stays in this task and drives both reads (server→follower) and
    // writes (follower→server).
    let server_task = tokio::spawn(serve_follower(server_side, hub.clone()));

    // 1. Backlog replay arrives in order.
    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("backlog frame 1 timeout")
    .expect("backlog frame 1 read");
    assert_eq!(frame, ServerToFollower::PtyData(b"backlog-line\n".to_vec()));

    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("backlog frame 2 timeout")
    .expect("backlog frame 2 read");
    assert_eq!(
        frame,
        ServerToFollower::Resize {
            cols: 100,
            rows: 30
        }
    );

    // 2. Live broadcast of a PtyData frame is delivered to the follower.
    let live_frame = ServerToFollower::PtyData(b"live!\n".to_vec()).to_length_prefixed_bytes();
    tx.send(live_frame).expect("broadcast live frame");

    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("live frame timeout")
    .expect("live frame read");
    assert_eq!(frame, ServerToFollower::PtyData(b"live!\n".to_vec()));

    // 3. Follower → server: keystrokes surface on inject_rx.
    FollowerToServer::Keystrokes(b"hello\n".to_vec())
        .write_to(&mut client_side)
        .await
        .expect("write keystrokes");

    let injected = timeout(Duration::from_secs(2), inject_rx.recv())
        .await
        .expect("inject_rx timeout")
        .expect("inject channel closed");
    assert_eq!(injected, b"hello\n");

    // 4. Follower → server: resize surfaces on resize_rx AND is rebroadcast
    //    onto the live channel for peer followers (and into the backlog).
    FollowerToServer::Resize {
        cols: 132,
        rows: 50,
    }
    .write_to(&mut client_side)
    .await
    .expect("write resize");

    let resize = timeout(Duration::from_secs(2), resize_rx.recv())
        .await
        .expect("resize_rx timeout")
        .expect("resize channel closed");
    assert_eq!(resize, (132, 50));

    // The follower itself receives the rebroadcast resize too, since it's
    // subscribed to the broadcast channel. Read it off the duplex.
    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("rebroadcast resize timeout")
    .expect("rebroadcast resize read");
    assert_eq!(
        frame,
        ServerToFollower::Resize {
            cols: 132,
            rows: 50
        }
    );

    // 5. Follower → server: latency ping receives a matching direct pong.
    FollowerToServer::Ping(12345)
        .write_to(&mut client_side)
        .await
        .expect("write ping");

    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("pong timeout")
    .expect("pong read");
    assert_eq!(frame, ServerToFollower::Pong(12345));

    // 6. Server → follower: exit code is delivered as a typed terminal frame.
    let exit_frame = ServerToFollower::ExitCode(0).to_length_prefixed_bytes();
    tx.send(exit_frame).expect("broadcast exit");

    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("exit frame timeout")
    .expect("exit frame read");
    assert_eq!(frame, ServerToFollower::ExitCode(0));

    // Cleanly shut down the duplex so the reader task in serve_follower
    // sees EOF and returns.
    drop(client_side);

    // serve_follower returns Unit when the read loop exits. Allow generous
    // slack since the writer task may still be alive draining the broadcast.
    let _ = timeout(Duration::from_secs(5), server_task).await;
}
