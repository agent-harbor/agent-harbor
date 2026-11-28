// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a viewer is sent before its first paint, when it asked for the
//! screen snapshot (`specs/Live-Upgrades-M3-Snapshot-Attach-Design.md`).
//!
//! TMUX-AREQ2 says the viewer shows the session's terminal within a second
//! of the click, "however long the recording is". The viewer's first frame is
//! `RequestScreenBacklog`, and `serve_follower` answers it by swapping the
//! writer onto a screen snapshot -- three frames, O(screen) -- so the budget
//! does not grow with the recording. These tests pin that guarantee where it
//! is transport-agnostic, against a 1700-frame recording, because the e2e
//! cell that measures the requirement (`ah-cli`'s `recorder_daemon_channel`,
//! `tmux_areq2_view_first_content_under_1s_private_tmux`) is
//! `#![cfg(target_os = "linux")]` and cannot run on a darwin host at all.
//!
//! WHY THESE EXIST, AND WHAT THEY RULED OUT
//! ----------------------------------------
//! The areq2 cell measures first paint TWICE -- a warm view it discards, then
//! the measured one -- and reading both from the daemon log it leaves in its
//! CI artifact shows the first attach painted in 0.075 s (draw 26, run
//! 45179440057) and 0.472 s (draw 29, run 45350154389), and the second, on
//! the same host in the same second against the same finished recording,
//! taking 3.839 s and 12.293 s: 51x and 26x. Contention does not explain it
//! -- `.config/nextest.toml` reserves the suite's scheduler for that cell --
//! so the suspicion fell here, on the replay the swap has to pre-empt.
//!
//! The suspicion was right, and these tests are what established it: 19 of
//! 40 followers whose first frame was the screen request were started from
//! the recording instead -- 47%, a coin flip, in-process on an idle host --
//! and 9 of 20 at a slow drain rate. `serve_follower` now waits for the
//! reader's first turn before replaying anything (`50038c5840`), and these
//! read 0 of 40 and 0 of 20.
//!
//! CAREFUL, FOR WHOEVER READS THIS NEXT
//! ------------------------------------
//! An earlier revision of this comment said the opposite -- "that suspicion
//! is WRONG" -- on the strength of ONE sample from the first version of this
//! test, which saw the screen start twice and the replay start on its next
//! run from the same binary on the same host. A 50/50 process cannot be read
//! off two samples, which is why everything here attaches forty times.
//!
//! Fixing `serve_follower` did not fix the e2e cell, and the reason is worth
//! knowing before suspecting this file again: there are TWO implementations
//! of this replay loop. `ah-tui/src/record.rs`'s session socket -- the one
//! `ah session view --server` actually reaches, and the one whose log lines
//! the areq2 artifact carries -- had the identical `try_recv` race, and only
//! this copy was fixed. Draw 31 then measured the cell at 5.824524404 s
//! against its 1 s bound with this fix already in the branch. The guarantee
//! is pinned on that side by `ah-tui`'s `session_socket_tests::\
//! every_viewer_that_asks_the_session_socket_for_the_screen_is_started_from_it`.
//! Keep the two loops' waits in step; they share `FIRST_FRAME_GRACE` so that
//! at least the number cannot drift.

use ah_passthrough_protocol::{FollowerToServer, ServerToFollower};
use ah_recorder::passthrough_recorder::{SessionBacklog, SessionHub, serve_follower};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::duplex;
use tokio::sync::{broadcast, mpsc};
use tokio::time::timeout;

/// The nonce the follower's ping carries, so its pong is unmistakable.
const PING_NONCE: u64 = 0x4152_4551;

/// The recording these tests attach to, in frames.
const FRAMES: usize = 1700;

/// One frame of a long recording: a full-width screen of agent output, the
/// shape `ah-cli`'s areq2 fixture writes 1700 times.
fn recording_frame(index: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(2400);
    for row in 1..=40u16 {
        bytes.extend_from_slice(
            format!("\x1b[{row};1H\x1b[2K| frame {index:06} row {row:02} working on the task")
                .as_bytes(),
        );
    }
    bytes
}

/// A hub whose backlog holds `FRAMES` frames of recording and then a
/// `Resize` -- the order a session's backlog has after one viewer has
/// already attached and resized the agent's terminal, which is the state the
/// areq2 cell's own warm view leaves behind for the measured one.
///
/// Returns the hub and the recording's raw byte count, which is also the
/// offset the screen model stands at (see [`first_floor_offset`]).
fn hub_with_recording() -> (Arc<SessionHub>, u64) {
    let (tx, _seed) = broadcast::channel::<Vec<u8>>(1024);
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(
        FRAMES + 16,
        256 * 1024 * 1024,
    )));
    let (inject_tx, _inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    let mut raw_total = 0u64;
    {
        let mut bg = backlog.lock().expect("lock backlog");
        for index in 0..FRAMES {
            let data = recording_frame(index);
            raw_total += data.len() as u64;
            bg.record_output(&data);
            bg.push(
                ServerToFollower::PtyData(data.clone()).to_length_prefixed_bytes(),
                data.len(),
            );
        }
        bg.record_resize(120, 40);
        bg.push(
            ServerToFollower::Resize {
                cols: 120,
                rows: 40,
            }
            .to_length_prefixed_bytes(),
            0,
        );
    }
    (
        Arc::new(SessionHub {
            tx,
            backlog,
            inject_tx,
            resize_tx,
            send_timeout_ms: 5_000,
        }),
        raw_total,
    )
}

/// What a follower was sent, up to the stream going quiet.
#[derive(Debug)]
struct WhatArrived {
    /// `PtyData` frames seen, and their bytes. On the screen path this is
    /// one repaint; on the replay path it is the recording.
    data_frames: usize,
    data_bytes: usize,
    /// The `recording_byte_offset` of the FIRST `BacklogFloor` on the wire,
    /// which says without ambiguity which start this follower was given:
    /// `subscribe_retained` advertises the backlog's earliest retained byte
    /// (0 here, nothing was evicted), `subscribe_screen` the offset the
    /// screen model stands at (every byte of the recording).
    ///
    /// Counting floors cannot tell them apart. A swap that pre-empts the
    /// whole replay suppresses the replay's own floor, so the wire carries
    /// ONE floor -- which an earlier version of this test read as "the
    /// snapshot never came" when it was in fact the snapshot arriving first.
    first_floor_offset: Option<u64>,
    /// Whether a `Pong` came back. The follower pings right after its screen
    /// request, so this says whether the recorder's reader ran at all while
    /// its writer had frames to send.
    pong: bool,
}

/// Drive one follower: ask for the screen, ping, then read until the stream
/// goes quiet. `read_delay` slows the reader, which is what keeps a
/// transport full; `None` drains as fast as the transport allows, which is
/// the production shape -- the daemon between viewer and recorder consumes
/// eagerly.
async fn attach(hub: Arc<SessionHub>, read_delay: Option<Duration>) -> WhatArrived {
    let (server_side, mut client_side) = duplex(64 * 1024);
    let _server = tokio::spawn(serve_follower(server_side, hub));

    FollowerToServer::RequestScreenBacklog
        .write_to(&mut client_side)
        .await
        .expect("ask for the screen snapshot");
    FollowerToServer::Ping(PING_NONCE)
        .write_to(&mut client_side)
        .await
        .expect("ping");

    let mut seen = WhatArrived {
        data_frames: 0,
        data_bytes: 0,
        first_floor_offset: None,
        pong: false,
    };
    loop {
        if let Some(delay) = read_delay {
            tokio::time::sleep(delay).await;
        }
        let Ok(frame) = timeout(
            Duration::from_secs(5),
            ServerToFollower::read_from(&mut client_side),
        )
        .await
        else {
            return seen;
        };
        match frame.expect("read a frame") {
            ServerToFollower::BacklogFloor {
                recording_byte_offset,
            } => {
                if seen.first_floor_offset.is_none() {
                    seen.first_floor_offset = Some(recording_byte_offset);
                }
            }
            ServerToFollower::PtyData(bytes) => {
                seen.data_frames += 1;
                seen.data_bytes += bytes.len();
            }
            ServerToFollower::Pong(nonce) => seen.pong = nonce == PING_NONCE,
            _ => {}
        }
    }
}

/// Attach `count` followers to one session in turn, as the areq2 cell does
/// (its warm view, then the measured one), and report which start each was
/// given. One sample settles nothing here: the first version of this test
/// saw the screen start twice and the replay start on its next run, from the
/// same binary on the same host.
async fn starts_given(count: usize, read_delay: Option<Duration>) -> (Vec<u64>, u64) {
    let (hub, raw_total) = hub_with_recording();
    let mut floors = Vec::with_capacity(count);
    for _ in 0..count {
        let seen = attach(hub.clone(), read_delay).await;
        floors.push(seen.first_floor_offset.expect("a follower was sent no backlog floor"));
    }
    (floors, raw_total)
}

/// EVERY viewer that asks for the screen must be started from the screen.
///
/// The swap is consulted with `try_recv` before each replayed frame, so
/// whether it pre-empts the replay depends on whether the recorder's reader
/// has been polled yet -- a race between two futures of one task. A follower
/// that loses it is sent the recording instead, and then cannot paint until
/// the recorded `Resize` at the backlog's tail arrives, which is behind
/// every frame of it. That is first paint growing with the recording, which
/// is the one thing TMUX-AREQ2 forbids by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_viewer_that_asks_for_the_screen_is_started_from_it() {
    const ATTACHES: usize = 40;
    let (floors, raw_total) = starts_given(ATTACHES, None).await;
    let from_recording = floors.iter().filter(|&&floor| floor != raw_total).count();
    assert_eq!(
        from_recording, 0,
        "{from_recording} of {ATTACHES} viewers that asked for the screen snapshot were \
         started from the recording instead (floor 0 is the backlog's earliest byte, \
         {raw_total} is the screen's): {floors:?}. Each of those pays for the \
         {FRAMES}-frame recording before its first paint, and cannot size its grid until \
         the `Resize` behind all of it arrives"
    );
}

/// The same, for followers whose reads leave the transport full. The drain
/// rate is the one thing that differs between the areq2 cell's two views, so
/// a guarantee that held at only one rate would be no guarantee at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_screen_start_does_not_depend_on_the_follower_s_drain_rate() {
    const ATTACHES: usize = 20;
    let (floors, raw_total) = starts_given(ATTACHES, Some(Duration::from_millis(2))).await;
    let from_recording = floors.iter().filter(|&&floor| floor != raw_total).count();
    assert_eq!(
        from_recording, 0,
        "{from_recording} of {ATTACHES} slow-reading viewers that asked for the screen \
         snapshot were started from the recording instead: {floors:?}"
    );
}
