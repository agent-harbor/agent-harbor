// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A frame's length is the client's to declare: the server must not allocate
//! it on the client's say-so (agent-harbor #640).
//!
//! The command-trace server reads a 4-byte length from whoever connects to
//! its socket, which is any traced process of the session. It used to
//! allocate that length outright, so one write of `ff ff ff ff` made it
//! reserve 4 GiB. These tests watch the server's allocations through a
//! recording global allocator and assert that:
//!
//! - a length no client can send (`0xFFFF_FFFF`) is refused without an
//!   allocation of anything like it, its connection is closed, and the
//!   server goes on serving others;
//! - a length within the limits is not allocated before its bytes arrive:
//!   the body buffer grows with what has been sent;
//! - (the control) the longest request an exec can legitimately produce, a
//!   `CommandStart` with about 6 MiB of environment, is still served whole.
//!
//! They use only the server's original API (`new`, `run`), so this file also
//! runs against the sources from before the limits; there the first two fail
//! and the control passes.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use ah_command_trace_proto::{CommandStart, Request, command_id_for_pid};
use std::time::Duration;
use support::{closed_within, handshake, send, serve};
use tokio::io::AsyncWriteExt;

/// The size of the largest allocation each thread asks for, so a test can
/// see what the server it drives allocates. Every test runs the server in
/// its own single-threaded runtime on the test's own thread, so the record
/// of that thread is the record of that server, whatever runs alongside.
mod recorded {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        // `const`, `Copy` and without `Drop`: reading it allocates nothing
        // and registers nothing, which is what an allocator may do.
        static LARGEST: Cell<usize> = const { Cell::new(0) };
    }

    fn note(size: usize) {
        // `try_with`: an allocation made while the thread is torn down is
        // not one a test is watching.
        let _ = LARGEST.try_with(|largest| {
            if size > largest.get() {
                largest.set(size);
            }
        });
    }

    /// The system allocator, noting the size of every request.
    pub struct Allocator;

    // SAFETY: every call is forwarded unchanged to `System`, which upholds
    // the `GlobalAlloc` contract; noting a size touches no allocated memory.
    unsafe impl GlobalAlloc for Allocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note(layout.size());
            // SAFETY: forwarded with the caller's guarantees.
            unsafe { System.alloc(layout) }
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            note(layout.size());
            // SAFETY: forwarded with the caller's guarantees.
            unsafe { System.alloc_zeroed(layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note(new_size);
            // SAFETY: forwarded with the caller's guarantees.
            unsafe { System.realloc(ptr, layout, new_size) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            // SAFETY: forwarded with the caller's guarantees.
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    /// Forget what this thread allocated so far.
    pub fn reset() {
        LARGEST.with(|largest| largest.set(0));
    }

    /// The largest single allocation this thread asked for since
    /// [`reset`].
    pub fn largest() -> usize {
        LARGEST.with(Cell::get)
    }
}

#[global_allocator]
static ALLOCATOR: recorded::Allocator = recorded::Allocator;

/// Far above anything the server allocates for one connection here (its
/// largest is a read chunk), far below the lengths the clients declare.
const ALLOCATION_CEILING: usize = 1024 * 1024;

/// A client that declares a frame of `0xFFFF_FFFF` bytes is disconnected
/// without the server allocating anything like it, and the server goes on
/// serving: the next client's handshake is answered.
#[tokio::test]
async fn a_length_of_u32_max_is_refused_unallocated_and_the_server_keeps_serving() {
    let server = serve(|server| server).await;
    recorded::reset();

    let mut hostile = server.connect().await;
    hostile
        .write_all(&u32::MAX.to_le_bytes())
        .await
        .expect("declare the frame length");
    let closed = closed_within(&mut hostile, Duration::from_secs(10)).await;

    let largest = recorded::largest();
    assert!(
        largest < ALLOCATION_CEILING,
        "a client declared a frame of {} bytes and the server asked the allocator for {largest} bytes",
        u32::MAX
    );
    assert!(
        closed,
        "the server kept the connection of a client that declared a {}-byte frame open",
        u32::MAX
    );

    let mut next = server.connect().await;
    assert!(
        handshake(&mut next).await.success,
        "the server stopped serving after it refused the frame"
    );
    server.stop().await;
}

/// A length within the limits (8 MiB) is not allocated up front: with
/// 100 KiB of it sent, the server holds a buffer the size of what arrived,
/// not of what was declared.
#[tokio::test]
async fn a_declared_length_is_not_allocated_before_its_bytes_arrive() {
    const DECLARED: u32 = 8 * 1024 * 1024;
    const SENT: usize = 100 * 1024;
    let server = serve(|server| server).await;
    let mut client = server.connect().await;
    let sent = vec![0u8; SENT];
    recorded::reset();

    client
        .write_all(&DECLARED.to_le_bytes())
        .await
        .expect("declare the frame length");
    client.write_all(&sent).await.expect("send part of the frame");
    // The server reads what has arrived while this test sleeps (one thread,
    // one runtime), then waits for the rest.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let largest = recorded::largest();
    assert!(
        largest < ALLOCATION_CEILING,
        "with {SENT} of a declared {DECLARED} bytes sent, the server asked the allocator for {largest} bytes"
    );
    drop(client);
    server.stop().await;
}

/// The control: the longest `CommandStart` an exec can carry on Linux (argv
/// and environment strings at the kernel's 6 MiB ceiling) is served whole,
/// and the connection goes on to answer a handshake.
#[tokio::test]
async fn the_longest_command_start_an_exec_can_carry_is_served_whole() {
    // 1536 variables of 4 KiB: 6 MiB of environment.
    let env: Vec<Vec<u8>> = (0..1536)
        .map(|i| {
            let mut variable = format!("AH_TEST_VARIABLE_{i:05}=").into_bytes();
            variable.resize(4096, b'x');
            variable
        })
        .collect();
    let start = CommandStart {
        command_id: command_id_for_pid(4242),
        pid: 4242,
        ppid: 4241,
        cwd: b"/workspace".to_vec(),
        executable: b"/usr/bin/env".to_vec(),
        args: vec![b"env".to_vec(), b"--null".to_vec()],
        env,
        start_time_ns: 1,
    };
    let server = serve(|server| server).await;
    let mut client = server.connect().await;

    send(&mut client, &Request::CommandStart(start.clone())).await;
    // Answered only after the start before it on this connection was
    // handled, so the record below is complete.
    assert!(handshake(&mut client).await.success);

    let received = server.received();
    assert_eq!(received.len(), 1, "the server did not hand the start over");
    assert!(
        received[0] == Request::CommandStart(start),
        "the start arrived altered"
    );
    drop(client);
    server.stop().await;
}
