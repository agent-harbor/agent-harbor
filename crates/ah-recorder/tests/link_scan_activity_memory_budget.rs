// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The link resolver stays within an allocation budget however long the
//! activity text it linkifies (audit-mgr #680; specs/Process-Memory-Bounds.md,
//! "Terminal output scanners").
//!
//! The daemon's executor linkifies activity text (a command's output, a
//! thought) with [`LinkResolver::resolve_activity_text`]. It copied the whole
//! text to strip its escapes, then held it again at four bytes a character,
//! and emitted a span for every path in it: a 100 MiB output cost over 500 MiB
//! and a span per path. This test hands the resolver 100 MiB of activity text
//! (2000 links, then nested escape introducers, then filler) and requires its
//! heap to rise at most 16 MiB, the emission to hold at most
//! [`LINK_ACTIVITY_BUDGET`]'s spans, the leftmost, and the truncation marker
//! to count the spans and bytes left out.
//!
//! The file holds one test on purpose: it measures the process heap with a
//! counting global allocator, and a concurrent test would allocate into the
//! same counters.
//!
//! @tag ah-recorder
//! @spec specs/Process-Memory-Bounds.md

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_recorder::link_resolver::{LINK_ACTIVITY_BUDGET, LinkResolver, WorkspaceIndex};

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

/// The activity text's size.
const TEXT_BYTES: usize = 100 * 1024 * 1024;
/// The links at its start.
const LINKS: usize = 2000;

#[test]
fn a_100_mib_activity_text_keeps_the_link_resolver_within_budget() {
    let paths: Vec<String> = (0..LINKS).map(|i| format!("p{i}.rs")).collect();
    let index = WorkspaceIndex::from_paths("/ws", paths.iter());
    let resolver = LinkResolver::new(index, None, Default::default());

    let mut text = paths.join(" ");
    text.push(' ');
    // Deeply nested escape introducers, each closing the one before.
    text.push_str(&"\x1b[\x1b]".repeat(100_000));
    text.push(' ');
    let filler = TEXT_BYTES.saturating_sub(text.len()) / 2;
    text.push_str(&"x ".repeat(filler));

    let before = reset_peak();
    let (spans, truncation) = resolver.resolve_activity_text_bounded(&text);
    let growth = PEAK.load(Ordering::SeqCst).saturating_sub(before);

    // The resolver scans at most 1 MiB of the text: its stripped copy and its
    // characters fit 16 MiB, six times under the text itself.
    let budget: usize = 16 * 1024 * 1024;
    assert!(
        growth <= budget,
        "the link resolver's heap rose {growth} bytes while it linkified {} bytes of activity \
         text; the budget is {budget}",
        text.len()
    );
    assert_eq!(
        spans.len(),
        LINK_ACTIVITY_BUDGET.max_items,
        "the emission's span cap"
    );
    for (span, path) in spans.iter().zip(&paths) {
        assert_eq!(
            span.targets[0].path_str(),
            *path,
            "the leftmost spans are kept, in order"
        );
    }
    assert_eq!(
        truncation.dropped_items,
        (LINKS - LINK_ACTIVITY_BUDGET.max_items) as u64,
        "the truncation marker counts the spans left out: {truncation:?}"
    );
    assert!(
        truncation.dropped_bytes >= (text.len() - LINK_ACTIVITY_BUDGET.max_item_bytes) as u64,
        "the truncation marker counts the text left unscanned: {truncation:?}"
    );
}
