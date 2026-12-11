// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Decoding a request is bounded before it starts (SEC-640).
//!
//! A `CommandStart` or an `ExecCheck` carries lists of strings, and the
//! decoder builds a 24-byte `Vec` and a heap buffer for each string of a
//! list, at a count the frame declares, before anything could count them: a
//! list of one-byte strings decodes to about 11 times its frame. Two bounds
//! hold that, and each test here fails without its own:
//!
//! - a start or exec check longer than the exec frame limit is discarded
//!   after its first byte, so its body is never buffered or decoded;
//! - a request whose decoding the session's budget cannot cover, priced
//!   from the frame's SSZ offsets, is refused without being decoded, so the
//!   decoder never allocates past the budget.
//!
//! Both watch the server's allocations through the recording allocator of
//! `frame_allocation.rs`: the server runs in the test's single-threaded
//! runtime, so what the test's thread allocates is what the server does,
//! once the client's frames are encoded beforehand.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

#[path = "support/recording_allocator.rs"]
mod recorded;

use ah_command_trace_proto::{
    CommandChunk, CommandStart, ExecCheckRequest, Request, Response, command_id_for_pid,
};
use ah_command_trace_server::{BUSY_REASON, ServerLimits};
use support::{frame, handshake, handshake_request, response, serve};
use tokio::io::AsyncWriteExt;

#[global_allocator]
static ALLOCATOR: recorded::Allocator = recorded::Allocator;

/// A start with `strings` environment strings of `each` bytes.
fn start_with_environment(strings: usize, each: usize) -> Request {
    Request::CommandStart(CommandStart {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: b"/workspace".to_vec(),
        executable: b"/usr/bin/env".to_vec(),
        args: vec![b"env".to_vec()],
        env: vec![vec![b'x'; each]; strings],
        start_time_ns: 1,
    })
}

/// An exec check of `strings` arguments of `each` bytes.
fn exec_check_with_arguments(strings: usize, each: usize) -> Request {
    Request::ExecCheck(ExecCheckRequest {
        command_id: command_id_for_pid(4243),
        pid: 4243,
        ppid: 4242,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/rm".to_vec(),
        args: vec![vec![b'x'; each]; strings],
        session_id: b"decode-time-bounds".to_vec(),
    })
}

/// A start and an exec check longer than the exec frame limit (here
/// 128 KiB; 8 MiB by default) are discarded after their first byte: the
/// server buffers neither body, answers the exec check with nothing (the
/// next answer on the connection is the handshake's), hands the start to no
/// one, and stays in step. A chunk as long is still served: the limit is on
/// those two requests only.
#[tokio::test]
async fn a_start_or_exec_check_over_the_exec_frame_limit_is_discarded_unread() {
    const EXEC_LIMIT: usize = 128 * 1024;
    let mut limits = ServerLimits::default();
    limits.max_exec_frame_bytes = EXEC_LIMIT;
    let server = serve(|server| server.with_limits(limits)).await;
    let mut client = server.connect().await;

    // 64 strings of 4 KiB: 256 KiB, twice the limit, under the frame limit.
    let start = frame(&start_with_environment(64, 4096));
    let check = frame(&exec_check_with_arguments(64, 4096));
    let hello = frame(&handshake_request());
    assert!(start.len() > 2 * EXEC_LIMIT && check.len() > 2 * EXEC_LIMIT);

    recorded::reset();
    for bytes in [&start, &check, &hello] {
        client.write_all(bytes).await.expect("write a frame");
    }
    match response(&mut client).await {
        Response::Handshake(answer) => assert!(answer.success, "the handshake was refused"),
        other => panic!("an exec check over the exec frame limit was answered: {other:?}"),
    }
    let largest = recorded::largest();
    assert!(
        largest < EXEC_LIMIT,
        "the server allocated {largest} bytes for frames over the {EXEC_LIMIT}-byte exec frame limit"
    );
    assert!(
        server.received().is_empty(),
        "a start over the exec frame limit was handed over"
    );

    let chunk = Request::CommandChunk(CommandChunk {
        command_id: command_id_for_pid(4242),
        stream_type: 1,
        sequence_no: 0,
        data: vec![b'x'; 2 * EXEC_LIMIT],
        pty_offset: None,
        timestamp_ns: 2,
    });
    client.write_all(&frame(&chunk)).await.expect("write the chunk");
    assert!(handshake(&mut client).await.success);
    assert_eq!(
        server.received(),
        vec![chunk],
        "a chunk as long as the discarded start was not served"
    );

    drop(client);
    server.stop().await;
}

/// An exec check of 60,000 one-byte arguments is a 300 KB frame, within
/// every frame limit, and decodes to some 3.4 MB: a 1.4 MB list of `Vec`
/// headers and 60,000 buffers of 32 bytes. With a 1 MiB budget, the server
/// prices it from its offsets and refuses it "busy" without decoding it: it
/// never allocates as much as the budget, where decoding first would have
/// allocated the 1.4 MB list before anything was counted.
#[tokio::test]
async fn a_request_the_budget_cannot_decode_is_refused_before_it_is_decoded() {
    const BUDGET: usize = 1024 * 1024;
    let mut limits = ServerLimits::default();
    limits.max_buffered_bytes = BUDGET;
    let server = serve(|server| server.with_limits(limits)).await;
    let mut client = server.connect().await;

    let check = frame(&exec_check_with_arguments(60_000, 1));
    assert!(
        check.len() < BUDGET / 2,
        "the frame alone must fit the budget"
    );

    recorded::reset();
    client.write_all(&check).await.expect("write the exec check");
    let answer = match response(&mut client).await {
        Response::ExecCheck(answer) => answer,
        other => panic!("expected an exec check answer, got {other:?}"),
    };
    let largest = recorded::largest();

    let reason = String::from_utf8_lossy(&answer.reason).into_owned();
    assert!(
        !answer.allow && reason.starts_with(BUSY_REASON) && reason.contains("decoding the request"),
        "the exec check was not refused for its decoded size: allow {}, {reason:?}",
        answer.allow
    );
    assert!(
        largest < BUDGET,
        "the server allocated {largest} bytes for a request its {BUDGET}-byte budget cannot hold decoded"
    );

    // The connection is still in step, and a request the budget can hold is
    // decoded and served.
    assert!(handshake(&mut client).await.success);
    client
        .write_all(&frame(&start_with_environment(4, 64)))
        .await
        .expect("write a start");
    assert!(handshake(&mut client).await.success);
    assert_eq!(
        server.received().len(),
        1,
        "a start within the budget was not served"
    );

    drop(client);
    server.stop().await;
}
