// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session watchers' JSONL framing, capped, and their bounded reads of
//! the files an agent writes (SEC-680/SEC-681).
//!
//! Every session watcher reads files the agent controls, outside the agent's
//! sandbox, in the process that records the session. Neither a hostile agent
//! nor a damaged file may make that process buffer without bound, so:
//!
//! - every watcher frames JSONL through the one [`IncrementalJsonlParser`]
//!   here, which keeps at most [`JsonlFramingLimits::max_line_bytes`] of a
//!   line ([`CappedLine`], the bound itself, which other line readers of
//!   agent-controlled bytes reuse). A longer line is skipped, and framing
//!   resumes at the next newline: the watch goes on, and the records after
//!   the line convert as they would have without it. The skipped line is
//!   not lost silently: the watcher counts it as a failed entry, at its
//!   offset ([`IncrementalJsonlParser::counting_skipped_lines_in`]), which
//!   `ah session-file audit` reports with the lines that do not parse;
//! - a watcher that reads more than its live tail (the prefix of a file it
//!   starts at the end of, a document it parses whole, a file it checks
//!   against another store) reads it through [`read_bounded`],
//!   [`read_bounded_blocking`] or [`IncrementalJsonlParser::read_records_from`],
//!   never whole: at most [`JsonlFramingLimits::max_read_bytes`] per read,
//!   and at most [`JsonlFramingLimits::max_session_read_bytes`] of one
//!   session's source in all.
//!
//! The framing is JSON Lines (<https://jsonlines.org/>): one value per line,
//! `\n`-terminated (a `\r` before it is trimmed with the line's white space).

use std::io::Read;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt};
use tracing::{debug, warn};

use super::{EntryParseFailures, jsonl_record_text};

/// The bounds of the session watchers' JSONL framing and reads.
///
/// [`Self::SESSION_WATCHERS`] is what every watcher uses; a test that has to
/// exceed a bound with a small input passes its own to
/// [`IncrementalJsonlParser::with_limits`].
///
/// What each bound costs a session that exceeds it is meant, not a defect:
/// `docs/guides/session-watcher-limits.md` lists it for users. In short, a line past
/// the per-line maximum is skipped and counted as a failed entry; a watch
/// that starts at the end of a file learns only the last
/// [`Self::max_session_read_bytes`] of what came before; a legacy Gemini CLI
/// document past the per-line maximum is not read; and a Goose JSONL file
/// past the per-session budget is not checked against Goose's database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonlFramingLimits {
    /// Per line: the longest line the framing keeps, its `\n` excluded. A
    /// longer line is skipped with a warning and framing resumes after its
    /// newline. A document a watcher parses whole (a legacy Gemini CLI
    /// `session-*.json`, a MiniMax Code `manifest.json`) is one record, and
    /// is bounded by this too ([`read_bounded`]).
    pub max_line_bytes: usize,
    /// Per read: the most bytes one read of a session's source takes. The
    /// live tails read 8 KiB to 1 MiB at a time; the bounded reads of this
    /// module never read more than this at once.
    pub max_read_bytes: usize,
    /// Per session: the most bytes of one session's source a watcher reads
    /// outside its live tail. A watch that starts at the end of a file
    /// learns the records of only this much of the prefix (the end of it);
    /// a check that has to read a whole file refuses a longer one.
    pub max_session_read_bytes: u64,
    /// Per record: the most memory parsing one record into a
    /// `serde_json::Value` may take, as [`json_parse_cost`] estimates it
    /// before the parse. A record estimated above it is not parsed: it is
    /// skipped and counted as a failed entry, like a line past
    /// [`Self::max_line_bytes`] (SEC-681).
    ///
    /// The per-line maximum bounds a record's text, not what parsing it
    /// takes: a valid 32 MiB line of small values (`[0,0,…]`,
    /// `[{"a":0},…]`) parses into 0.5 GiB to 2.7 GiB of value nodes.
    pub max_parse_bytes: u64,
}

impl JsonlFramingLimits {
    /// The limits every session watcher frames and reads with: 32 MiB per
    /// line, 1 MiB per read, 256 MiB per session outside the live tail, and
    /// 256 MiB of estimated memory to parse one record.
    ///
    /// The values are the owner's to confirm (SEC-680/SEC-681): they were chosen
    /// to sit far above any session met in use, not measured against a
    /// fleet's sessions. The live tail itself has no total: a watch reads
    /// an append-only file for as long as the agent writes it, and frames
    /// it in memory bounded by the per-line maximum, not by the file.
    ///
    /// No record an agent writes in ordinary use comes near 32 MiB: the
    /// largest the watchers' tests have met are Codex `item_completed`
    /// records of a few megabytes (see `parse_new_content`'s notes), and a
    /// Claude Code record holds one message, which the Messages API caps at
    /// 32 MB per request. A legacy Gemini CLI document is one such record.
    ///
    /// The parse budget (SEC-681) is 256 MiB, eight times the longest line: a
    /// record of text, which is what agents write (messages, tool output,
    /// base64 images), is estimated at about its own size and parses well
    /// within it, and a record dense with small values, which no agent
    /// writes, is refused instead of taking up to 85 times its size. The
    /// estimate counts each value at twice the slot it takes, so a record
    /// is refused only when its parse would really take more than about
    /// half the budget, 128 MiB: [`json_parse_cost`] has the arithmetic.
    pub const SESSION_WATCHERS: Self = Self {
        max_line_bytes: 32 * 1024 * 1024,
        max_read_bytes: 1024 * 1024,
        max_session_read_bytes: 256 * 1024 * 1024,
        max_parse_bytes: 256 * 1024 * 1024,
    };
}

impl Default for JsonlFramingLimits {
    fn default() -> Self {
        Self::SESSION_WATCHERS
    }
}

/// A line kept up to a maximum length: the one bound of the session
/// watchers' framing. [`IncrementalJsonlParser`] keeps its partial line in
/// one, and so can any other reader of agent-controlled bytes that collects
/// a line at a time (a scanner of terminal output, say).
///
/// Once more than the maximum has arrived, the line is dropped: its bytes are
/// let go, and the rest of it is refused until the reader ends the line
/// ([`Self::end_line`], [`Self::clear`]). The next line starts empty, so a
/// reader resynchronises at its own line terminator.
#[derive(Debug)]
pub struct CappedLine {
    bytes: Vec<u8>,
    max_bytes: usize,
    /// Capacity kept between lines; a longer line's memory is given back.
    retained_capacity: usize,
    dropped: bool,
}

impl CappedLine {
    /// A line of at most `max_bytes`, which keeps no more than `max_bytes`
    /// (and no more than 64 KiB) of capacity between lines.
    pub fn new(max_bytes: usize) -> Self {
        Self::with_retained_capacity(max_bytes, max_bytes.min(64 * 1024))
    }

    /// A line of at most `max_bytes`, which keeps no more than
    /// `retained_capacity` of capacity between lines.
    pub fn with_retained_capacity(max_bytes: usize, retained_capacity: usize) -> Self {
        Self {
            bytes: Vec::new(),
            max_bytes,
            retained_capacity,
            dropped: false,
        }
    }

    /// The longest line kept.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Add `bytes` to the line. `false` when the line is dropped: now,
    /// because it would grow past the maximum, or already.
    pub fn extend(&mut self, bytes: &[u8]) -> bool {
        if self.dropped {
            return false;
        }
        if self.bytes.len().saturating_add(bytes.len()) > self.max_bytes {
            self.drop_line();
            return false;
        }
        self.bytes.extend_from_slice(bytes);
        true
    }

    /// Add one byte to the line ([`Self::extend`]).
    pub fn push(&mut self, byte: u8) -> bool {
        self.extend(std::slice::from_ref(&byte))
    }

    /// Drop the line: let its bytes go and refuse the rest of it.
    pub fn drop_line(&mut self) {
        self.release();
        self.dropped = true;
    }

    /// Whether the line is dropped.
    pub fn is_dropped(&self) -> bool {
        self.dropped
    }

    /// The line kept so far: empty once dropped.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The length of the line kept so far.
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing of the line is kept.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// End the line: its bytes, or `None` when it was dropped. The next
    /// line starts empty.
    pub fn end_line(&mut self) -> Option<Vec<u8>> {
        if std::mem::replace(&mut self.dropped, false) {
            return None;
        }
        Some(std::mem::take(&mut self.bytes))
    }

    /// Forget the line, dropped or not: the next byte starts a new one.
    pub fn clear(&mut self) {
        self.release();
        self.dropped = false;
    }

    fn release(&mut self) {
        if self.bytes.capacity() > self.retained_capacity {
            self.bytes = Vec::new();
        } else {
            self.bytes.clear();
        }
    }
}

/// Why [`IncrementalJsonlParser`] skipped a line: the failure a watcher
/// counts it as. It names sizes only, never the line's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverLongLine {
    /// How much of the line had been seen when it went past the limit.
    bytes_seen: usize,
    /// The limit ([`JsonlFramingLimits::max_line_bytes`]).
    max_line_bytes: usize,
}

impl std::fmt::Display for OverLongLine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "skipping a JSONL line longer than the {} bytes a line may hold ({} bytes \
             seen); framing resumes at its newline",
            self.max_line_bytes, self.bytes_seen
        )
    }
}

/// Why a record was not parsed: parsing it would take more memory than
/// [`JsonlFramingLimits::max_parse_bytes`] allows, as [`json_parse_cost`]
/// estimates it. It names sizes only, never the record's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CostlyRecord {
    /// The record's length.
    pub record_bytes: usize,
    /// The estimate, as far as it was counted: the scan stops once it is
    /// over the budget.
    pub estimated_parse_bytes: u64,
    /// The budget ([`JsonlFramingLimits::max_parse_bytes`]).
    pub max_parse_bytes: u64,
}

impl std::fmt::Display for CostlyRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "skipping a record of {} bytes whose parse would take more than the {} bytes a \
             record's parse may take (estimated at {} bytes or more)",
            self.record_bytes, self.max_parse_bytes, self.estimated_parse_bytes
        )
    }
}

impl std::error::Error for CostlyRecord {}

/// What [`IncrementalJsonlParser::read_records_from`] read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedRead {
    /// The bytes read and framed.
    pub bytes: u64,
    /// Whether the source ended within the budget. `false` when the budget
    /// was spent with more of the source left: what follows was not read.
    pub reached_end: bool,
}

/// Incremental JSONL parser for append-only session files, with a bounded
/// line buffer.
///
/// This struct handles the incremental parsing of JSONL files where new
/// lines are appended over time. It tracks the current file position and
/// only parses newly added content. It buffers the line a read ends inside
/// until a later read brings its newline, but never more than
/// [`JsonlFramingLimits::max_line_bytes`] of it ([`CappedLine`]): a longer
/// line is skipped, with one warning, and the bytes up to its newline are
/// passed over without being kept. A watcher counts each skipped line as a
/// failed entry ([`Self::counting_skipped_lines_in`]).
#[derive(Debug)]
pub struct IncrementalJsonlParser {
    /// Current byte offset in the file
    offset: u64,
    /// The offset of the first byte of the line being read: buffered,
    /// passed over, or not begun (then [`Self::offset`]).
    line_start: u64,
    /// Raw bytes for an incomplete line (partial JSON that spans reads).
    ///
    /// Keeping this buffer as bytes is important because an append/read
    /// boundary may fall inside a multi-byte UTF-8 code point. Decoding only
    /// after the terminating newline arrives preserves the original text.
    /// Dropped while a line is passed over.
    line: CappedLine,
    /// Whether the line being passed over is the rest of a line a read
    /// started inside ([`Self::resync_at_next_line`]) rather than an
    /// over-long one: it is neither warned about nor counted.
    resyncing: bool,
    /// The bounds this parser frames with.
    limits: JsonlFramingLimits,
    /// Lines skipped for being longer than the per-line maximum.
    skipped_lines: u64,
    /// Where each skipped line is counted as a failed entry, and the name of
    /// the watcher it is counted for
    /// ([`Self::counting_skipped_lines_in`]).
    skipped_line_failures: Option<(Arc<EntryParseFailures>, &'static str)>,
    /// Bytes the newline search has examined so far, so that a test can bound
    /// the framing's work by the input's size.
    #[cfg(test)]
    newline_scan_bytes: u64,
    /// The most bytes the line buffer has held, so that a test can bound the
    /// framing's memory by the per-line maximum.
    #[cfg(test)]
    peak_buffered_bytes: usize,
}

impl IncrementalJsonlParser {
    /// Create a new incremental parser starting at the given offset, with
    /// the session watchers' limits ([`JsonlFramingLimits::SESSION_WATCHERS`]).
    pub fn new(start_offset: u64) -> Self {
        Self::with_limits(start_offset, JsonlFramingLimits::SESSION_WATCHERS)
    }

    /// Create a new incremental parser starting at the given offset, with
    /// `limits`.
    pub fn with_limits(start_offset: u64, limits: JsonlFramingLimits) -> Self {
        Self {
            offset: start_offset,
            line_start: start_offset,
            line: CappedLine::with_retained_capacity(limits.max_line_bytes, limits.max_read_bytes),
            resyncing: false,
            limits,
            skipped_lines: 0,
            skipped_line_failures: None,
            #[cfg(test)]
            newline_scan_bytes: 0,
            #[cfg(test)]
            peak_buffered_bytes: 0,
        }
    }

    /// Count each line this parser skips for being longer than
    /// [`JsonlFramingLimits::max_line_bytes`] as a failed entry of `watcher`
    /// in `failures`, at the line's offset, instead of only warning about it.
    ///
    /// A watcher passes the counter its
    /// [`SessionFileWatcher::entry_parse_failures`](super::SessionFileWatcher::entry_parse_failures)
    /// returns, so that a reader that accounts for every record of a file
    /// (`ah session-file audit`, `specs/Fleet-Session-Archive.md` §6) reports
    /// the skipped line as a record the watcher rejected: skipping it
    /// silently would hide the loss. The rest of a line a read started inside
    /// ([`Self::resync_at_next_line`]) is not a record of this read, and is
    /// not counted.
    #[must_use]
    pub fn counting_skipped_lines_in(
        mut self,
        failures: Arc<EntryParseFailures>,
        watcher: &'static str,
    ) -> Self {
        self.skipped_line_failures = Some((failures, watcher));
        self
    }

    /// The bounds this parser frames with.
    pub fn limits(&self) -> JsonlFramingLimits {
        self.limits
    }

    /// Bytes the newline search has examined since the parser was created.
    #[cfg(test)]
    pub(crate) fn newline_scan_bytes(&self) -> u64 {
        self.newline_scan_bytes
    }

    /// The most bytes the line buffer has held since the parser was created.
    #[cfg(test)]
    pub(crate) fn peak_buffered_bytes(&self) -> usize {
        self.peak_buffered_bytes
    }

    /// Get the current file offset.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// How many lines this parser skipped for being longer than
    /// [`JsonlFramingLimits::max_line_bytes`] (a line still being skipped
    /// included), or for a parse that would cost more than
    /// [`JsonlFramingLimits::max_parse_bytes`].
    pub fn skipped_lines(&self) -> u64 {
        self.skipped_lines
    }

    /// Parse new content and extract complete JSON lines.
    ///
    /// This method handles partial lines that may span multiple reads.
    /// It returns the (line_start_offset, json_string) pairs of the complete
    /// lines, each trimmed ([`jsonl_record_text`]); blank lines are left out,
    /// and so is a line longer than [`JsonlFramingLimits::max_line_bytes`],
    /// which is warned about once and passed over up to its newline.
    ///
    /// # Arguments
    ///
    /// * `content` - New content to parse (bytes read from the file)
    pub fn parse_new_content(&mut self, content: &[u8]) -> Vec<(u64, String)> {
        let mut results = Vec::new();
        let content_start = self.offset;
        self.offset += content.len() as u64;
        // Only the new bytes are searched: the buffered partial line holds no
        // newline, since every call consumes the buffer up to its last one.
        // Searching the whole partial line again on every read made a record
        // that arrives over `k` reads cost `k²/2` reads' worth of scanning: a
        // Codex `item_completed` record of 2.4 MB, read 8 KiB at a time,
        // scanned 350 MB, and one 467 MB rollout of such records 6.4 GB,
        // enough to exceed the import audit's per-file limit.
        //
        // A newline terminates the entire JSON record, so decoding only then
        // cannot mistake a valid UTF-8 prefix for malformed input merely
        // because a previous file read ended in the middle of a code point.
        let mut from = 0;
        loop {
            let newline = self.find_newline(content, from);
            let piece = &content[from..newline.unwrap_or(content.len())];
            let Some(newline) = newline else {
                if !piece.is_empty() {
                    self.keep(piece);
                }
                break;
            };
            let framed = if self.line.is_dropped() {
                self.end_skipped_line(content_start + newline as u64);
                Framed::Kept
            } else if self.line.is_empty() && piece.len() <= self.limits.max_line_bytes {
                // The common case: a whole line within one read, framed
                // where it lies.
                push_record(
                    &mut results,
                    self.line_start,
                    piece,
                    &self.limits,
                    self.skipped_line_failures.as_ref(),
                )
            } else if self.keep(piece) {
                push_record(
                    &mut results,
                    self.line_start,
                    self.line.as_bytes(),
                    &self.limits,
                    self.skipped_line_failures.as_ref(),
                )
            } else {
                Framed::Kept
            };
            if framed == Framed::TooCostly {
                self.skipped_lines += 1;
            }
            self.line.clear();
            self.resyncing = false;
            from = newline + 1;
            self.line_start = content_start + from as u64;
        }
        results
    }

    /// Add `piece` to the line being read, unless it is being passed over.
    /// `false` when the line is passed over: from before, or from now on,
    /// because `piece` takes it past the limit (warned about and counted).
    fn keep(&mut self, piece: &[u8]) -> bool {
        if self.line.is_dropped() {
            return false;
        }
        let seen = self.line.len() + piece.len();
        if self.line.extend(piece) {
            #[cfg(test)]
            {
                self.peak_buffered_bytes = self.peak_buffered_bytes.max(self.line.len());
            }
            return true;
        }
        // Past the limit: the line is let go, and its bytes up to the
        // newline are passed over, so the memory it takes is a read's, not
        // the line's.
        self.skipped_lines += 1;
        let error = OverLongLine {
            bytes_seen: seen,
            max_line_bytes: self.limits.max_line_bytes,
        };
        match &self.skipped_line_failures {
            // Counted, and warned about unless the counter is quiet.
            Some((failures, watcher)) => failures.record(watcher, Some(self.line_start), &error),
            None => warn!(
                line_offset = self.line_start,
                bytes_seen = seen,
                max_line_bytes = self.limits.max_line_bytes,
                "session watcher: {error}"
            ),
        }
        false
    }

    /// The index of the first newline in `content` at or after `from`.
    fn find_newline(&mut self, content: &[u8], from: usize) -> Option<usize> {
        let rest = &content[from..];
        // `contains` on bytes is core's word-at-a-time `memchr`, so a read
        // with no newline in it (most of a long or skipped line) is passed
        // over without a byte-by-byte search.
        let found = if rest.contains(&b'\n') {
            rest.iter().position(|byte| *byte == b'\n')
        } else {
            None
        };
        #[cfg(test)]
        {
            self.newline_scan_bytes +=
                found.map_or(content.len() - from, |position| position + 1) as u64;
        }
        found.map(|position| from + position)
    }

    /// The line being passed over ended with the newline at
    /// `newline_offset`.
    fn end_skipped_line(&self, newline_offset: u64) {
        if !self.resyncing {
            debug!(
                line_offset = self.line_start,
                line_bytes = newline_offset - self.line_start,
                "session watcher: skipped an over-long JSONL line"
            );
        }
    }

    /// Frame nothing until the next newline: the parser's next byte may be
    /// inside a line, which a read that starts there must not take for a
    /// record of its own. Drops any buffered partial line.
    pub fn resync_at_next_line(&mut self) {
        self.line.drop_line();
        self.resyncing = true;
        self.line_start = self.offset;
    }

    /// Clear the parser state and reset to a new offset.
    pub fn reset(&mut self, new_offset: u64) {
        self.offset = new_offset;
        self.line_start = new_offset;
        self.line.clear();
        self.resyncing = false;
    }

    /// Check if there's a partial line buffered, or one being passed over.
    pub fn has_partial_line(&self) -> bool {
        !self.line.is_empty() || self.line.is_dropped()
    }

    /// The offset just past the last complete line: [`Self::offset`] less the
    /// buffered partial line, or the start of a line being passed over. A
    /// reader whose progress marker must not count bytes it has not turned
    /// into records yet reports this one.
    pub fn complete_offset(&self) -> u64 {
        self.line_start
    }

    /// Take the buffered partial line, with its offset, when it is already a
    /// complete JSON value: the last record of a file written whole without a
    /// trailing newline (Cursor's agent transcripts are, `crate::cursor_session`).
    ///
    /// A JSON value that parses cannot grow into another record without a
    /// newline first, so taking it never splits a record a writer is still
    /// appending; the newline that may follow it later yields an empty line,
    /// which [`Self::parse_new_content`] skips. A partial line that does not
    /// parse (a record still being written) stays buffered, and a line being
    /// passed over is never a record.
    pub fn take_complete_partial_line(&mut self) -> Option<(u64, String)> {
        if self.line.is_dropped() {
            return None;
        }
        let start = self.line_start;
        let line = String::from_utf8_lossy(self.line.as_bytes());
        let trimmed = jsonl_record_text(&line, start);
        // A partial line too costly to parse is not parsed to learn whether
        // it is complete: it stays buffered, and once its newline comes it is
        // skipped as too costly ([`push_record`]). Parsing it on every poll
        // would cost what the parse budget forbids, again and again.
        if trimmed.is_empty()
            || check_parse_cost(trimmed.as_bytes(), &self.limits).is_err()
            || serde_json::from_str::<serde_json::Value>(trimmed).is_err()
        {
            return None;
        }
        let record = trimmed.to_string();
        self.line.clear();
        self.line_start = self.offset;
        Some((start, record))
    }

    /// Read `source` from where it stands, up to its end or for at most
    /// `budget` bytes, in reads of at most [`JsonlFramingLimits::max_read_bytes`],
    /// and hand each complete record to `on_record`. The parser's offset must
    /// be the source's position. A record the budget cuts off stays
    /// buffered ([`Self::has_partial_line`]).
    ///
    /// # Errors
    ///
    /// The first read error, after the records read before it were handed on.
    ///
    /// When the budget is spent, one more byte is read to learn whether the
    /// source goes on ([`BoundedRead::reached_end`]); it is not framed, and
    /// the source is left past it.
    pub async fn read_records_from<R>(
        &mut self,
        source: &mut R,
        budget: u64,
        mut on_record: impl FnMut(u64, String),
    ) -> std::io::Result<BoundedRead>
    where
        R: AsyncRead + Unpin + ?Sized,
    {
        let mut buffer = vec![0_u8; self.read_size(budget)];
        let mut read = 0_u64;
        while read < budget {
            let want = chunk_len(buffer.len(), budget - read);
            let got = source.read(&mut buffer[..want]).await?;
            if got == 0 {
                return Ok(BoundedRead {
                    bytes: read,
                    reached_end: true,
                });
            }
            read += got as u64;
            for (offset, record) in self.parse_new_content(&buffer[..got]) {
                on_record(offset, record);
            }
        }
        let more = source.read(&mut buffer[..1]).await? != 0;
        Ok(BoundedRead {
            bytes: read,
            reached_end: !more,
        })
    }

    /// [`Self::read_records_from`] for a blocking reader.
    ///
    /// # Errors
    ///
    /// The first read error, after the records read before it were handed on.
    pub fn read_records_from_blocking<R>(
        &mut self,
        source: &mut R,
        budget: u64,
        mut on_record: impl FnMut(u64, String),
    ) -> std::io::Result<BoundedRead>
    where
        R: Read + ?Sized,
    {
        let mut buffer = vec![0_u8; self.read_size(budget)];
        let mut read = 0_u64;
        while read < budget {
            let want = chunk_len(buffer.len(), budget - read);
            let got = match source.read(&mut buffer[..want]) {
                Ok(got) => got,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if got == 0 {
                return Ok(BoundedRead {
                    bytes: read,
                    reached_end: true,
                });
            }
            read += got as u64;
            for (offset, record) in self.parse_new_content(&buffer[..got]) {
                on_record(offset, record);
            }
        }
        let mut probe = [0_u8; 1];
        let more = loop {
            match source.read(&mut probe) {
                Ok(got) => break got != 0,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        };
        Ok(BoundedRead {
            bytes: read,
            reached_end: !more,
        })
    }

    /// The buffer size for a bounded read of `budget` bytes: one read's
    /// worth at most, and at least one byte (the end-of-source probe).
    fn read_size(&self, budget: u64) -> usize {
        chunk_len(self.limits.max_read_bytes.max(1), budget).max(1)
    }
}

/// `capacity`, or `remaining` when that is smaller.
fn chunk_len(capacity: usize, remaining: u64) -> usize {
    usize::try_from(remaining).map_or(capacity, |remaining| capacity.min(remaining))
}

/// What [`push_record`] did with a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framed {
    /// Pushed as a record, or left out as blank.
    Kept,
    /// Skipped: parsing it would cost more than the budget.
    TooCostly,
}

/// Push the record on `line`, which starts at `line_offset`, unless it is
/// blank, or parsing it would take more than `limits` allow
/// ([`check_parse_cost`]): that line is skipped, and counted as a failed
/// entry in `failures` when the parser counts its skipped lines (warned
/// about otherwise), so that the watcher never parses it.
fn push_record(
    results: &mut Vec<(u64, String)>,
    line_offset: u64,
    line: &[u8],
    limits: &JsonlFramingLimits,
    failures: Option<&(Arc<EntryParseFailures>, &'static str)>,
) -> Framed {
    let line = String::from_utf8_lossy(line);
    let trimmed = jsonl_record_text(&line, line_offset);
    if trimmed.is_empty() {
        return Framed::Kept;
    }
    if let Err(error) = check_parse_cost(trimmed.as_bytes(), limits) {
        match failures {
            Some((failures, watcher)) => failures.record(watcher, Some(line_offset), &error),
            None => warn!(line_offset, "session watcher: {error}"),
        }
        return Framed::TooCostly;
    }
    results.push((line_offset, trimmed.to_string()));
    Framed::Kept
}

/// What a `serde_json::Value` slot takes, at most, while a document is
/// parsed: the 32-byte value itself (`size_of::<serde_json::Value>()` on a
/// 64-bit target), twice over, since a `Vec<Value>` grows by doubling and
/// holds its old buffer while it moves to the new one. A map entry takes
/// about as much: its key's `String` (24 bytes) and its value (32).
const PARSE_COST_PER_VALUE: u64 = 64;

/// What a JSON object takes, at most, beyond its entries: `serde_json`'s
/// `Map` is a `BTreeMap<String, Value>` (an `IndexMap` with the
/// `preserve_order` feature), which allocates a whole node for its first
/// entry: a leaf of 11 keys and 11 values, 11 × (24 + 32) bytes and a
/// header, 628 bytes, which the allocator rounds up.
const PARSE_COST_PER_OBJECT: u64 = 640;

/// What a JSON string takes beyond its bytes: its smallest heap
/// allocation (glibc's smallest chunk is 32 bytes). Its bytes are counted
/// with the record's: an unescaped string is never longer than its text.
const PARSE_COST_PER_STRING: u64 = 32;

/// An upper estimate of the memory parsing `text` into a
/// `serde_json::Value` takes, counted without parsing it, in one pass: the
/// text's length (what its strings decode to, at most), and for each value
/// and object the slots and nodes above. Counting stops once the estimate
/// passes `stop_above`, so a record far over a budget costs no more to
/// refuse than one just over it.
///
/// It reads the text as JSON's grammar does (RFC 8259,
/// <https://www.rfc-editor.org/rfc/rfc8259>): a `,`, `:`, `[` or `{` outside
/// a string starts a value, an entry or a container, and a string runs to
/// its first unescaped `"`. Text that is not JSON gets an estimate too, and
/// fails its parse cheaply anyway.
///
/// Compared with what parsing takes (`serde_json` 1.x, a 64-bit target):
/// a 32 MiB line of text (a tool's output, a base64 image) is estimated at
/// 32 MiB; the same line as `[0,0,…]` (16 Mi values: a 512 MiB `Vec`,
/// 768 MiB while it last doubles) at about 1 GiB, and as `[{"a":0},…]`
/// (4 Mi objects of a 640-byte node each: about 2.7 GiB) at about 3.2 GiB.
pub fn json_parse_cost(text: &[u8], stop_above: u64) -> u64 {
    let mut cost = text.len() as u64;
    let mut in_string = false;
    let mut escaped = false;
    for &byte in text {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        cost += match byte {
            b'"' => {
                in_string = true;
                PARSE_COST_PER_STRING
            }
            b'{' => PARSE_COST_PER_OBJECT,
            b'[' | b',' | b':' => PARSE_COST_PER_VALUE,
            _ => continue,
        };
        if cost > stop_above {
            break;
        }
    }
    cost
}

/// `Ok` when parsing `text` takes no more than `limits` allow
/// ([`JsonlFramingLimits::max_parse_bytes`], estimated by
/// [`json_parse_cost`]); the error otherwise, which a watcher counts as a
/// failed entry. Every reader of an agent's records checks a record with
/// this before it parses it: the framing does for each JSONL line, and a
/// watcher does for a document it reads whole or a value it fetches from a
/// store.
///
/// # Errors
///
/// [`CostlyRecord`] when the estimate is over the budget.
pub fn check_parse_cost(text: &[u8], limits: &JsonlFramingLimits) -> Result<(), CostlyRecord> {
    let estimate = json_parse_cost(text, limits.max_parse_bytes);
    if estimate <= limits.max_parse_bytes {
        return Ok(());
    }
    Err(CostlyRecord {
        record_bytes: text.len(),
        estimated_parse_bytes: estimate,
        max_parse_bytes: limits.max_parse_bytes,
    })
}

/// Parse `text`, a JSON document an agent wrote inside a string of one of
/// its records (tool arguments, a tool's input or result), as `T`: `None`
/// when it is not JSON of that shape, or when parsing it would cost more
/// than a record's parse may ([`check_parse_cost`] with
/// [`JsonlFramingLimits::SESSION_WATCHERS`], SEC-681).
///
/// The cost check of the record that carries the string counts the string
/// as its length, since a string decodes into no more than its bytes; the
/// document inside it is parsed only here, so it is checked here. Callers
/// keep the text as it is when this gives `None`, as they keep text that is
/// not JSON.
pub fn parse_embedded_json<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
    parse_json_checked(text.as_bytes())
}

/// Parse `bytes`, a JSON document a watcher read whole (a store value, a
/// file, a document nested in a record), as `T`: `None` when it is not JSON
/// of that shape, or when parsing it would cost more than a record's parse
/// may ([`check_parse_cost`] with [`JsonlFramingLimits::SESSION_WATCHERS`],
/// SEC-681). A caller treats `None` as it treats a document it cannot
/// decode.
pub fn parse_json_checked<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    check_parse_cost(bytes, &JsonlFramingLimits::SESSION_WATCHERS).ok()?;
    serde_json::from_slice(bytes).ok()
}

/// The first byte a watch that starts at `end` of a file reads the file's
/// records from, to learn them without forwarding them: the last
/// [`JsonlFramingLimits::max_session_read_bytes`] of the prefix, and one byte
/// before them, so that a line starting exactly there is kept
/// ([`IncrementalJsonlParser::resync_at_next_line`] passes over the line the
/// read starts in, up to and including its newline).
pub fn prefix_seed_start(end: u64, limits: &JsonlFramingLimits) -> u64 {
    end.saturating_sub(limits.max_session_read_bytes).saturating_sub(1)
}

/// Open `path`, a file an agent writes, to read it: only when it is one
/// regular file, never through a symlink, never a FIFO, a device, a
/// directory or a hard link, and without blocking on a FIFO swapped in
/// while it is opened (SEC-681). It is the crate's
/// `open_native_regular_file` (`recorder_ingest.rs`), which the recorder's
/// discovery opens the same files with.
///
/// A watcher runs outside the agent's sandbox: a symlink the agent plants
/// in its session directory must not make the watcher read a file the
/// agent cannot (a key, another session), and a FIFO must not hang it.
///
/// # Errors
///
/// The `lstat` or the `open` failed (`NotFound` for a file not written
/// yet), or the path is not one regular file (`InvalidInput`).
pub fn open_session_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    super::recorder_ingest::open_native_regular_file_checked(path).map(|(file, _)| file)
}

/// [`open_session_file`] for an async reader: the checks and the open run
/// on the blocking pool, as `tokio::fs::File::open`'s do.
///
/// # Errors
///
/// As [`open_session_file`]'s.
pub async fn open_session_file_async(path: &std::path::Path) -> std::io::Result<tokio::fs::File> {
    let path = path.to_path_buf();
    let file = tokio::task::spawn_blocking(move || open_session_file(&path))
        .await
        .map_err(std::io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// Read `path` whole when it holds at most `limit` bytes: `Ok(None)` when it
/// holds more. Never reads more than `limit + 1` bytes, whatever the file's
/// metadata says, in reads of the file system's choosing. The file is
/// opened with [`open_session_file_async`].
///
/// # Errors
///
/// The file cannot be opened or read.
pub async fn read_bounded(path: &std::path::Path, limit: u64) -> std::io::Result<Option<Vec<u8>>> {
    let file = open_session_file_async(path).await?;
    let hint = file.metadata().await.map_or(0, |metadata| metadata.len());
    if hint > limit {
        // Already longer than the limit: not read at all.
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(bounded_capacity(hint, limit));
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes).await?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// [`read_bounded`], blocking: the file is opened with
/// [`open_session_file`].
///
/// # Errors
///
/// The file cannot be opened or read.
pub fn read_bounded_blocking(
    path: &std::path::Path,
    limit: u64,
) -> std::io::Result<Option<Vec<u8>>> {
    let file = open_session_file(path)?;
    let hint = file.metadata().map_or(0, |metadata| metadata.len());
    if hint > limit {
        // Already longer than the limit: not read at all.
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(bounded_capacity(hint, limit));
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// The capacity to read a file of `len` bytes (its metadata's word, which a
/// growing or lying file need not keep) into, when at most `limit + 1` bytes
/// of it are read.
fn bounded_capacity(len: u64, limit: u64) -> usize {
    chunk_len(usize::MAX, len.min(limit.saturating_add(1)))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    use super::*;

    /// A log file of its own for one test, under the crate's
    /// `target/test-logs`; the assertions name it, with its size, on failure.
    fn test_log(name: &str) -> PathBuf {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/session-watchers-capped-framing");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let path = directory.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "capped JSONL framing test log\n").expect("create the test log");
        path
    }

    /// `log` and its size, for an assertion message.
    fn hint(log: &Path) -> String {
        let size = std::fs::metadata(log).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", log.display())
    }

    /// Append `line` to `log`.
    fn note(log: &Path, line: &str) {
        let mut file =
            std::fs::OpenOptions::new().append(true).open(log).expect("open the test log");
        writeln!(file, "{line}").expect("write the test log");
    }

    /// Limits small enough for a test to exceed with a few bytes.
    fn small(max_line_bytes: usize) -> JsonlFramingLimits {
        JsonlFramingLimits {
            max_line_bytes,
            max_read_bytes: 16,
            max_session_read_bytes: 1024,
            max_parse_bytes: u64::MAX,
        }
    }

    /// Feed `input` to `parser` in reads of `chunk` bytes, as a watcher does.
    fn parse_in_chunks(
        parser: &mut IncrementalJsonlParser,
        input: &[u8],
        chunk: usize,
    ) -> Vec<(u64, String)> {
        let mut results = Vec::new();
        for piece in input.chunks(chunk) {
            results.extend(parser.parse_new_content(piece));
        }
        results
    }

    /// A capped line keeps up to its maximum, drops the whole line past it
    /// (letting its memory go), refuses the rest of it until it ends, and
    /// starts the next one empty.
    #[test]
    #[serial_test::parallel(env)]
    fn a_capped_line_drops_a_line_past_its_maximum_until_the_line_ends() {
        let mut line = CappedLine::new(4);
        assert!(line.extend(b"ab"));
        assert!(line.push(b'c'));
        assert!(line.push(b'd'));
        assert_eq!(line.as_bytes(), b"abcd");
        assert_eq!(line.end_line(), Some(b"abcd".to_vec()));
        assert!(line.is_empty());

        assert!(line.extend(b"abc"));
        assert!(!line.extend(b"de"), "past the maximum");
        assert!(line.is_dropped());
        assert!(line.is_empty(), "a dropped line's bytes are let go");
        assert!(!line.push(b'f'), "the rest of a dropped line is refused");
        assert_eq!(line.end_line(), None);
        assert!(line.push(b'g'), "the next line starts empty");
        assert_eq!(line.end_line(), Some(b"g".to_vec()));

        let mut big = CappedLine::with_retained_capacity(1 << 20, 16);
        assert!(big.extend(&[b'x'; 1000]));
        big.clear();
        assert!(
            big.bytes.capacity() <= 16,
            "a long line's memory is given back"
        );
        assert!(!big.is_dropped());
    }

    /// A line longer than the limit is skipped, whatever the read size, and
    /// the records around it frame as they would without it, at their own
    /// offsets; the line buffer never holds more than the limit; a line of
    /// exactly the limit is kept.
    #[test]
    #[serial_test::parallel(env)]
    fn an_over_long_line_is_skipped_and_framing_resumes_at_its_newline() {
        let log = test_log("over-long-line");
        let limit = 32;
        let exact = format!("{{\"k\":\"{}\"}}", "x".repeat(limit - 8));
        assert_eq!(exact.len(), limit);
        let over = format!("{{\"k\":\"{}\"}}", "y".repeat(limit - 7));
        assert_eq!(over.len(), limit + 1);
        let mut input = Vec::new();
        input.extend_from_slice(b"{\"a\":1}\n");
        input.extend_from_slice(over.as_bytes());
        input.extend_from_slice(b"\n");
        input.extend_from_slice(exact.as_bytes());
        input.extend_from_slice(b"\n");
        input.extend_from_slice(&[b'z'; 1000]);
        input.extend_from_slice(b"\n{\"b\":2}\n");
        let b_offset = (input.len() - b"{\"b\":2}\n".len()) as u64;
        let exact_offset = (8 + over.len() + 1) as u64;
        let z_offset = exact_offset + exact.len() as u64 + 1;
        let expected = vec![
            (0, "{\"a\":1}".to_string()),
            (exact_offset, exact.clone()),
            (b_offset, "{\"b\":2}".to_string()),
        ];
        for chunk in (1..=70).chain([999, 1000, 1001, input.len()]) {
            let failures = EntryParseFailures::new();
            failures.set_quiet(true);
            let mut parser = IncrementalJsonlParser::with_limits(0, small(limit))
                .counting_skipped_lines_in(Arc::clone(&failures), "TestWatcher");
            let results = parse_in_chunks(&mut parser, &input, chunk);
            note(
                &log,
                &format!(
                    "chunk={chunk} records={} skipped={} peak={} scanned={}",
                    results.len(),
                    parser.skipped_lines(),
                    parser.peak_buffered_bytes(),
                    parser.newline_scan_bytes()
                ),
            );
            assert_eq!(results, expected, "read size {chunk}; {}", hint(&log));
            assert_eq!(
                parser.skipped_lines(),
                2,
                "read size {chunk}; {}",
                hint(&log)
            );
            // Each skipped line is a failed entry at its own offset, once,
            // however many reads it spans: not lost silently.
            assert_eq!(
                (failures.count(), failures.offsets()),
                (2, vec![8, z_offset]),
                "read size {chunk}; {}",
                hint(&log)
            );
            assert!(
                parser.peak_buffered_bytes() <= limit,
                "read size {chunk}: buffered {} bytes; {}",
                parser.peak_buffered_bytes(),
                hint(&log)
            );
            assert!(
                parser.newline_scan_bytes() <= input.len() as u64,
                "read size {chunk}; {}",
                hint(&log)
            );
            assert_eq!(
                (
                    parser.offset(),
                    parser.complete_offset(),
                    parser.has_partial_line()
                ),
                (input.len() as u64, input.len() as u64, false),
                "read size {chunk}; {}",
                hint(&log)
            );
        }
    }

    /// While an over-long line is being passed over the parser reports a
    /// partial line at the line's start, never takes it for a whole record,
    /// and a reset ends the skip.
    #[test]
    #[serial_test::parallel(env)]
    fn a_line_being_skipped_is_a_partial_line_that_is_never_a_record() {
        let mut parser = IncrementalJsonlParser::with_limits(0, small(8));
        assert!(parser.parse_new_content(b"{}\n{\"long\":1}").len() == 1);
        assert!(parser.has_partial_line());
        assert_eq!(parser.complete_offset(), 3);
        assert_eq!(parser.take_complete_partial_line(), None);
        assert_eq!(parser.skipped_lines(), 1);
        // More of it, then its newline: nothing, then the next record.
        assert!(parser.parse_new_content(b"23}").is_empty());
        assert_eq!(parser.complete_offset(), 3);
        assert_eq!(
            parser.parse_new_content(b"\n{}\n"),
            vec![(17, "{}".to_string())]
        );
        assert!(!parser.has_partial_line());

        parser.parse_new_content(b"{\"again\":true}");
        assert!(parser.has_partial_line());
        parser.reset(100);
        assert!(!parser.has_partial_line());
        assert_eq!(
            parser.parse_new_content(b"{}\n"),
            vec![(100, "{}".to_string())]
        );
        assert_eq!(parser.skipped_lines(), 2);
    }

    /// A read that starts inside a line frames nothing before the next
    /// newline, quietly: it is not an over-long line.
    #[test]
    #[serial_test::parallel(env)]
    fn a_read_that_starts_inside_a_line_resynchronises_at_the_next_newline() {
        let failures = EntryParseFailures::new();
        failures.set_quiet(true);
        let mut parser = IncrementalJsonlParser::new(40)
            .counting_skipped_lines_in(Arc::clone(&failures), "TestWatcher");
        parser.resync_at_next_line();
        assert!(parser.has_partial_line());
        assert_eq!(parser.complete_offset(), 40);
        assert_eq!(
            parser.parse_new_content(b"\":1}\n{\"b\":2}\n"),
            vec![(45, "{\"b\":2}".to_string())]
        );
        assert_eq!(parser.skipped_lines(), 0);
        assert_eq!(failures.count(), 0, "the rest of a line is no failed entry");
    }

    /// A gibibyte line with no newline, streamed through the watchers' own
    /// limits a mebibyte at a time (and never allocated: one mebibyte is fed
    /// 1024 times), keeps at most the per-line maximum in memory, and the
    /// record after it frames at its offset.
    #[test]
    #[serial_test::parallel(env)]
    fn a_gibibyte_line_keeps_at_most_the_per_line_maximum() {
        let log = test_log("gibibyte-line");
        const GIB: u64 = 1024 * 1024 * 1024;
        let piece = vec![b'x'; 1024 * 1024];
        let mut parser = IncrementalJsonlParser::new(0);
        assert_eq!(
            parser.parse_new_content(b"{\"before\":1}\n"),
            vec![(0, "{\"before\":1}".to_string())]
        );
        for _ in 0..GIB / piece.len() as u64 {
            assert!(
                parser.parse_new_content(&piece).is_empty(),
                "{}",
                hint(&log)
            );
        }
        let after = parser.parse_new_content(b"\n{\"after\":2}\n");
        note(
            &log,
            &format!(
                "peak_buffered={} skipped={} offset={}",
                parser.peak_buffered_bytes(),
                parser.skipped_lines(),
                parser.offset()
            ),
        );
        assert!(
            parser.peak_buffered_bytes() <= JsonlFramingLimits::SESSION_WATCHERS.max_line_bytes,
            "{}",
            hint(&log)
        );
        assert_eq!(parser.skipped_lines(), 1, "{}", hint(&log));
        assert_eq!(
            after,
            vec![(13 + GIB + 1, "{\"after\":2}".to_string())],
            "{}",
            hint(&log)
        );
        assert!(
            parser.line.bytes.capacity() <= JsonlFramingLimits::SESSION_WATCHERS.max_read_bytes,
            "a skipped line's memory is given back; {}",
            hint(&log)
        );
    }

    /// A reader that refuses a read larger than `max`.
    struct ReadSizeGuard<R> {
        inner: R,
        max: usize,
        largest: usize,
    }

    impl<R: std::io::Read> std::io::Read for ReadSizeGuard<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.largest = self.largest.max(buf.len());
            assert!(buf.len() <= self.max, "a read of {} bytes", buf.len());
            self.inner.read(buf)
        }
    }

    /// A bounded read takes at most one read's worth at a time, stops at its
    /// budget, and says whether the source went on past it; a record the
    /// budget cuts off is not handed on.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bounded_read_reads_at_most_its_budget_in_reads_of_at_most_the_read_size() {
        let input = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}\n".to_vec();
        let limits = small(64);
        for budget in 0..=input.len() as u64 + 2 {
            let mut source = ReadSizeGuard {
                inner: std::io::Cursor::new(input.clone()),
                max: limits.max_read_bytes,
                largest: 0,
            };
            let mut parser = IncrementalJsonlParser::with_limits(0, limits);
            let mut records = Vec::new();
            let read = parser
                .read_records_from_blocking(&mut source, budget, |offset, record| {
                    records.push((offset, record));
                })
                .expect("read");
            let complete =
                input[..read.bytes as usize].iter().filter(|byte| **byte == b'\n').count();
            assert_eq!(
                read.bytes,
                budget.min(input.len() as u64),
                "budget {budget}"
            );
            assert_eq!(
                read.reached_end,
                budget >= input.len() as u64,
                "budget {budget}"
            );
            assert_eq!(records.len(), complete, "budget {budget}");
            assert!(source.largest <= limits.max_read_bytes, "budget {budget}");
        }
    }

    /// The asynchronous bounded read frames as the blocking one does.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_async_bounded_read_frames_as_the_blocking_one() {
        let input = b"{\"a\":1}\n{\"b\":2}\n{\"c\":3}".to_vec();
        for budget in [0, 5, 8, 16, 23, 100] {
            let mut blocking = IncrementalJsonlParser::with_limits(0, small(64));
            let mut want = Vec::new();
            let want_read = blocking
                .read_records_from_blocking(
                    &mut std::io::Cursor::new(input.clone()),
                    budget,
                    |offset, record| want.push((offset, record)),
                )
                .expect("read");
            let mut parser = IncrementalJsonlParser::with_limits(0, small(64));
            let mut got = Vec::new();
            let got_read = parser
                .read_records_from(
                    &mut std::io::Cursor::new(input.clone()),
                    budget,
                    |offset, record| got.push((offset, record)),
                )
                .await
                .expect("read");
            assert_eq!((got, got_read), (want, want_read), "budget {budget}");
            assert_eq!(parser.has_partial_line(), blocking.has_partial_line());
        }
    }

    /// A file is read whole only when it is no larger than the limit, and a
    /// huge (sparse) one is refused after reading one byte past the limit,
    /// whatever its size.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_bounded_whole_read_refuses_a_file_over_its_limit() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let small_file = dir.path().join("small.json");
        std::fs::write(&small_file, b"{\"a\":1}").expect("write");
        assert_eq!(
            read_bounded(&small_file, 7).await.expect("read"),
            Some(b"{\"a\":1}".to_vec())
        );
        assert_eq!(read_bounded(&small_file, 6).await.expect("read"), None);
        assert_eq!(
            read_bounded_blocking(&small_file, 7).expect("read"),
            Some(b"{\"a\":1}".to_vec())
        );
        assert_eq!(read_bounded_blocking(&small_file, 6).expect("read"), None);

        let huge = dir.path().join("huge.json");
        let file = std::fs::File::create(&huge).expect("create");
        file.set_len(1 << 40).expect("a sparse file of a tebibyte");
        drop(file);
        assert_eq!(read_bounded(&huge, 1024).await.expect("read"), None);
        assert_eq!(read_bounded_blocking(&huge, 1024).expect("read"), None);
    }

    /// A seed of a prefix reads its last per-session budget's worth, from one
    /// byte before it, so that a line starting at the boundary is kept.
    #[test]
    #[serial_test::parallel(env)]
    fn a_prefix_seed_reads_the_end_of_the_prefix() {
        let limits = small(64);
        assert_eq!(prefix_seed_start(0, &limits), 0);
        assert_eq!(prefix_seed_start(1024, &limits), 0);
        assert_eq!(prefix_seed_start(1025, &limits), 0);
        assert_eq!(prefix_seed_start(1026, &limits), 1);
        assert_eq!(prefix_seed_start(5000, &limits), 5000 - 1024 - 1);

        // A record that starts exactly at the boundary is framed.
        let mut input = vec![b'x'; 9];
        input.push(b'\n');
        input.extend_from_slice(b"{\"kept\":1}\n");
        let limits = JsonlFramingLimits {
            max_session_read_bytes: (input.len() - 10) as u64,
            ..small(64)
        };
        let start = prefix_seed_start(input.len() as u64, &limits);
        assert_eq!(start, 9);
        let mut parser = IncrementalJsonlParser::with_limits(start, limits);
        parser.resync_at_next_line();
        let mut records = Vec::new();
        parser
            .read_records_from_blocking(
                &mut std::io::Cursor::new(input[start as usize..].to_vec()),
                input.len() as u64 - start,
                |offset, record| records.push((offset, record)),
            )
            .expect("read");
        assert_eq!(records, vec![(10, "{\"kept\":1}".to_string())]);
    }
}
