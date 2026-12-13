// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Byte and item caps for the scanners of untrusted terminal output.
//!
//! Several components scan what an agent's terminal prints, outside the
//! sandbox's memory limit: the dashboard's PTY line extractor
//! (`ah-core`, `local_task_manager.rs`), the recorder's terminal link scanner
//! (`ah-recorder`, `link_resolver.rs`), the Copilot output detector and its
//! session watcher (`ah-agents`) and the follower's predictive echo
//! (`ah-cli`). The agent, or anything it prints (a file it `cat`s, a web page
//! it fetches), controls that output, so each scanner must keep and emit a
//! bounded amount whatever the output is (audit-mgr #680, #681;
//! `specs/Process-Memory-Bounds.md`, "Terminal output scanners").
//!
//! One rule bounds them all. Each scanner holds a [`ScanBudget`]:
//!
//! - **item bytes** — the most bytes one item keeps: a line, a token, an
//!   escape sequence, a record, a link target's path;
//! - **items** — the most items one emission holds: the lines of a PTY chunk,
//!   the events of an output, the spans of a line, the targets of a span;
//! - **emission bytes** — the most bytes one emission holds, summed over its
//!   items.
//!
//! Every buffer and every emission a scanner builds is cut by its budget
//! through the two types here, so no scanner re-implements the accounting:
//!
//! - [`BoundedBytes`] accumulates one item (a partial line, an escape
//!   sequence). It keeps the item's first `max_bytes` bytes, and with
//!   [`BoundedBytes::with_tail`] also its last `max_bytes`, and counts the
//!   rest.
//! - [`BoundedItems`] collects one emission. It keeps the first items
//!   ([`Keep::First`]: ranked lists, left-to-right spans) or the latest
//!   ([`Keep::Last`]: streams, where the newest output is what matters) within
//!   both the item and the byte cap, and counts the rest.
//!
//! What is cut is never cut silently: it is counted in a [`Truncation`], and
//! marked. A cut text item ends in [`TRUNCATION_MARKER`]; an emission that
//! left items out carries [`Truncation::marker`] (as one more text item where
//! the emission is text, as its `truncation` field where it is structured).
//!
//! # The caps
//!
//! | Scanner | Item bytes | Items per emission | Emission bytes | Keeps |
//! |---|---|---|---|---|
//! | PTY line extractor (`ah-core`) | 4096 per line (a partial line keeps its first and last 4096) | 4096 lines per PTY chunk | 1 MiB | latest lines |
//! | Link scanner, targets of a span (`ah-recorder`) | 4096 per path | 32 targets | 16 KiB | best ranked |
//! | Link scanner, spans of a terminal line (`ah-recorder`) | 4096 characters per line (#343) | 64 spans | 64 KiB | leftmost |
//! | Link scanner, activity text (`ah-recorder`) | 1 MiB of text scanned | 1024 spans | 1 MiB | leftmost |
//! | Copilot output detector (`ah-agents`) | 4096 per line | 4096 events | 1 MiB | latest events |
//! | Copilot session watcher (`ah-agents`) | 16 MiB per record; a longer one is left out whole and counted | — (records stream out) | — | every record within the cap |
//! | Predictive echo (`ah-cli`, fleet half) | 4096 per escape sequence | — | — | — |
//!
//! Each scanner defines its budget as a constant next to its code; this table
//! and the spec list them together.

use std::collections::VecDeque;
use std::fmt;

/// The text that marks a cut item: appended to a text item that lost its
/// end, and opening [`Truncation::marker`].
///
/// It is ASCII and holds none of the words or prompt characters the status
/// and output classifiers look for, so marking an item cannot change how it
/// is classified.
pub const TRUNCATION_MARKER: &str = "[...truncated]";

/// The byte and item caps of one scanner. See the [module documentation]
/// (self) for the rule and the table of caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanBudget {
    /// The most bytes one item keeps.
    pub max_item_bytes: usize,
    /// The most items one emission holds.
    pub max_items: usize,
    /// The most bytes one emission holds, summed over its items.
    pub max_emission_bytes: usize,
}

impl ScanBudget {
    /// A budget with the given caps. A zero cap is raised to one, so a
    /// budget always admits something, and the emission bytes are at least
    /// the item bytes, so an item that fits its own cap fits an empty
    /// emission.
    pub const fn new(max_item_bytes: usize, max_items: usize, max_emission_bytes: usize) -> Self {
        let max_item_bytes = if max_item_bytes == 0 {
            1
        } else {
            max_item_bytes
        };
        let max_items = if max_items == 0 { 1 } else { max_items };
        let max_emission_bytes = if max_emission_bytes < max_item_bytes {
            max_item_bytes
        } else {
            max_emission_bytes
        };
        Self {
            max_item_bytes,
            max_items,
            max_emission_bytes,
        }
    }

    /// A buffer for one item of this budget: its first
    /// [`Self::max_item_bytes`] bytes.
    pub fn item_buffer(&self) -> BoundedBytes {
        BoundedBytes::new(self.max_item_bytes)
    }

    /// An empty emission of this budget.
    pub fn emission<T>(&self, keep: Keep) -> BoundedItems<T> {
        BoundedItems::new(*self, keep)
    }
}

/// What a scanner left out to stay within its [`ScanBudget`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Truncation {
    /// Items left out of an emission.
    pub dropped_items: u64,
    /// Bytes left out: of the items left out, and of the items that were cut.
    pub dropped_bytes: u64,
}

impl Truncation {
    /// Whether anything was left out.
    pub fn is_truncated(&self) -> bool {
        self.dropped_items > 0 || self.dropped_bytes > 0
    }

    /// Add another truncation's counts to this one.
    pub fn absorb(&mut self, other: Truncation) {
        self.dropped_items = self.dropped_items.saturating_add(other.dropped_items);
        self.dropped_bytes = self.dropped_bytes.saturating_add(other.dropped_bytes);
    }

    /// The marker an emission carries for what it left out, naming its items
    /// (`"lines"`, `"events"`): `[...truncated] 12 lines (480 bytes) left
    /// out`.
    pub fn marker(&self, items: &str) -> String {
        format!(
            "{TRUNCATION_MARKER} {} {items} ({} bytes) left out",
            self.dropped_items, self.dropped_bytes
        )
    }
}

impl fmt::Display for Truncation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.marker("items"))
    }
}

/// One item being accumulated a byte at a time, of which at most
/// `max_bytes` bytes are kept: the first ones, and with
/// [`Self::with_tail`] also the last ones. Every byte written is counted, kept
/// or not, so [`Self::is_truncated`] says when the item outgrew the buffer.
///
/// The buffer never allocates more than `max_bytes` for each end it keeps: it
/// grows by doubling, clamped to the cap.
#[derive(Clone, Debug)]
pub struct BoundedBytes {
    /// The item's first bytes: at most `max_bytes`.
    head: Vec<u8>,
    /// With a tail, the item's last bytes after the head: at most
    /// `max_bytes`.
    tail: VecDeque<u8>,
    max_bytes: usize,
    keep_tail: bool,
    /// Bytes written after the head that neither end keeps.
    dropped: u64,
}

impl BoundedBytes {
    /// A buffer that keeps an item's first `max_bytes` bytes (at least one).
    pub fn new(max_bytes: usize) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            max_bytes: max_bytes.max(1),
            keep_tail: false,
            dropped: 0,
        }
    }

    /// A buffer that keeps an item's first `max_bytes` bytes and its last
    /// `max_bytes` bytes: twice `max_bytes` at most.
    pub fn with_tail(max_bytes: usize) -> Self {
        Self {
            keep_tail: true,
            ..Self::new(max_bytes)
        }
    }

    /// The most bytes each end keeps.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Write one byte at the end of the item.
    pub fn push(&mut self, byte: u8) {
        if self.head.len() < self.max_bytes {
            self.reserve_head(1);
            self.head.push(byte);
        } else if self.keep_tail {
            if self.tail.len() == self.max_bytes {
                self.tail.pop_front();
                self.dropped = self.dropped.saturating_add(1);
            } else if self.tail.len() == self.tail.capacity() {
                let target =
                    bounded_growth(self.tail.capacity(), self.tail.len() + 1, self.max_bytes);
                self.tail.reserve_exact(target - self.tail.len());
            }
            self.tail.push_back(byte);
        } else {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Make room for `additional` more head bytes (the caller keeps the head
    /// within `max_bytes`), growing by doubling but never past `max_bytes`.
    fn reserve_head(&mut self, additional: usize) {
        let needed = self.head.len() + additional;
        if needed > self.head.capacity() {
            let target = bounded_growth(self.head.capacity(), needed, self.max_bytes);
            self.head.reserve_exact(target - self.head.len());
        }
    }

    /// Write bytes at the end of the item.
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        let room = self.max_bytes - self.head.len();
        let (into_head, rest) = bytes.split_at(room.min(bytes.len()));
        self.reserve_head(into_head.len());
        self.head.extend_from_slice(into_head);
        if rest.is_empty() {
            return;
        }
        if !self.keep_tail {
            self.dropped = self.dropped.saturating_add(rest.len() as u64);
            return;
        }
        // Only the last `max_bytes` of `rest` can survive in the tail.
        let skip = rest.len().saturating_sub(self.max_bytes);
        self.dropped = self.dropped.saturating_add(skip as u64);
        for &byte in &rest[skip..] {
            self.push(byte);
        }
    }

    /// Remove the item's last byte (a backspace), whether it was kept or
    /// not. Returns whether there was one.
    pub fn pop(&mut self) -> bool {
        if self.tail.pop_back().is_some() {
            return true;
        }
        if self.dropped > 0 {
            self.dropped -= 1;
            return true;
        }
        self.head.pop().is_some()
    }

    /// Forget the item, keeping the allocation (at most the caps).
    pub fn clear(&mut self) {
        self.head.clear();
        self.tail.clear();
        self.dropped = 0;
    }

    /// Whether nothing was written since the buffer was created or cleared.
    pub fn is_empty(&self) -> bool {
        self.head.is_empty()
    }

    /// The bytes the buffer holds (at most twice `max_bytes` with a tail,
    /// `max_bytes` without).
    pub fn len(&self) -> usize {
        self.head.len() + self.tail.len()
    }

    /// The bytes the buffer has allocated: bounded like [`Self::len`].
    pub fn capacity(&self) -> usize {
        self.head.capacity() + self.tail.capacity()
    }

    /// The bytes written since the buffer was created or cleared, kept or
    /// not.
    pub fn written(&self) -> u64 {
        (self.len() as u64).saturating_add(self.dropped)
    }

    /// Whether the item outgrew its first `max_bytes` bytes, so that
    /// [`Self::head`] is not all of it.
    pub fn is_truncated(&self) -> bool {
        self.dropped > 0 || !self.tail.is_empty()
    }

    /// The bytes of the item that no end keeps.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The item's first bytes: all of it unless [`Self::is_truncated`].
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    /// The last `n` bytes the buffer holds (at most `max_bytes`). With a
    /// tail these are the item's last bytes; they skip dropped bytes only
    /// when backspaces have since emptied part of the tail. Without a tail,
    /// once bytes were dropped they are the head's last bytes.
    pub fn last_bytes(&self, n: usize) -> Vec<u8> {
        let n = n.min(self.max_bytes).min(self.len());
        let from_tail = n.min(self.tail.len());
        let from_head = n - from_tail;
        let mut out = Vec::with_capacity(n);
        out.extend_from_slice(&self.head[self.head.len() - from_head..]);
        out.extend(self.tail.iter().skip(self.tail.len() - from_tail));
        out
    }
}

/// Which items an emission keeps once it is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The first items: once one is left out, so is every later one, so the
    /// emission is a prefix and its marker goes last.
    First,
    /// The latest items: an item that does not fit evicts the oldest, so the
    /// emission is a suffix and its marker goes first.
    Last,
}

/// One emission of a scanner: items kept within a [`ScanBudget`]'s item and
/// emission-byte caps, with what was left out counted.
#[derive(Clone, Debug)]
pub struct BoundedItems<T> {
    items: VecDeque<(T, usize)>,
    bytes: usize,
    budget: ScanBudget,
    keep: Keep,
    /// [`Keep::First`]: an item was left out, so every later one is too.
    closed: bool,
    truncation: Truncation,
}

impl<T> BoundedItems<T> {
    /// An empty emission of `budget`.
    pub fn new(budget: ScanBudget, keep: Keep) -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            budget,
            keep,
            closed: false,
            truncation: Truncation::default(),
        }
    }

    /// Offer an item that counts `bytes` bytes. Returns whether the emission
    /// holds it now. With [`Keep::Last`] it always does (unless it alone
    /// exceeds the emission bytes), evicting the oldest items to make room.
    pub fn push(&mut self, item: T, bytes: usize) -> bool {
        match self.keep {
            Keep::First => {
                if !self.would_admit(bytes) {
                    self.closed = true;
                    self.leave_out(bytes);
                    return false;
                }
                self.bytes += bytes;
                self.items.push_back((item, bytes));
                true
            }
            Keep::Last => {
                if bytes > self.budget.max_emission_bytes {
                    self.leave_out(bytes);
                    return false;
                }
                while self.items.len() >= self.budget.max_items
                    || self.bytes + bytes > self.budget.max_emission_bytes
                {
                    let Some((_, evicted)) = self.items.pop_front() else {
                        break;
                    };
                    self.bytes -= evicted;
                    self.leave_out(evicted);
                }
                self.bytes += bytes;
                self.items.push_back((item, bytes));
                true
            }
        }
    }

    /// Whether [`Self::push`] would keep an item of `bytes` bytes without
    /// evicting one: lets a scanner skip building an item it would drop.
    pub fn would_admit(&self, bytes: usize) -> bool {
        !self.closed
            && self.items.len() < self.budget.max_items
            && self.bytes.saturating_add(bytes) <= self.budget.max_emission_bytes
    }

    /// With [`Keep::First`], whether the emission takes no more items.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Count an item the scanner left out without offering it (one it chose
    /// not to build), closing a [`Keep::First`] emission.
    pub fn leave_out(&mut self, bytes: usize) {
        if self.keep == Keep::First {
            self.closed = true;
        }
        self.truncation.dropped_items = self.truncation.dropped_items.saturating_add(1);
        self.truncation.dropped_bytes = self.truncation.dropped_bytes.saturating_add(bytes as u64);
    }

    /// The emission bytes still free.
    pub fn remaining_bytes(&self) -> usize {
        self.budget.max_emission_bytes.saturating_sub(self.bytes)
    }

    /// The items held.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no item is held.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// What was left out so far.
    pub fn truncation(&self) -> Truncation {
        self.truncation
    }

    /// The items held, in order, and what was left out.
    pub fn into_parts(self) -> (Vec<T>, Truncation) {
        (
            self.items.into_iter().map(|(item, _)| item).collect(),
            self.truncation,
        )
    }
}

/// The longest prefix of `bytes` of at most `max_bytes` that does not end
/// inside a UTF-8 sequence: the byte-slice form of cutting a `str` at a char
/// boundary, so a cut never leaves half a character to be decoded as U+FFFD.
pub fn utf8_prefix(bytes: &[u8], max_bytes: usize) -> &[u8] {
    if bytes.len() <= max_bytes {
        return bytes;
    }
    let mut end = max_bytes;
    // A cut inside a sequence lands after its lead byte and before its end:
    // step back over at most three continuation bytes to the lead byte, and
    // cut before it unless the whole sequence fits.
    let mut back = 0;
    while back < 3 && end > back && is_continuation(bytes[end - back - 1]) {
        back += 1;
    }
    if end > back {
        let lead = bytes[end - back - 1];
        let width = utf8_width(lead);
        if width > back + 1 {
            end -= back + 1;
        }
    }
    &bytes[..end]
}

/// The suffix of `bytes` that does not start inside a UTF-8 sequence: skips
/// at most three leading continuation bytes.
pub fn utf8_suffix(bytes: &[u8]) -> &[u8] {
    let skip = bytes.iter().take(3).take_while(|byte| is_continuation(**byte)).count();
    &bytes[skip..]
}

/// The capacity to grow a buffer of `capacity` to so that it holds `needed`
/// bytes: double it (at least 64), but never past `max` (`needed <= max`).
fn bounded_growth(capacity: usize, needed: usize, max: usize) -> usize {
    capacity.saturating_mul(2).max(64).max(needed).min(max)
}

fn is_continuation(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// The length of the UTF-8 sequence `lead` starts; 1 for bytes that start
/// none (ASCII, and invalid bytes, which decode alone).
fn utf8_width(lead: u8) -> usize {
    match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 1,
    }
}

/// Decode at most `max_bytes` bytes of `bytes` as text (invalid UTF-8 is
/// replaced, as [`String::from_utf8_lossy`] does), cutting at a character
/// boundary; a cut text ends in [`TRUNCATION_MARKER`], after one space.
/// Returns the text and whether it was cut.
pub fn decode_cut(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let (mut text, cut) = decode_prefix(bytes, max_bytes);
    if cut {
        mark_cut(&mut text);
    }
    (text, cut)
}

/// [`decode_cut`] without the marker, for a caller that trims the text
/// before marking it: the first at most `max_bytes` bytes of the decoded
/// text, and whether that is not all of it.
pub fn decode_prefix(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let prefix = utf8_prefix(bytes, max_bytes);
    let mut text = String::from_utf8_lossy(prefix).into_owned();
    // Replacement characters make invalid input longer once decoded: cut
    // the decoded text too, so the item keeps at most `max_bytes`.
    let mut cut = prefix.len() < bytes.len();
    if text.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        cut = true;
    }
    (text, cut)
}

/// Cut `text` to at most `max_bytes` bytes at a character boundary, marking
/// it with [`TRUNCATION_MARKER`] when it was cut. Returns whether it was.
pub fn cut_text(text: &mut String, max_bytes: usize) -> bool {
    if text.len() <= max_bytes {
        return false;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    mark_cut(text);
    true
}

/// Append the marker of a cut item: one space (unless the text is empty or
/// ends in whitespace), then [`TRUNCATION_MARKER`].
pub fn mark_cut(text: &mut String) {
    if !text.is_empty() && !text.ends_with(char::is_whitespace) {
        text.push(' ');
    }
    text.push_str(TRUNCATION_MARKER);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_raises_zero_caps_and_fits_an_item_in_an_emission() {
        let budget = ScanBudget::new(0, 0, 0);
        assert_eq!(budget, ScanBudget::new(1, 1, 1));
        let budget = ScanBudget::new(4096, 8, 100);
        assert_eq!(budget.max_emission_bytes, 4096);
    }

    #[test]
    fn bounded_bytes_keeps_the_head_and_counts_the_rest() {
        let mut buffer = BoundedBytes::new(4);
        buffer.extend_from_slice(b"abcdefgh");
        buffer.push(b'i');
        assert_eq!(buffer.head(), b"abcd");
        assert_eq!(buffer.len(), 4);
        assert_eq!(buffer.written(), 9);
        assert_eq!(buffer.dropped(), 5);
        assert!(buffer.is_truncated());
        assert!(buffer.capacity() <= 256);
        // A backspace removes the last byte written, dropped or not.
        for _ in 0..5 {
            assert!(buffer.pop());
        }
        assert!(!buffer.is_truncated());
        assert!(buffer.pop());
        assert_eq!(buffer.head(), b"abc");
        buffer.clear();
        assert!(buffer.is_empty());
        assert!(!buffer.pop());
    }

    #[test]
    fn bounded_bytes_with_tail_keeps_both_ends() {
        let mut buffer = BoundedBytes::with_tail(3);
        for byte in b"0123456789" {
            buffer.push(*byte);
        }
        assert_eq!(buffer.head(), b"012");
        assert_eq!(buffer.last_bytes(3), b"789");
        assert_eq!(buffer.last_bytes(2), b"89");
        assert_eq!(buffer.dropped(), 4);
        assert_eq!(buffer.written(), 10);
        // The same through `extend_from_slice`.
        let mut bulk = BoundedBytes::with_tail(3);
        bulk.extend_from_slice(b"0123456789");
        assert_eq!(bulk.head(), b"012");
        assert_eq!(bulk.last_bytes(3), b"789");
        assert_eq!(bulk.written(), 10);
        // A short item is all head; its last bytes come from the head.
        let mut short = BoundedBytes::with_tail(3);
        short.extend_from_slice(b"ab");
        assert_eq!(short.last_bytes(3), b"ab");
        assert!(!short.is_truncated());
        let mut spanning = BoundedBytes::with_tail(3);
        spanning.extend_from_slice(b"abcd");
        assert_eq!(spanning.last_bytes(3), b"bcd");
        assert!(spanning.is_truncated());
    }

    #[test]
    fn keep_first_is_a_prefix_within_both_caps() {
        let mut emission = ScanBudget::new(4, 3, 10).emission(Keep::First);
        assert!(emission.push("a", 4));
        assert!(emission.push("b", 4));
        // 4 + 4 + 4 > 10: left out, and every later item with it.
        assert!(!emission.push("c", 4));
        assert!(!emission.push("d", 1));
        assert!(emission.is_closed());
        let (items, truncation) = emission.into_parts();
        assert_eq!(items, ["a", "b"]);
        assert_eq!(
            truncation,
            Truncation {
                dropped_items: 2,
                dropped_bytes: 5
            }
        );
        let mut by_count = ScanBudget::new(1, 2, 100).emission(Keep::First);
        for item in 0..5 {
            by_count.push(item, 1);
        }
        assert_eq!(by_count.into_parts().0, [0, 1]);
    }

    #[test]
    fn keep_last_is_a_suffix_within_both_caps() {
        let mut emission = ScanBudget::new(4, 3, 10).emission(Keep::Last);
        // "c" evicts "a" by bytes (4 + 4 + 4 > 10), "e" evicts "b" by count:
        // the length after each push shows which cap made room.
        let pushes = [("a", 4), ("b", 4), ("c", 4), ("d", 1), ("e", 4)];
        for ((item, bytes), held) in pushes.into_iter().zip([1, 2, 2, 3, 3]) {
            assert!(emission.push(item, bytes));
            assert_eq!(emission.len(), held, "after pushing {item:?}");
        }
        let (items, truncation) = emission.into_parts();
        assert_eq!(items, ["c", "d", "e"]);
        assert_eq!(truncation.dropped_items, 2);
        assert_eq!(truncation.dropped_bytes, 8);
        let mut by_count = ScanBudget::new(1, 2, 100).emission(Keep::Last);
        for item in 0..5 {
            by_count.push(item, 1);
        }
        assert_eq!(by_count.into_parts().0, [3, 4]);
        let mut by_bytes = ScanBudget::new(4, 100, 8).emission(Keep::Last);
        for item in 0..5 {
            by_bytes.push(item, 4);
        }
        let (items, truncation) = by_bytes.into_parts();
        assert_eq!(items, [3, 4]);
        assert_eq!(
            (truncation.dropped_items, truncation.dropped_bytes),
            (3, 12)
        );
    }

    #[test]
    fn utf8_cuts_never_split_a_character() {
        let text = "aé€😀".as_bytes(); // 1 + 2 + 3 + 4 bytes
        assert_eq!(utf8_prefix(text, 10), text);
        assert_eq!(utf8_prefix(text, 9), "aé€".as_bytes());
        assert_eq!(utf8_prefix(text, 7), "aé€".as_bytes());
        assert_eq!(utf8_prefix(text, 3), "aé".as_bytes());
        assert_eq!(utf8_prefix(text, 5), "aé".as_bytes());
        assert_eq!(utf8_prefix(text, 2), "a".as_bytes());
        assert_eq!(utf8_prefix(text, 0), b"");
        assert_eq!(utf8_suffix(&text[2..]), "€😀".as_bytes());
        assert_eq!(utf8_suffix(&text[7..]), b"");
        // Invalid bytes are cut like ASCII.
        assert_eq!(utf8_prefix(&[0xff, 0xfe, 0xfd], 2), &[0xff, 0xfe]);
    }

    #[test]
    fn decode_cut_marks_what_it_cut_and_leaves_the_rest() {
        assert_eq!(decode_cut(b"short", 16), ("short".to_string(), false));
        let (text, cut) = decode_cut("aé€".as_bytes(), 4);
        assert!(cut);
        assert_eq!(text, format!("aé {TRUNCATION_MARKER}"));
        // Invalid input grows when decoded; the decoded text is cut too.
        let (text, cut) = decode_cut(&[0xff; 8], 8);
        assert!(cut);
        assert!(text.starts_with("\u{fffd}\u{fffd}"));
        assert!(text.len() <= 8 + 1 + TRUNCATION_MARKER.len());
        let mut owned = "abcdef".to_string();
        assert!(cut_text(&mut owned, 3));
        assert_eq!(owned, format!("abc {TRUNCATION_MARKER}"));
        let mut owned = "abc".to_string();
        assert!(!cut_text(&mut owned, 3));
    }

    #[test]
    fn truncation_marker_names_what_was_left_out() {
        let truncation = Truncation {
            dropped_items: 12,
            dropped_bytes: 480,
        };
        assert_eq!(
            truncation.marker("lines"),
            format!("{TRUNCATION_MARKER} 12 lines (480 bytes) left out")
        );
        let mut total = Truncation::default();
        assert!(!total.is_truncated());
        total.absorb(truncation);
        total.absorb(truncation);
        assert_eq!(total.dropped_items, 24);
    }
}
