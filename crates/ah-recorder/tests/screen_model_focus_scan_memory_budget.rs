// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A screen model stays within an allocation budget however long a `CSI ?`
//! parameter list runs (specs/Process-Memory-Bounds.md, PMB-AREQ1, "The
//! screen model's focus-reporting scan").
//!
//! Every [`ScreenModel`] (the recorder's session backlog, the daemon's model
//! of each session's terminal and its screen snapshots) scans PTY output for
//! focus reporting (`DECSET 1004`) outside `vt100`'s parser. The scan kept
//! every parameter of a `CSI ?` sequence until its final byte, two bytes per
//! `;`, so an agent that wrote `ESC [ ?` and then `;` for as long as it ran
//! grew each of those processes without limit, outside the sandbox's memory
//! limit. This test feeds a model 16 MiB of such parameters and requires its
//! heap to stay within a 1 MiB budget (the old scan held 32 MiB), then ends
//! the sequence and requires the model to track the focus-reporting sequence
//! after it, and its snapshot to repaint the screen with focus reporting on.
//!
//! The file holds one test on purpose: it measures the process heap with a
//! counting global allocator, and a concurrent test would allocate into the
//! same counters. No mocks: the real model is driven with real bytes.
//!
//! @tag ah-recorder
//! @spec specs/Process-Memory-Bounds.md

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_recorder::screen_snapshot::ScreenModel;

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

/// The parameter separators that follow `ESC [ ?`: 16 MiB.
const PARAMETER_BYTES: usize = 16 * 1024 * 1024;
/// They arrive in PTY-read-sized chunks.
const CHUNK: usize = 64 * 1024;

/// Focus reporting on (`DECSET 1004`), as a snapshot restores it.
const FOCUS_REPORTING_ON: &[u8] = b"\x1b[?1004h";

#[test]
fn an_endless_focus_scan_parameter_list_keeps_the_screen_model_within_budget() {
    let separators = vec![b';'; CHUNK];
    let mut model = ScreenModel::new(80, 24);
    // Warm up: the model's grid exists, and the control toggle is tracked.
    model.process(b"prompt> \x1b[32mready\x1b[m\r\n\x1b[?1004h");
    assert!(
        model.focus_reporting(),
        "ESC [ ? 1004 h turns focus reporting on"
    );
    model.process(b"\x1b[?1004l");
    assert!(!model.focus_reporting(), "ESC [ ? 1004 l turns it off");

    let before = reset_peak();
    model.process(b"\x1b[?");
    for _ in 0..PARAMETER_BYTES / CHUNK {
        model.process(&separators);
    }
    let growth = PEAK.load(Ordering::SeqCst).saturating_sub(before);

    // The scan keeps a count and a flag, not the parameters, and `vt100`'s
    // parser keeps at most 32 of them in place; 1 MiB is generous for both,
    // and still 16 times smaller than the input (32 times smaller than what
    // the old scan held).
    let budget: usize = 1024 * 1024;
    assert!(
        growth <= budget,
        "the screen model's heap rose {growth} bytes while it read {PARAMETER_BYTES} bytes \
         of `CSI ?` parameters; the budget is {budget}"
    );

    // The sequence ends; the model reads what follows it.
    model.process(b"h\x1b[?1004hafter the sequence");
    assert!(
        model.focus_reporting(),
        "the focus-reporting sequence after the endless one is tracked"
    );
    let snapshot = model.snapshot();
    assert!(
        snapshot
            .windows(FOCUS_REPORTING_ON.len())
            .any(|window| window == FOCUS_REPORTING_ON),
        "the snapshot turns focus reporting on"
    );
    let mut painted = ScreenModel::new(80, 24);
    painted.process(&snapshot);
    assert!(
        painted.focus_reporting(),
        "the snapshot repaints focus reporting"
    );
    assert_eq!(
        painted.screen().contents(),
        model.screen().contents(),
        "the snapshot repaints the screen"
    );
    assert!(model.screen().contents().contains("after the sequence"));
}
