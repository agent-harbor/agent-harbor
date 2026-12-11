// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits a command-trace server holds one session's clients to
//! (SEC-640), driven over a real socket with small, configured
//! limits so each one is reached in a few frames:
//!
//! - **connections**: a connection over the per-session cap is answered
//!   "no" in the form its client fails safe on, then closed, while the
//!   connections being served are untouched; a closed connection frees its
//!   slot;
//! - **frame time**: a frame that has started must finish within the
//!   deadline, while a connection idle between frames is never timed out;
//! - **frame size**: a frame at the cap is served, one byte over it is
//!   dropped unread and unallocated, and the connection stays in step;
//! - **buffer budget**: while the session's budget is held, a long frame is
//!   dropped and its connection stays in step, short frames are still
//!   served, and the budget comes back when its holder goes.
//!
//! The defaults and their reasons are on the constants in the crate root;
//! `frame_allocation.rs` covers the default limits with the server's original
//! API.

#![cfg(unix)]

mod support;

use ah_command_trace_proto::{
    AllowlistMatchConsume, CommandStart, ExecCheckRequest, Request, Response, command_id_for_pid,
    encode_ssz,
};
use ah_command_trace_server::ServerLimits;
use std::time::Duration;
use support::{Serving, closed_within, handshake, response, send, serve};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

/// A start whose environment makes its frame about `env_bytes` long.
fn start_with_environment(env_bytes: usize) -> Request {
    Request::CommandStart(CommandStart {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/true".to_vec(),
        args: vec![b"true".to_vec()],
        env: vec![vec![b'x'; env_bytes]],
        start_time_ns: 1,
    })
}

/// Serve with the defaults changed by `adjust`.
async fn serve_with(adjust: impl FnOnce(&mut ServerLimits)) -> Serving {
    let mut limits = ServerLimits::default();
    adjust(&mut limits);
    serve(|server| server.with_limits(limits)).await
}

/// Connect and shake hands until the server takes a new connection again,
/// or fail after the step budget.
async fn served_connection(server: &Serving) -> UnixStream {
    let deadline = tokio::time::Instant::now() + support::STEP;
    loop {
        let mut stream = server.connect().await;
        if handshake(&mut stream).await.success {
            return stream;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no connection slot came free within the step budget"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// With a cap of two, a third connection is told no (a failed handshake, a
/// denied exec check, an allowlist match that does not route), each naming
/// the limit, and is then closed. The two being served carry on, and once one
/// of them closes, its slot serves a new connection.
#[tokio::test]
async fn connections_over_the_cap_are_answered_no_and_a_freed_slot_is_reused() {
    let server = serve_with(|limits| limits.max_connections = 2).await;
    let mut first = server.connect().await;
    assert!(handshake(&mut first).await.success);
    let mut second = server.connect().await;
    assert!(handshake(&mut second).await.success);

    let mut third = server.connect().await;
    let refused = handshake(&mut third).await;
    assert!(
        !refused.success,
        "a third connection was served with a cap of two"
    );
    let message =
        String::from_utf8_lossy(refused.error_message.as_deref().unwrap_or_default()).into_owned();
    assert!(
        message.contains("limit of 2 connections"),
        "the refusal does not name the limit: {message:?}"
    );
    assert!(
        closed_within(&mut third, support::STEP).await,
        "a refused connection was left open"
    );

    // The one-shot clients open with their request, not a handshake.
    let mut exec_check = server.connect().await;
    send(
        &mut exec_check,
        &Request::ExecCheck(ExecCheckRequest {
            command_id: command_id_for_pid(4242),
            pid: 4242,
            ppid: 4241,
            cwd: b"/workspace".to_vec(),
            executable: b"rm".to_vec(),
            args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"build".to_vec()],
            session_id: b"limits-test".to_vec(),
        }),
    )
    .await;
    match response(&mut exec_check).await {
        Response::ExecCheck(verdict) => {
            assert!(!verdict.allow, "an exec check over the cap was allowed");
            assert!(
                String::from_utf8_lossy(&verdict.reason).contains("limit of 2 connections"),
                "the denial is not the connection limit's: {}",
                String::from_utf8_lossy(&verdict.reason)
            );
        }
        other => panic!("expected an exec-check verdict, got {other:?}"),
    }
    let mut allowlist = server.connect().await;
    send(
        &mut allowlist,
        &Request::AllowlistMatchConsume(AllowlistMatchConsume {
            command: b"printf remote-only".to_vec(),
        }),
    )
    .await;
    match response(&mut allowlist).await {
        Response::AllowlistMatchConsume(answer) => {
            assert!(!answer.route, "an allowlist match over the cap was routed");
        }
        other => panic!("expected an allowlist answer, got {other:?}"),
    }

    assert!(
        handshake(&mut second).await.success,
        "a served connection stopped being served when others were refused"
    );

    drop(first);
    let mut replacement = served_connection(&server).await;
    assert!(handshake(&mut replacement).await.success);
    drop((second, replacement));
    server.stop().await;
}

/// With a 300 ms frame deadline, a client that sends half a length prefix, or
/// a length and part of the body, is disconnected; one that has shaken hands
/// and then says nothing for more than three deadlines is still served.
#[tokio::test]
async fn a_started_frame_must_finish_in_time_but_an_idle_connection_may_wait() {
    const DEADLINE: Duration = Duration::from_millis(300);
    let server = serve_with(|limits| limits.frame_read_timeout = DEADLINE).await;
    let mut idle = server.connect().await;
    assert!(handshake(&mut idle).await.success);

    let mut in_prefix = server.connect().await;
    in_prefix.write_all(&[0x40, 0x00]).await.expect("send half a length prefix");
    let mut in_body = server.connect().await;
    in_body.write_all(&64u32.to_le_bytes()).await.expect("send a length");
    in_body.write_all(&[0u8; 10]).await.expect("send part of the body");

    let started = tokio::time::Instant::now();
    assert!(
        closed_within(&mut in_prefix, support::STEP).await,
        "a frame stalled inside its length prefix was never cut off"
    );
    assert!(
        closed_within(&mut in_body, support::STEP).await,
        "a frame stalled inside its body was never cut off"
    );
    assert!(
        started.elapsed() >= DEADLINE / 2,
        "the stalled frames were cut off before their deadline"
    );

    tokio::time::sleep(DEADLINE * 3).await;
    assert!(
        handshake(&mut idle).await.success,
        "a connection idle between frames was timed out"
    );
    drop(idle);
    server.stop().await;
}

/// A frame exactly at the cap is served. One byte over it is dropped without
/// being handed on, and the connection stays in step: its next frame, a
/// handshake, is answered.
#[tokio::test]
async fn a_frame_over_the_cap_is_dropped_and_its_connection_stays_in_step() {
    let start = start_with_environment(2048);
    let length = encode_ssz(&start).len();

    let at_cap = serve_with(|limits| limits.max_frame_bytes = length).await;
    let mut client = at_cap.connect().await;
    send(&mut client, &start).await;
    assert!(handshake(&mut client).await.success);
    assert_eq!(
        at_cap.received(),
        vec![start.clone()],
        "a frame exactly at the cap was not served"
    );
    drop(client);
    at_cap.stop().await;

    let under = serve_with(|limits| limits.max_frame_bytes = length - 1).await;
    let mut client = under.connect().await;
    send(&mut client, &start).await;
    assert!(
        handshake(&mut client).await.success,
        "the connection lost its framing after a frame over the cap"
    );
    assert!(
        under.received().is_empty(),
        "a frame one byte over the cap was handed to the handler"
    );
    drop(client);
    under.stop().await;
}

/// With a 512 KiB budget held whole by a client that declared a 512 KiB
/// frame and sent a little of it, another client's 100 KiB start is dropped
/// (its connection stays in step) while its 1 KiB start is served. Once the
/// holder goes, the 100 KiB start is served again.
///
/// The budget is what the 100 KiB start costs, and more: its frame, and the
/// 192 KiB its decoding holds at its peak (its one string's 128 KiB buffer,
/// and the 64 KiB one that buffer doubled from), 292 KiB in all.
#[tokio::test]
async fn while_the_buffer_budget_is_held_long_frames_are_dropped_and_short_ones_served() {
    const BUDGET: usize = 512 * 1024;
    let server = serve_with(|limits| limits.max_buffered_bytes = BUDGET).await;

    let mut holder = server.connect().await;
    holder
        .write_all(&(BUDGET as u32).to_le_bytes())
        .await
        .expect("declare a frame the size of the budget");
    holder.write_all(&[0u8; 1000]).await.expect("send a little of it");
    // Lets the server read the holder's length and take the budget.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let long = start_with_environment(100 * 1024);
    let short = start_with_environment(1024);
    let mut client = server.connect().await;
    send(&mut client, &long).await;
    send(&mut client, &short).await;
    assert!(
        handshake(&mut client).await.success,
        "the connection lost its framing after a frame the budget could not hold"
    );
    assert_eq!(
        server.received(),
        vec![short.clone()],
        "with the budget held, a long frame was served or a short one was not"
    );

    drop(holder);
    let deadline = tokio::time::Instant::now() + support::STEP;
    loop {
        send(&mut client, &long).await;
        assert!(handshake(&mut client).await.success);
        if server.received().contains(&long) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the budget did not come back after its holder closed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(client);
    server.stop().await;
}
