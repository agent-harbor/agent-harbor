// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The size of the largest allocation each thread asks for, so a test can
//! see what the server it drives allocates. Every test runs the server in
//! its own single-threaded runtime on the test's own thread, so the record
//! of that thread is the record of that server, whatever runs alongside.
//!
//! Included by the test binaries that watch allocations, each with its own
//! `#[global_allocator]` of [`Allocator`]:
//! `#[path = "support/recording_allocator.rs"] mod recorded;`.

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
