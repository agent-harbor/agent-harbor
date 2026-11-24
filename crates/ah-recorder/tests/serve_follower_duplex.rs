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
        bg.push(
            ServerToFollower::PtyData(b"backlog-line\n".to_vec()).to_length_prefixed_bytes(),
            b"backlog-line\n".len(),
        );
        bg.push(
            ServerToFollower::Resize {
                cols: 100,
                rows: 30,
            }
            .to_length_prefixed_bytes(),
            0,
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

    // 0. Session-Sharing M14: the recorder advertises the backlog floor FIRST,
    //    before any replayed backlog frame. Nothing was evicted here, so it is 0.
    let frame = timeout(
        Duration::from_secs(2),
        ServerToFollower::read_from(&mut client_side),
    )
    .await
    .expect("backlog floor timeout")
    .expect("backlog floor read");
    assert_eq!(
        frame,
        ServerToFollower::BacklogFloor {
            recording_byte_offset: 0
        }
    );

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

/// Regression test for a snapshot-vs-subscribe race in `serve_follower`.
///
/// The pre-fix sequence inside `serve_follower_inner` was:
///   1. lock backlog → snapshot → release lock
///   2. write all backlog frames to the follower stream
///   3. subscribe to `tx`
///
/// Producers (`broadcast_data` and friends) did the symmetric thing:
///   a. lock backlog → push frame → release lock
///   b. tx.send(frame)
///
/// A frame whose push (a) happened *after* the follower's snapshot (1) but
/// whose `tx.send` (b) completed *before* the follower's subscribe (3) was
/// silently lost — it was added to the backlog after we already snapshotted,
/// and the broadcast send returned `Err(no_receivers)` (the only receiver
/// was created only at step 3). Under load this exact ordering is what
/// makes `ah-cli::daemon_hot_upgrade_m3` lose the early `:pre` line of a
/// runner's PTY output to late-joining followers.
///
/// This test forces that ordering deterministically by:
///   * Pre-seeding the backlog with a frame much larger than the duplex
///     buffer, so step 2 blocks on back-pressure for a measurable window.
///   * While step 2 is blocked, broadcasting a small "race-frame" using
///     the exact lock-around-push-and-send invariant that the production
///     `broadcast_data` now uses after the fix.
///   * Asserting the race-frame is observed on the follower stream.
///
/// Before the fix, the race-frame is missed (write loop is still working
/// through the pre-seeded frame, so subscribe has not run yet); after the
/// fix, `serve_follower_inner` subscribes under the same backlog lock as
/// the snapshot, so any send that happens after the snapshot is guaranteed
/// to land in the subscription.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_follower_delivers_frames_broadcast_during_backlog_replay() {
    let (tx, _rx_seed) = broadcast::channel::<Vec<u8>>(64);
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(64, 4 * 1024 * 1024)));
    let (inject_tx, _inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();

    // Pre-seed the backlog with a frame large enough to back-pressure the
    // duplex (small max_buf_size below), so the follower's backlog-replay
    // write yields the runtime and gives the racing broadcast a window in
    // which to run.
    let big = vec![b'A'; 256 * 1024];
    let big_len = big.len();
    {
        let mut bg = backlog.lock().expect("lock backlog");
        bg.push(
            ServerToFollower::PtyData(big).to_length_prefixed_bytes(),
            big_len,
        );
    }

    let hub = Arc::new(SessionHub {
        tx: tx.clone(),
        backlog: backlog.clone(),
        inject_tx,
        resize_tx,
        send_timeout_ms: 5_000,
    });

    // Tiny duplex buffer guarantees that writing the pre-seeded 256 KiB
    // frame in step 2 blocks repeatedly until the client side drains.
    let (server_side, mut client_side) = duplex(4 * 1024);
    let server_task = tokio::spawn(serve_follower(server_side, hub.clone()));

    // Yield so `serve_follower` makes progress past its lock acquisition
    // (snapshot + subscribe in the fixed code; snapshot alone in the buggy
    // code) and enters the backlog-write loop, where back-pressure will
    // hold it until the client drains.
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Broadcast a race-frame using the same atomicity contract as
    // `broadcast_data`: hold the backlog lock across both `push` and
    // `tx.send` so the fix's lock coupling is exercised.
    let race_payload = b"race-frame-marker\n".to_vec();
    let race_framed = ServerToFollower::PtyData(race_payload.clone()).to_length_prefixed_bytes();
    {
        let mut bg = backlog.lock().expect("lock backlog for broadcast");
        bg.push(race_framed.clone(), race_payload.len());
        let _ = tx.send(race_framed);
    }

    // Drain the client side until we see the race-frame or hit a deadline.
    let saw_race_frame = timeout(Duration::from_secs(10), async {
        loop {
            match ServerToFollower::read_from(&mut client_side).await {
                Ok(ServerToFollower::PtyData(data)) => {
                    if data == race_payload {
                        return true;
                    }
                    // Otherwise it's part of the pre-seeded big frame —
                    // keep draining to relieve back-pressure.
                }
                Ok(_) => {
                    // Other frame kinds (resize, exit, pong) — ignore.
                }
                Err(_) => return false,
            }
        }
    })
    .await
    .unwrap_or(false);

    assert!(
        saw_race_frame,
        "serve_follower dropped a frame broadcast during backlog replay; \
         this is the snapshot-vs-subscribe race fixed by holding the backlog \
         lock across subscribe+snapshot on the follower and push+send on the \
         broadcaster",
    );

    drop(client_side);
    let _ = timeout(Duration::from_secs(2), server_task).await;
}

/// A command-only client's acknowledgement request is answered by the
/// passthrough recorder too: applied for the input it takes, not applied (with
/// the reason) for a stop, which a passthrough recording does not take over
/// its session socket. The production client
/// ([`ah_core::session_control::send_acknowledged`]) drives the real
/// `serve_follower` over the same in-memory transport as above.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serve_follower_acknowledges_command_only_clients() {
    use ah_core::session_control::{SessionControlOutcome, send_acknowledged};
    use ah_core::task_manager_wire::TaskManagerMessage;

    let (tx, _rx_seed) = broadcast::channel::<Vec<u8>>(64);
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(64, 64 * 1024)));
    {
        let mut bg = backlog.lock().expect("lock backlog");
        bg.push(
            ServerToFollower::PtyData(b"backlog-line\n".to_vec()).to_length_prefixed_bytes(),
            b"backlog-line\n".len(),
        );
    }
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    let hub = Arc::new(SessionHub {
        tx: tx.clone(),
        backlog: backlog.clone(),
        inject_tx,
        resize_tx,
        send_timeout_ms: 1000,
    });

    let (server_side, mut client) = duplex(64 * 1024);
    let server_task = tokio::spawn(serve_follower(server_side, hub.clone()));
    let outcome = send_acknowledged(
        &mut client,
        &[TaskManagerMessage::InjectInput(b"typed".to_vec())],
        Duration::from_secs(5),
    )
    .await
    .expect("send input");
    assert_eq!(outcome, SessionControlOutcome::Applied);
    assert_eq!(inject_rx.try_recv().ok(), Some(b"typed".to_vec()));
    drop(client);
    let _ = timeout(Duration::from_secs(2), server_task).await;

    let (server_side, mut client) = duplex(64 * 1024);
    let server_task = tokio::spawn(serve_follower(server_side, hub.clone()));
    let outcome = send_acknowledged(
        &mut client,
        &[TaskManagerMessage::Signal(15)],
        Duration::from_secs(5),
    )
    .await
    .expect("send stop");
    assert!(
        matches!(outcome, SessionControlOutcome::NotApplied(ref reason) if reason.contains("no signals")),
        "a stop to a passthrough recording was acknowledged as {outcome:?}"
    );
    drop(client);
    let _ = timeout(Duration::from_secs(2), server_task).await;
}
