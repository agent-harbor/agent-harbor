// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The async runtime under transient resource exhaustion (agent-harbor
//! #679): epoll_wait(2) failing with EAGAIN, as it did when the `ah` wrapper
//! aborted with "unexpected error when polling the I/O driver", is waited
//! out instead of panicking the runtime.

#![cfg(target_os = "linux")]

#[path = "../../ah-process-output/tests/support/eagain_shim.rs"]
mod eagain_shim;

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The child's half: timers and socket I/O on a multi-threaded runtime.
#[test]
fn runs_the_runtime_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let echo = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut buffer = [0_u8; 5];
            socket.read_exact(&mut buffer).await.expect("read");
            socket.write_all(&buffer).await.expect("write");
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut client = tokio::net::TcpStream::connect(address).await.expect("connect");
        client.write_all(b"hello").await.expect("send");
        let mut answer = [0_u8; 5];
        client.read_exact(&mut answer).await.expect("answer");
        assert_eq!(&answer, b"hello");
        echo.await.expect("echo");
    });
}

/// The runtime neither panics nor aborts (exit 134) when its I/O driver's
/// epoll_wait fails with EAGAIN, and its timers and sockets still work.
#[test]
fn an_epoll_eagain_does_not_abort_the_runtime() {
    if eagain_shim::in_child() {
        return;
    }
    let status = eagain_shim::run_child("runs_the_runtime_under_the_shim", 0, 3, &[]);
    assert!(
        status.success(),
        "the runtime failed or aborted under the EAGAIN shim: {status}"
    );
}

/// The child's half: a blocking task on a runtime whose blocking pool has no
/// thread yet, while thread starts fail.
#[test]
fn runs_a_blocking_task_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    eagain_shim::fail_thread_starts(3);
    let answer = runtime
        .block_on(async { tokio::task::spawn_blocking(|| 42).await })
        .expect("the blocking task");
    assert_eq!(answer, 42);
}

/// `spawn_blocking` neither panics nor aborts when the blocking pool's
/// first thread fails to start with EAGAIN a few times (agent-harbor #679:
/// the badge attribution job runs that way); the task runs once a thread
/// starts.
#[test]
fn a_thread_start_eagain_does_not_abort_a_blocking_task() {
    if eagain_shim::in_child() {
        return;
    }
    let status = eagain_shim::run_child("runs_a_blocking_task_under_the_shim", 0, 0, &[]);
    assert!(
        status.success(),
        "the blocking task failed or aborted under the EAGAIN shim: {status}"
    );
}

/// The child's half: the same on a multi-threaded runtime, the `ah`
/// wrapper's shape. Its scheduler workers are started through the blocking
/// pool, so the pool is not empty, yet none of its threads runs blocking
/// tasks.
#[test]
fn runs_a_blocking_task_on_a_multi_thread_runtime_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    eagain_shim::fail_thread_starts(3);
    let answer = runtime
        .block_on(async { tokio::task::spawn_blocking(|| 42).await })
        .expect("the blocking task");
    assert_eq!(answer, 42);
}

/// On a multi-threaded runtime, a blocking task whose thread fails to start
/// with EAGAIN a few times still runs: it is neither lost in the queue nor a
/// panic.
#[test]
fn a_thread_start_eagain_does_not_strand_a_blocking_task_on_a_multi_thread_runtime() {
    if eagain_shim::in_child() {
        return;
    }
    let status = eagain_shim::run_child(
        "runs_a_blocking_task_on_a_multi_thread_runtime_under_the_shim",
        0,
        0,
        &[],
    );
    assert!(
        status.success(),
        "the blocking task failed, hung or aborted under the EAGAIN shim: {status}"
    );
}

/// The child's half: `block_in_place` on a multi-threaded runtime while no
/// thread can be started at all. It hands its scheduler core to a new worker
/// on the blocking pool; that worker cannot start, so it stays queued, and
/// the core is taken back when the closure returns.
#[test]
fn runs_block_in_place_under_the_shim() {
    if !eagain_shim::in_child() {
        return;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let answer = runtime.block_on(async {
        tokio::spawn(async {
            eagain_shim::fail_thread_starts(1_000_000);
            let answer = tokio::task::block_in_place(|| 42);
            eagain_shim::fail_thread_starts(0);
            answer
        })
        .await
        .expect("the task")
    });
    assert_eq!(answer, 42);
}

/// `block_in_place` neither panics nor aborts when the thread for its
/// handed-off scheduler core cannot be started for a lasting while.
#[test]
fn a_lasting_thread_start_eagain_does_not_abort_block_in_place() {
    if eagain_shim::in_child() {
        return;
    }
    let status = eagain_shim::run_child("runs_block_in_place_under_the_shim", 0, 0, &[]);
    assert!(
        status.success(),
        "block_in_place failed, hung or aborted under the EAGAIN shim: {status}"
    );
}
