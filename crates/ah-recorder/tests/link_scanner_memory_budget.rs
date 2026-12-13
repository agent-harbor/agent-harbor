// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal link scanner stays within an allocation budget however long a
//! line runs (specs/Process-Memory-Bounds.md, PMB-AREQ1, "The terminal link
//! scanner's line").
//!
//! The recorder (`ah agent record`, with click-to-open on) and the daemon's
//! executor run every PTY byte of a session through a
//! [`TerminalLinkScanner`], which keeps the line being written so it can find
//! the file paths in it. It kept the whole line until its newline, four bytes
//! per character, so an agent that wrote one line without end (here `ESC [ ?`
//! and then 16 MiB of `;`) grew each of those processes without limit,
//! outside the sandbox's memory limit. This test feeds the scanner such a line
//! and requires its heap to stay within a 1 MiB budget (the old scanner held
//! 128 MiB), then ends the line and requires the scanner to find the link on
//! the next one, at the right line and byte offset.
//!
//! The file holds one test on purpose: it measures the process heap with a
//! counting global allocator, and a concurrent test would allocate into the
//! same counters. No mocks: a real resolver over an in-memory workspace index
//! is driven with real bytes.
//!
//! @tag ah-recorder
//! @spec specs/Process-Memory-Bounds.md

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_recorder::link_resolver::{LinkResolver, TerminalLinkScanner, WorkspaceIndex};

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

/// The line's characters after `ESC [ ?`: 16 MiB of `;`.
const LINE_BYTES: usize = 16 * 1024 * 1024;
/// They arrive in PTY-read-sized chunks.
const CHUNK: usize = 64 * 1024;

#[test]
fn an_endless_line_keeps_the_terminal_link_scanner_within_budget() {
    let index = WorkspaceIndex::from_paths("/ws", ["src/foo.rs", "lib/bar.rs"]);
    let mut scanner = TerminalLinkScanner::new(LinkResolver::new(index, None, Default::default()));
    // Warm up: a line with a link is found, at line 0 and byte 0.
    let warm = scanner.push(b"edit src/foo.rs\n");
    assert_eq!(warm.len(), 1, "the warm-up line's link is found");
    assert_eq!((warm[0].line_index, warm[0].anchor_byte), (0, 0));
    let mut fed = 16u64;

    let separators = vec![b';'; CHUNK];
    let before = reset_peak();
    let mut emitted = scanner.push(b"\x1b[?").len();
    for _ in 0..LINE_BYTES / CHUNK {
        emitted += scanner.push(&separators).len();
    }
    fed += 3 + LINE_BYTES as u64;
    let growth = PEAK.load(Ordering::SeqCst).saturating_sub(before);

    // The scanner keeps at most a capped line (4 KiB characters, 16 KiB);
    // 1 MiB is generous for it, and still 16 times smaller than the input
    // (128 times smaller than what the old scanner held).
    let budget: usize = 1024 * 1024;
    assert!(
        growth <= budget,
        "the link scanner's heap rose {growth} bytes while it read a {LINE_BYTES}-byte \
         line; the budget is {budget}"
    );
    assert_eq!(emitted, 0, "the endless line has no link and ends no line");

    // The line ends; the scanner finds the link on the next one, counted
    // from the bytes it skipped.
    let after = scanner.push(b"\nmove lib/bar.rs\n");
    assert_eq!(after.len(), 1, "the next line's link is found: {after:?}");
    assert_eq!(after[0].line_index, 2, "the line after the endless one");
    assert_eq!(
        after[0].anchor_byte,
        fed + 1,
        "anchored at the next line's first byte, past every skipped byte"
    );
    let targets: Vec<String> = after[0].spans[0].targets.iter().map(|t| t.path_str()).collect();
    assert_eq!(targets, vec!["lib/bar.rs"]);
}
