// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The allocator of the test binaries that feed crafted AHR streams to the
//! readers: the system allocator, refusing any single allocation above
//! [`ALLOCATION_LIMIT`] as a host without that much memory would (so a case
//! fails the same way on every host, whatever its overcommit policy), and
//! counting the bytes allocated, so a test can hold a reader to a heap budget.
//! A binary includes it with `#[path = "common/capped_alloc.rs"] mod
//! capped_alloc;`; it installs itself as the binary's global allocator.

#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The largest single allocation this binary's allocator grants: 1 GiB.
pub const ALLOCATION_LIMIT: usize = 1 << 30;

/// The system allocator, refusing any single allocation above
/// [`ALLOCATION_LIMIT`] and counting the bytes allocated now ([`LIVE`]) and
/// the most since the last [`reset_peak`] ([`PEAK`]).
struct Capped;

pub static LIVE: AtomicUsize = AtomicUsize::new(0);
pub static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The most this binary's heap may hold at once ([`set_live_ceiling`]); an
/// allocation that would pass it is refused, as a host out of memory would,
/// so a reader that follows a stated size aborts the test instead of
/// exhausting the host.
static LIVE_CEILING: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Refuses, from now on, any allocation that would take the heap past
/// `bytes`.
pub fn set_live_ceiling(bytes: usize) {
    LIVE_CEILING.store(bytes, Ordering::SeqCst);
}

/// Whether an allocation of `size` bytes is refused: over the single-allocation
/// limit, or past the ceiling.
fn refused(size: usize) -> bool {
    size > ALLOCATION_LIMIT
        || LIVE.load(Ordering::SeqCst).saturating_add(size) > LIVE_CEILING.load(Ordering::SeqCst)
}

fn grew(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::SeqCst) + by;
    PEAK.fetch_max(live, Ordering::SeqCst);
}

// SAFETY: every call it grants goes to `System` unchanged; a refusal returns
// null, which `GlobalAlloc` allows for any request (the caller then reports
// the failure, as it would for a host out of memory).
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if refused(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.alloc`'s.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if refused(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.alloc_zeroed`'s.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is `System.dealloc`'s.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if refused(new_size.saturating_sub(layout.size())) || new_size > ALLOCATION_LIMIT {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's contract is `System.realloc`'s.
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
            }
        }
        new
    }
}

#[global_allocator]
static ALLOCATOR: Capped = Capped;

/// Starts a measurement: the peak becomes what is allocated now.
pub fn reset_peak() -> usize {
    let live = LIVE.load(Ordering::SeqCst);
    PEAK.store(live, Ordering::SeqCst);
    live
}

/// Runs `run` and returns what it returned and how far the heap grew past
/// what was allocated when it started.
pub fn heap_growth<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = reset_peak();
    let value = run();
    (value, PEAK.load(Ordering::SeqCst).saturating_sub(before))
}
