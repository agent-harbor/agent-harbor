// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's live terminal model stays within an allocation budget
//! however long an OSC sequence runs (specs/Process-Memory-Bounds.md,
//! PMB-AREQ1, "Terminal parser OSC payload").
//!
//! A stray `ESC ]` followed by output that holds no `BEL`, `ESC`, `CAN` or
//! `SUB` keeps the terminal parser inside an OSC sequence for as long as the
//! output lasts. Before the `vt100` OSC payload limit the parser buffered all
//! of it: an `ah claude` recorder fed this way grew ~33 MB/s. This test feeds
//! the live model ([`TerminalState::new`], what the recorder runs) 64 MiB of
//! such output and requires the heap to stay within a 4 MiB budget, 16 times
//! smaller (the bound itself is 64 KiB).
//!
//! The file holds one test on purpose: it measures the process heap with a
//! counting global allocator, and a concurrent test would allocate into the
//! same counters. No mocks: the real terminal model is driven with real bytes.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_recorder::TerminalState;

/// The system allocator, counting the bytes currently allocated and the
/// highest that count has been since the last [`reset_peak`].
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE.fetch_add(by, Ordering::SeqCst) + by;
    PEAK.fetch_max(live, Ordering::SeqCst);
}

// SAFETY: forwards every call to `System` unchanged; only counts sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract is `System.alloc`'s.
        let ptr = unsafe { System.alloc(layout) };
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
static ALLOCATOR: Counting = Counting;

fn reset_peak() -> usize {
    let live = LIVE.load(Ordering::SeqCst);
    PEAK.store(live, Ordering::SeqCst);
    live
}

/// The output that follows the OSC opening: 64 MiB.
const OUTPUT_BYTES: usize = 64 * 1024 * 1024;
/// It arrives in PTY-read-sized chunks.
const CHUNK: usize = 64 * 1024;

#[test]
fn an_unterminated_osc_keeps_the_live_terminal_model_within_budget() {
    // One plain line of output, repeated: what a program printing text to
    // the terminal after a stray `ESC ]` looks like. Line feeds do not end an
    // OSC.
    let line = b"   Compiling some-crate v0.6.17 (/home/user/src/some-crate)\n";
    let chunk: Vec<u8> = line.iter().copied().cycle().take(CHUNK).collect();

    let mut state = TerminalState::new(24, 80);
    // Warm up: the model's grid and scrollback exist before measuring.
    state.process_data(b"prompt> \x1b[32mready\x1b[m\r\n");
    let before = reset_peak();
    state.process_data(b"\x1b]0;");
    for _ in 0..OUTPUT_BYTES / CHUNK {
        state.process_data(&chunk);
    }
    let growth = PEAK.load(Ordering::SeqCst).saturating_sub(before);

    // A literal, not `vt100::OSC_PAYLOAD_LIMIT`, so that the test compiles
    // and fails against a `vt100` without the limit: the 64 KiB limit, kept
    // in a `Vec` that may double past it, plus the model's own bookkeeping,
    // rounded up generously. Still 16 times smaller than the output.
    let budget: usize = 4 * 1024 * 1024;
    assert!(
        growth <= budget,
        "the live terminal model's heap rose {growth} bytes while it read {OUTPUT_BYTES} \
         bytes of an unterminated OSC; the budget is {budget}"
    );

    // The OSC ends; the model shows what comes after it.
    state.process_data(b"\x07\r\nafter the osc");
    assert!(state.parser().screen().contents().contains("after the osc"));
}
