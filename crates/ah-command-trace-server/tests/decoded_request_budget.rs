// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a session's requests cost the server once decoded is counted
//! against the session's buffer budget (agent-harbor #640).
//!
//! The budget used to count only frame bodies longer than one read chunk,
//! and only until they were decoded. A decoded request can be several times
//! its frame: SSZ spends 4 bytes on an element of a list of strings, and the
//! decoded element is a 24-byte `Vec` header. So a `CommandStart` whose
//! environment is 10,000 empty strings is a 40 KB frame, under the chunk and
//! never counted, and at least 240,000 bytes once decoded; a handler that
//! holds such requests (behind a slow consumer) let a session make the
//! server hold as many as it had connections.
//!
//! Here the handler holds every start until the test lets it go, the budget
//! is 1 MiB, and eight connections each send one such start. The server may
//! hand the handler at most as many as the budget holds (four); the others
//! are refused, and their connections stay in step. Small requests are not
//! counted, so handshakes are served throughout. Once the handler lets go,
//! the budget comes back.
//!
//! It uses only the API the server had before decoded requests were counted
//! (`new`, `with_limits`, `max_buffered_bytes`, `run`), so it also runs
//! against those sources, where all eight are handed to the handler.

#![cfg(unix)]

mod support;

use ah_command_trace_proto::{
    CommandStart, HandshakeResponse, Request, Response, command_id_for_pid,
};
use ah_command_trace_server::{CommandTraceServer, ServerLimits};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use support::{STEP, handshake, handshake_request, response, send};
use tokio::net::UnixStream;
use tokio::sync::{Semaphore, oneshot};

/// The session's budget in this test.
const BUDGET: usize = 1024 * 1024;

/// The environment strings in a start: 10,000 empty strings, 40 KB of frame.
const STRINGS: usize = 10_000;

/// The least such a start occupies once decoded: a `Vec` header per string.
const LEAST_DECODED: usize = STRINGS * std::mem::size_of::<Vec<u8>>();

/// The connections that each send one start.
const CLIENTS: usize = 8;

/// A start whose frame is short and whose decoded form is not.
fn wide_start(pid: u32) -> Request {
    Request::CommandStart(CommandStart {
        command_id: command_id_for_pid(pid),
        pid,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/true".to_vec(),
        args: vec![b"true".to_vec()],
        env: vec![Vec::new(); STRINGS],
        start_time_ns: 1,
    })
}

/// How the handler treats starts: it counts the ones it holds and keeps them
/// until `gate` is closed.
#[derive(Default)]
struct Holding {
    held: AtomicUsize,
    peak: AtomicUsize,
    handled: AtomicUsize,
}

/// Whether the server answers a handshake on `stream` within `limit`: a
/// connection whose start is held is not, until the start is let go.
async fn answered_within(stream: &mut UnixStream, limit: Duration) -> bool {
    send(stream, &handshake_request()).await;
    tokio::time::timeout(limit, response(stream)).await.is_ok()
}

#[tokio::test]
async fn decoded_requests_are_held_only_as_far_as_the_budget_allows() {
    assert!(
        ah_command_trace_proto::encode_ssz(&wide_start(1)).len() < 64 * 1024,
        "the start must be short enough on the wire that its frame is never counted"
    );
    let dir = tempfile::tempdir().expect("a temporary directory for the socket");
    let socket = dir.path().join("trace.sock");
    let mut limits = ServerLimits::default();
    limits.max_buffered_bytes = BUDGET;
    let mut server = CommandTraceServer::new(&socket).with_limits(limits);

    let holding = Arc::new(Holding::default());
    let gate = Arc::new(Semaphore::new(0));
    let handler = {
        let holding = Arc::clone(&holding);
        let gate = Arc::clone(&gate);
        move |request: Request| {
            let holding = Arc::clone(&holding);
            let gate = Arc::clone(&gate);
            async move {
                match request {
                    Request::Handshake(_) => Some(Response::Handshake(HandshakeResponse {
                        success: true,
                        error_message: None,
                    })),
                    Request::CommandStart(start) => {
                        let now = holding.held.fetch_add(1, Ordering::SeqCst) + 1;
                        holding.peak.fetch_max(now, Ordering::SeqCst);
                        // Held, as a consumer that has not caught up holds
                        // what it was handed, until the gate closes.
                        let _ = gate.acquire().await;
                        drop(start);
                        holding.held.fetch_sub(1, Ordering::SeqCst);
                        holding.handled.fetch_add(1, Ordering::SeqCst);
                        None
                    }
                    _ => None,
                }
            }
        }
    };
    let (shutdown, shutdown_rx) = oneshot::channel();
    let serving = tokio::spawn(async move { server.run(handler, shutdown_rx).await });

    let connect = || async {
        let deadline = tokio::time::Instant::now() + STEP;
        loop {
            match UnixStream::connect(&socket).await {
                Ok(stream) => return stream,
                Err(e) => {
                    assert!(
                        tokio::time::Instant::now() < deadline,
                        "the server never listened: {e}"
                    );
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    };

    // After its start, each connection sends a handshake. The server serves
    // a connection's frames one at a time, so it answers that handshake at
    // once after a start it refused, and after one it holds only once the
    // start is let go. Each connection waits for its answer on a task of its
    // own, to the end of the frame however long it takes, and counts it in
    // `answered`: a slow answer is then waited for rather than taken for a
    // held start, and no read stops part-way through a frame, which would
    // leave the stream out of step. The task returns its stream, so every
    // connection stays open until the end.
    let answered = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::new();
    for pid in 0..CLIENTS {
        let mut stream = connect().await;
        assert!(handshake(&mut stream).await.success);
        send(&mut stream, &wide_start(1000 + pid as u32)).await;
        send(&mut stream, &handshake_request()).await;
        let answered = Arc::clone(&answered);
        clients.push(tokio::spawn(async move {
            response(&mut stream).await;
            answered.fetch_add(1, Ordering::SeqCst);
            stream
        }));
    }
    // Every start has been read once each connection's next frame is
    // answered or its start is held. Neither count falls until the gate
    // closes, so this waits for their sum to cover every connection, bounded
    // only by the step as a whole rather than by a window per connection.
    let deadline = tokio::time::Instant::now() + STEP;
    while holding.held.load(Ordering::SeqCst) + answered.load(Ordering::SeqCst) < CLIENTS {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the starts were neither held nor refused"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let peak = holding.peak.load(Ordering::SeqCst);
    assert!(
        peak * LEAST_DECODED <= BUDGET,
        "the server handed the handler {peak} requests of at least {LEAST_DECODED} decoded bytes \
         each at once, more than the session's {BUDGET}-byte budget holds"
    );
    assert!(peak >= 1, "no start was served at all");
    assert_eq!(
        answered.load(Ordering::SeqCst),
        CLIENTS - peak,
        "every connection whose start was refused should have stayed in step"
    );

    // Short requests are not counted: a new connection is served while the
    // budget is spent.
    let mut fresh = connect().await;
    assert!(
        answered_within(&mut fresh, STEP).await,
        "a handshake was not answered while the budget was held"
    );

    // Let go: the held starts complete, and the budget is free again.
    gate.close();
    let deadline = tokio::time::Instant::now() + STEP;
    while holding.handled.load(Ordering::SeqCst) < peak {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the held starts never completed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    send(&mut fresh, &wide_start(4242)).await;
    assert!(handshake(&mut fresh).await.success);
    assert_eq!(
        holding.handled.load(Ordering::SeqCst),
        peak + 1,
        "the budget did not come back once the held requests were let go"
    );

    // Nothing reads the connections again. A task whose start was held may
    // not yet have read the answer the gate's closing let through, so every
    // task is ended, and every connection closed with it.
    for client in &clients {
        client.abort();
    }
    drop((clients, fresh));
    let _ = shutdown.send(());
    let _ = tokio::time::timeout(STEP, serving).await;
}
