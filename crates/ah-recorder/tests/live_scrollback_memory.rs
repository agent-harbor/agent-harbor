// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live recorder's terminal holds a bounded amount of memory however long
//! its agent prints.
//!
//! Before the fix the live recorder held a million lines above the screen
//! (`specs/ah-agent-record.md` section 7.7). The parser keeps every cell of a
//! held line with its attributes, a few kilobytes per line at a wide terminal,
//! so a session printing 500 lines a second grew from 184 MB to 1.1 GB in seven
//! minutes, toward a ceiling of several gigabytes per session.
//!
//! The test feeds a terminal of the live recorder's size
//! ([`TerminalState::new`], the cap [`LIVE_SCROLLBACK_LINES`]) a batch of
//! coloured lines larger than the cap, so its scrollback is full, and measures
//! the heap it holds. It then feeds a second batch as large. Past the cap each
//! new line drops the oldest one, so the heap must not grow; under the old cap
//! it grew by the cost of every added line. The batches have a fixed size, not
//! one derived from the cap, so the test stays quick under any cap.
//!
//! The heap is measured with a counting global allocator. Nextest runs each
//! test in its own process, and this binary holds this one test, so nothing
//! else allocates concurrently.
//!
//! @tag ah-recorder recorder-relay
//! @spec specs/ah-agent-record.md

use ah_recorder::{LIVE_SCROLLBACK_LINES, TerminalState};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};

/// Bytes currently allocated on the heap.
static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);

struct Counting;

// SAFETY: every call is forwarded to `System` unchanged; the counter only
// observes the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            LIVE_BYTES.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        LIVE_BYTES.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(ptr, layout, new_size) };
        if !new.is_null() {
            LIVE_BYTES.fetch_add(
                new_size as isize - layout.size() as isize,
                Ordering::Relaxed,
            );
        }
        new
    }
}

#[global_allocator]
static COUNTER: Counting = Counting;

/// The size of the terminal the field sessions ran at.
const ROWS: u16 = 50;
const COLS: u16 = 160;

/// The most the live terminal may hold at this size once its scrollback is
/// full. At the cap of 10,000 lines it holds about 50 MB (about 5 KB per
/// line); the budget leaves room for allocator slack, and still fails a cap
/// that drifts to several times that, which the relative check below cannot
/// see while the cap stays under a batch.
const MEMORY_BUDGET: isize = 96 * 1024 * 1024;

/// Lines in each batch: more than the cap, so the first batch fills the
/// scrollback. A cap above it lets the second batch add memory, which the test
/// reports as the failure it is.
const BATCH: usize = 30_000;

/// Feed `count` full-width lines numbered from `first`, each with a coloured
/// span so every held line carries attributes, as an agent's output does.
fn feed_lines(terminal: &mut TerminalState, first: usize, count: usize) {
    let filler = "x".repeat(COLS as usize - 40);
    let mut chunk = Vec::with_capacity(64 * 1024);
    for n in first..first + count {
        chunk.extend_from_slice(
            format!("\x1b[1;3{}mline {n:08}\x1b[0m {filler}\r\n", n % 8).as_bytes(),
        );
        if chunk.len() >= 60 * 1024 {
            terminal.process_data(&chunk);
            chunk.clear();
        }
    }
    terminal.process_data(&chunk);
}

fn live_bytes() -> isize {
    LIVE_BYTES.load(Ordering::Relaxed)
}

#[test]
fn the_live_terminal_s_memory_stops_growing_once_its_scrollback_is_full() {
    let mut terminal = TerminalState::new(ROWS, COLS);
    let before = live_bytes();

    // Fill the scrollback past the cap, then measure what it holds.
    let fill = BATCH;
    feed_lines(&mut terminal, 0, fill);
    let full = live_bytes() - before;

    // As many lines again: each one past the cap replaces the oldest.
    feed_lines(&mut terminal, fill, fill);
    let after = live_bytes() - before;

    let growth = after - full;
    let per_line = full / fill as isize;
    // Under a cap larger than both batches the second batch adds about as
    // much again as the first.
    // Allow 5% for allocator slack and the parser's transient buffers.
    assert!(
        growth <= full / 20,
        "the live terminal kept growing past its scrollback cap of {LIVE_SCROLLBACK_LINES} \
         lines: {full} bytes after {fill} lines ({per_line} per line), {after} bytes after \
         {} lines (+{growth})",
        2 * fill,
    );

    assert!(
        full <= MEMORY_BUDGET,
        "the live terminal holds {full} bytes with a full scrollback of \
         {LIVE_SCROLLBACK_LINES} lines ({} per held line), over its budget of \
         {MEMORY_BUDGET} bytes",
        full / LIVE_SCROLLBACK_LINES as isize
    );

    // The terminal still shows the newest output.
    let screen = terminal.visible_text();
    assert!(
        screen.contains(&format!("line {:08}", 2 * fill - 1)),
        "the screen lost the newest line"
    );
}
