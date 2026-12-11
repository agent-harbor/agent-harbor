// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The servers of a process share one pool of connections, each session up
//! to its share, and idle connections are given back when their session
//! needs the room (SEC-640). Driven over real sockets with small
//! pools and a short idle timeout:
//!
//! - at the pool's capacity, a session under its share still has its exec
//!   checks judged by its own policy, and only its handshakes are told the
//!   server is busy; a session at its share is refused its own exec checks;
//! - a connection idle past the timeout is closed when, and only when, its
//!   session has been refused a connection, and the room is then served.
//!
//! `one_session_cannot_starve_another.rs` covers the process pool at its
//! default size, under a lowered open-file limit.

#![cfg(unix)]

mod support;

use ah_command_trace_proto::{ExecCheckRequest, Request, Response, command_id_for_pid};
use ah_command_trace_server::{BUSY_REASON, ConnectionPool, RemovalPolicy, ServerLimits};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use support::{Serving, closed_within, handshake, response, send, serve};
use tokio::net::UnixStream;

/// A session's server drawing from `pool`, with a policy for `workspace`.
async fn session(pool: &Arc<ConnectionPool>, workspace: &Path, limits: ServerLimits) -> Serving {
    let policy = RemovalPolicy::for_workspace(workspace);
    let pool = Arc::clone(pool);
    let serving = serve(move |server| {
        server.with_connection_pool(pool).with_limits(limits).with_exec_policy(policy)
    })
    .await;
    // `serve`'s probe connection may not have been accepted yet, and would
    // take its slots whenever it is. Connections are accepted in the order
    // they arrive, so one served handshake after it proves it has been, and
    // `settled` then waits for both to be given back.
    let deadline = tokio::time::Instant::now() + support::STEP;
    loop {
        let mut stream = serving.connect().await;
        if handshake(&mut stream).await.success {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the new server never served a handshake"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    serving
}

/// An exec check of `rm -rf ./build` in `workspace`, which the workspace's
/// policy allows: a "no" is a refusal, not the policy's verdict.
fn exec_check(workspace: &Path) -> Request {
    Request::ExecCheck(ExecCheckRequest {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: workspace.as_os_str().as_encoded_bytes().to_vec(),
        executable: b"rm".to_vec(),
        args: vec![b"rm".to_vec(), b"-rf".to_vec(), b"./build".to_vec()],
        session_id: b"pool-test".to_vec(),
    })
}

/// Ask one exec check on a new connection and return (allow, reason).
async fn verdict(server: &Serving, workspace: &Path) -> (bool, String) {
    let mut stream = server.connect().await;
    send(&mut stream, &exec_check(workspace)).await;
    match response(&mut stream).await {
        Response::ExecCheck(verdict) => (
            verdict.allow,
            String::from_utf8_lossy(&verdict.reason).into_owned(),
        ),
        other => panic!("expected an exec-check verdict, got {other:?}"),
    }
}

/// Wait until every slot of `pool` is free again: the probe connection each
/// server is started with has been closed and given its slot back.
async fn settled(pool: &ConnectionPool) {
    let deadline = tokio::time::Instant::now() + support::STEP;
    while pool.available() < pool.capacity() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the pool's slots were not all given back"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A connection that has been served a handshake.
async fn held(server: &Serving) -> UnixStream {
    let mut stream = server.connect().await;
    let answer = handshake(&mut stream).await;
    assert!(
        answer.success,
        "a connection within the limits was refused: {answer:?}"
    );
    stream
}

/// With a pool of four and a share of two, two sessions holding two
/// connections each fill the pool. A third session's handshake is then told
/// the process is busy, but its exec check is still judged, and allowed, by
/// its own policy. A session at its share is refused its own exec check.
/// Once connections close, the third session is served again.
#[tokio::test]
async fn at_the_pool_capacity_another_sessions_exec_checks_are_still_judged() {
    let pool = ConnectionPool::new(4, 2);
    let workspaces: Vec<_> = (0..3).map(|_| tempfile::tempdir().expect("a workspace")).collect();
    let first = session(&pool, workspaces[0].path(), ServerLimits::default()).await;
    let second = session(&pool, workspaces[1].path(), ServerLimits::default()).await;
    let third = session(&pool, workspaces[2].path(), ServerLimits::default()).await;
    settled(&pool).await;

    let first_held = vec![held(&first).await, held(&first).await];
    let second_held = vec![held(&second).await, held(&second).await];
    assert_eq!(
        pool.available(),
        0,
        "four held connections did not fill the pool"
    );

    // The first session is at its share: its own check is refused.
    let (allow, reason) = verdict(&first, workspaces[0].path()).await;
    assert!(!allow, "an exec check over its session's share was allowed");
    assert!(
        reason.starts_with(BUSY_REASON)
            && reason.contains("limit of 2 connections for this session"),
        "the refusal does not name the session's share: {reason:?}"
    );

    // The third session holds nothing: the full pool costs it its tracing
    // for now, and every exec check it sends after a handshake. The shim's
    // veto and the recorder's gate handshake first, so in production theirs
    // fail closed "trace server busy" until those clients mark such
    // connections one-shot (SEC-640). An exec check sent as a connection's
    // first frame, as below, is still judged by the session's own policy.
    let mut traced = third.connect().await;
    let refused = handshake(&mut traced).await;
    assert!(!refused.success, "a handshake was served from a full pool");
    let message =
        String::from_utf8_lossy(refused.error_message.as_deref().unwrap_or_default()).into_owned();
    assert!(
        message.starts_with(BUSY_REASON)
            && message.contains("limit of 4 command trace connections"),
        "the refusal does not name the process's limit: {message:?}"
    );
    let (allow, reason) = verdict(&third, workspaces[2].path()).await;
    assert!(
        allow,
        "other sessions filling the pool cost a session its exec check: {reason:?}"
    );

    drop(second_held);
    let deadline = tokio::time::Instant::now() + support::STEP;
    loop {
        let mut stream = third.connect().await;
        if handshake(&mut stream).await.success {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the pool's slots did not come back when their connections closed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop((first_held, traced));
    first.stop().await;
    second.stop().await;
    third.stop().await;
}

/// With a share of two and a 300 ms idle timeout, two connections idle for
/// three timeouts are left alone while nothing else wants their room. Once a
/// third connection is refused, one of them is closed, the other is still
/// served, and a new connection is then served in the room it left.
#[tokio::test]
async fn an_idle_connection_is_closed_when_its_session_needs_the_room() {
    const IDLE: Duration = Duration::from_millis(300);
    let pool = ConnectionPool::new(16, 16);
    let workspace = tempfile::tempdir().expect("a workspace");
    let mut limits = ServerLimits::default();
    limits.max_connections = 2;
    limits.idle_timeout = IDLE;
    let server = session(&pool, workspace.path(), limits).await;
    settled(&pool).await;

    let mut first = held(&server).await;
    let mut second = held(&server).await;
    tokio::time::sleep(IDLE * 3).await;
    assert!(
        handshake(&mut first).await.success && handshake(&mut second).await.success,
        "an idle connection was closed while its session needed no room"
    );

    // Idle past the timeout again, then a third connection is refused.
    tokio::time::sleep(IDLE * 2).await;
    let mut third = server.connect().await;
    let refused = handshake(&mut third).await;
    assert!(
        !refused.success,
        "a third connection was served with a share of two"
    );

    let first_closed = tokio::select! {
        closed = closed_within(&mut first, support::STEP) => closed.then_some(true),
        closed = closed_within(&mut second, support::STEP) => closed.then_some(false),
    };
    let Some(first_closed) = first_closed else {
        panic!("no idle connection was closed after its session was refused one");
    };
    let survivor = if first_closed {
        &mut second
    } else {
        &mut first
    };
    assert!(
        handshake(survivor).await.success,
        "more idle connections were closed than the one refusal asked for"
    );

    let deadline = tokio::time::Instant::now() + support::STEP;
    let replacement = loop {
        let mut stream = server.connect().await;
        if handshake(&mut stream).await.success {
            break stream;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the room an idle connection left was not served"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    drop((first, second, third, replacement));
    server.stop().await;
}

/// A refusal leaves a closure owed for two seconds only. With a share of two
/// and a 4 s idle timeout, a connection refused while the two held ones are
/// fresh closes neither of them once they pass the timeout (the refusal has
/// 2 s to land before that stops being true); a refusal made once they are
/// idle past it closes one at once.
#[tokio::test]
async fn a_refusal_long_past_closes_no_connection_that_went_idle_since() {
    const IDLE: Duration = Duration::from_secs(4);
    let pool = ConnectionPool::new(16, 16);
    let workspace = tempfile::tempdir().expect("a workspace");
    let mut limits = ServerLimits::default();
    limits.max_connections = 2;
    limits.idle_timeout = IDLE;
    let server = session(&pool, workspace.path(), limits).await;
    settled(&pool).await;

    let mut first = held(&server).await;
    let mut second = held(&server).await;
    let mut early = server.connect().await;
    assert!(
        !handshake(&mut early).await.success,
        "a third connection was served with a share of two"
    );

    // Past the idle timeout, and past the refusal's grace well before it.
    tokio::time::sleep(IDLE + Duration::from_millis(500)).await;
    assert!(
        !closed_within(&mut first, Duration::from_millis(500)).await
            && !closed_within(&mut second, Duration::from_millis(500)).await,
        "a refusal long past closed a connection that went idle after it"
    );

    // A refusal now, with both idle past the timeout, closes one of them.
    let mut late = server.connect().await;
    assert!(!handshake(&mut late).await.success);
    let closed = tokio::select! {
        closed = closed_within(&mut first, support::STEP) => closed,
        closed = closed_within(&mut second, support::STEP) => closed,
    };
    assert!(
        closed,
        "no idle connection was closed for a refusal made just now"
    );

    drop((first, second, early, late));
    server.stop().await;
}

/// A session's connections end with it. Its clients still hold their
/// connections when its server stops, as a process that outlives its session
/// would; the server closes them, and every slot they held in the shared
/// pool comes back for the sessions still running.
#[tokio::test]
async fn a_stopped_sessions_connections_give_their_slots_back() {
    let pool = ConnectionPool::new(8, 4);
    let workspace = tempfile::tempdir().expect("a workspace");
    let server = session(&pool, workspace.path(), ServerLimits::default()).await;
    settled(&pool).await;

    let mut first = held(&server).await;
    let mut second = held(&server).await;
    assert_eq!(
        pool.available(),
        pool.capacity() - 2,
        "the two served connections should hold two slots of the pool"
    );

    server.stop().await;
    assert!(
        closed_within(&mut first, support::STEP).await
            && closed_within(&mut second, support::STEP).await,
        "a stopped session's connections were left open"
    );
    settled(&pool).await;
}
