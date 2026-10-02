// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Incremental, byte-exact Server-Sent Events framer.
//!
//! Implements the WHATWG event-stream interpretation
//! (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>):
//! CRLF, LF, or lone CR line terminators, one optional UTF-8 BOM, comment
//! lines, `field: value` with one optional leading space, multi-line `data`
//! joined by LF, and dispatch on a blank line.
//!
//! Unlike a general SSE client (for example `eventsource-stream`, which yields
//! only decoded fields), every event keeps the exact bytes it was framed from,
//! including field lines the decoder ignores (`id:`, `retry:`, comments) and
//! the terminating blank line. Concatenating every emitted event plus the
//! residual reproduces the input exactly, which is what makes lossless
//! pass-through of unchanged items possible.
//!
//! The framer is fragmentation-invariant: a lone CR at the very end of the
//! buffered input is not interpreted until the next byte (or the end of the
//! stream) shows whether it is half of a CRLF pair.

use crate::limits::{LimitKind, LimitViolation};

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// One framed SSE event block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SseEvent {
    /// Absolute body offset of the first byte of the block.
    pub start: u64,
    /// Exact bytes of the block, terminating blank line included.
    pub raw: Vec<u8>,
    /// Last `event:` field value.
    pub event: Option<String>,
    /// `data:` field values joined by LF; `None` when the block had no `data`
    /// field (a comment or keep-alive block).
    pub data: Option<Vec<u8>>,
}

/// Bytes not (yet) framed as a complete event, with their body offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Residual {
    pub start: u64,
    pub bytes: Vec<u8>,
}

/// The current event block exceeded `max_frame_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FrameOverflow {
    pub violation: LimitViolation,
    /// Absolute body offset of the first byte over the limit.
    pub offset: u64,
}

#[derive(Debug)]
pub(crate) struct SseFramer {
    /// Bytes of the current, not yet dispatched block (plus any unparsed tail).
    buf: Vec<u8>,
    /// Absolute body offset of `buf[0]`.
    base: u64,
    /// Index in `buf` of the first byte of the next unparsed line.
    line_start: usize,
    event: Option<String>,
    data: Option<Vec<u8>>,
    /// Whether the next parsed line is the first line of the stream.
    first_line: bool,
    max_frame_bytes: u64,
}

impl SseFramer {
    pub(crate) fn new(max_frame_bytes: u64) -> Self {
        Self {
            buf: Vec::new(),
            base: 0,
            line_start: 0,
            event: None,
            data: None,
            first_line: true,
            max_frame_bytes,
        }
    }

    /// Append `chunk` and return every event block it completes.
    pub(crate) fn push(&mut self, chunk: &[u8]) -> (Vec<SseEvent>, Option<FrameOverflow>) {
        self.buf.extend_from_slice(chunk);
        self.drain_lines(false)
    }

    /// End of stream: interpret a final lone CR and return the complete
    /// blocks plus the residual bytes of an unterminated block, if any.
    pub(crate) fn finish(&mut self) -> (Vec<SseEvent>, Option<FrameOverflow>, Option<Residual>) {
        let (events, overflow) = self.drain_lines(true);
        if overflow.is_some() {
            return (events, overflow, None);
        }
        (events, None, self.take_residual())
    }

    /// Remove and return every byte not yet emitted as an event, with its
    /// absolute offset. Used for the trailing block at end of stream and for
    /// the bypass hand-over after an overflow.
    pub(crate) fn take_residual(&mut self) -> Option<Residual> {
        if self.buf.is_empty() {
            return None;
        }
        let start = self.base;
        let bytes = std::mem::take(&mut self.buf);
        self.base += bytes.len() as u64;
        self.line_start = 0;
        self.event = None;
        self.data = None;
        Some(Residual { start, bytes })
    }

    fn overflow(&self) -> FrameOverflow {
        FrameOverflow {
            violation: LimitViolation::new(
                LimitKind::FrameBytes,
                self.max_frame_bytes,
                self.max_frame_bytes + 1,
            ),
            offset: self.base + self.max_frame_bytes,
        }
    }

    fn drain_lines(&mut self, eof: bool) -> (Vec<SseEvent>, Option<FrameOverflow>) {
        let mut events = Vec::new();
        loop {
            let Some(relative) =
                self.buf[self.line_start..].iter().position(|&b| b == b'\n' || b == b'\r')
            else {
                break;
            };
            let terminator = self.line_start + relative;
            let terminator_len = if self.buf[terminator] == b'\n' {
                1
            } else if terminator + 1 < self.buf.len() {
                if self.buf[terminator + 1] == b'\n' {
                    2
                } else {
                    1
                }
            } else if eof {
                1
            } else {
                // A CR at the end of the input may be the first half of CRLF.
                break;
            };
            let next = terminator + terminator_len;
            if next as u64 > self.max_frame_bytes {
                return (events, Some(self.overflow()));
            }
            let mut line_begin = self.line_start;
            if self.first_line {
                self.first_line = false;
                if self.buf[line_begin..terminator].starts_with(UTF8_BOM) {
                    line_begin += UTF8_BOM.len();
                }
            }
            if line_begin == terminator {
                let raw: Vec<u8> = self.buf.drain(..next).collect();
                events.push(SseEvent {
                    start: self.base,
                    raw,
                    event: self.event.take(),
                    data: self.data.take(),
                });
                self.base += next as u64;
                self.line_start = 0;
            } else {
                self.process_field(line_begin, terminator);
                self.line_start = next;
            }
        }
        if self.buf.len() as u64 > self.max_frame_bytes {
            return (events, Some(self.overflow()));
        }
        (events, None)
    }

    fn process_field(&mut self, begin: usize, end: usize) {
        let line = &self.buf[begin..end];
        let (name, value) = match line.iter().position(|&b| b == b':') {
            Some(0) => return,
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &[][..]),
        };
        match name {
            b"event" => self.event = Some(String::from_utf8_lossy(value).into_owned()),
            b"data" => {
                let value = value.to_vec();
                match self.data.as_mut() {
                    Some(data) => {
                        data.push(b'\n');
                        data.extend_from_slice(&value);
                    }
                    None => self.data = Some(value),
                }
            }
            // `id` and `retry` do not affect item assembly; they stay in `raw`.
            _ => {}
        }
    }
}

/// One line of a framed SSE block, by byte index into the block.
#[derive(Debug)]
struct BlockLine {
    /// First byte of the line (a stream-leading BOM included).
    start: usize,
    /// One past the last content byte (the terminator excluded).
    end: usize,
    /// One past the terminator.
    term_end: usize,
    /// The `data` field of the line, if it is one.
    data: Option<DataField>,
}

#[derive(Debug)]
struct DataField {
    /// Index of the `:` separator, if any.
    colon: Option<usize>,
    /// Whether one space after the colon was stripped from the value.
    space: bool,
    /// First byte of the value.
    value_start: usize,
}

/// Split a complete event block into lines with the framer's rules.
/// `stream_start` says whether the block begins the response body (where a
/// leading BOM is not part of the first field name).
fn block_lines(raw: &[u8], stream_start: bool) -> Vec<BlockLine> {
    let mut lines = Vec::new();
    let mut pos = 0;
    while pos < raw.len() {
        let (end, term_end) = match raw[pos..].iter().position(|&b| b == b'\n' || b == b'\r') {
            Some(relative) => {
                let terminator = pos + relative;
                let crlf = raw[terminator..].starts_with(b"\r\n");
                (terminator, terminator + if crlf { 2 } else { 1 })
            }
            None => (raw.len(), raw.len()),
        };
        let mut begin = pos;
        if stream_start && pos == 0 && raw[..end].starts_with(UTF8_BOM) {
            begin += UTF8_BOM.len();
        }
        let line = &raw[begin..end];
        let colon = line.iter().position(|&b| b == b':');
        let name = &line[..colon.unwrap_or(line.len())];
        let data = (name == b"data").then(|| match colon {
            Some(colon) => {
                let after = begin + colon + 1;
                let space = raw[after..end].first() == Some(&b' ');
                DataField {
                    colon: Some(begin + colon),
                    space,
                    value_start: after + usize::from(space),
                }
            }
            None => DataField {
                colon: None,
                space: false,
                value_start: end,
            },
        });
        lines.push(BlockLine {
            start: pos,
            end,
            term_end,
            data,
        });
        pos = term_end;
    }
    lines
}

/// The `data` payload of a complete event block: every `data` field value
/// joined by LF, exactly as the framer computed it.
pub(crate) fn data_payload(raw: &[u8], stream_start: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    let mut first = true;
    for line in block_lines(raw, stream_start) {
        if let Some(field) = line.data {
            if !first {
                payload.push(b'\n');
            }
            first = false;
            payload.extend_from_slice(&raw[field.value_start..line.end]);
        }
    }
    payload
}

/// Rewrite a complete event block so its `data` payload becomes `payload`.
///
/// `payload` must have at most as many LF-separated lines as the block has
/// `data` lines (a replacement only ever removes whitespace line breaks).
/// Every non-`data` line and every `data` line whose value is unchanged keeps
/// its exact bytes and position; surplus trailing `data` lines are dropped.
pub(crate) fn replace_data(raw: &[u8], stream_start: bool, payload: &[u8]) -> Vec<u8> {
    let mut values = payload.split(|&b| b == b'\n');
    let mut out = Vec::with_capacity(raw.len() + payload.len());
    for line in block_lines(raw, stream_start) {
        let Some(field) = line.data else {
            out.extend_from_slice(&raw[line.start..line.term_end]);
            continue;
        };
        let Some(value) = values.next() else {
            continue;
        };
        if value == &raw[field.value_start..line.end] {
            out.extend_from_slice(&raw[line.start..line.term_end]);
            continue;
        }
        let leading_space = value.first() == Some(&b' ');
        match field.colon {
            Some(colon) => {
                out.extend_from_slice(&raw[line.start..=colon]);
                if field.space || leading_space {
                    out.push(b' ');
                }
            }
            None => {
                out.extend_from_slice(&raw[line.start..line.end]);
                out.push(b':');
                if leading_space {
                    out.push(b' ');
                }
            }
        }
        out.extend_from_slice(value);
        out.extend_from_slice(&raw[line.end..line.term_end]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_all(input: &[u8], cuts: &[usize]) -> (Vec<SseEvent>, Option<Residual>) {
        let mut framer = SseFramer::new(1 << 20);
        let mut events = Vec::new();
        let mut last = 0;
        for &cut in cuts.iter().chain(std::iter::once(&input.len())) {
            let (mut out, overflow) = framer.push(&input[last..cut]);
            assert!(overflow.is_none());
            events.append(&mut out);
            last = cut;
        }
        let (mut out, overflow, residual) = framer.finish();
        assert!(overflow.is_none());
        events.append(&mut out);
        (events, residual)
    }

    #[test]
    fn sse_framer_handles_every_line_terminator_and_split_point() {
        crate::test_log::run_logged(
            "sse_framer_handles_every_line_terminator_and_split_point",
            |_log| {
                let input: &[u8] = b"\xEF\xBB\xBFevent: a\r\ndata: 1\r\ndata:2\r\n\r\n: comment\n\ndata: x\r\rid: 7\ndata\n\ntail";
                let (whole, residual) = frame_all(input, &[]);
                assert_eq!(whole.len(), 4);
                assert_eq!(whole[0].event.as_deref(), Some("a"));
                assert_eq!(whole[0].data.as_deref(), Some(&b"1\n2"[..]));
                assert_eq!(whole[1].data, None);
                assert_eq!(whole[2].data.as_deref(), Some(&b"x"[..]));
                assert_eq!(whole[3].data.as_deref(), Some(&b""[..]));
                assert_eq!(
                    residual,
                    Some(Residual {
                        start: input.len() as u64 - 4,
                        bytes: b"tail".to_vec()
                    })
                );
                let mut rebuilt: Vec<u8> = whole.iter().flat_map(|e| e.raw.clone()).collect();
                rebuilt.extend_from_slice(b"tail");
                assert_eq!(rebuilt, input);
                for a in 0..=input.len() {
                    for b in a..=input.len() {
                        assert_eq!(
                            frame_all(input, &[a, b]),
                            (whole.clone(), residual.clone()),
                            "cuts {a},{b}"
                        );
                    }
                }
            },
        );
    }

    #[test]
    fn sse_framer_frame_limit_is_an_exclusive_bound_on_buffered_bytes() {
        crate::test_log::run_logged(
            "sse_framer_frame_limit_is_an_exclusive_bound_on_buffered_bytes",
            |_log| {
                // A block of exactly the limit whose final CR is still undecided is
                // buffered, not rejected.
                let mut framer = SseFramer::new(9);
                let (events, overflow) = framer.push(b"data: x\r\r");
                assert_eq!((events.len(), overflow), (0, None));
                let (events, overflow) = framer.push(b"data: y\r\r");
                assert_eq!((events.len(), overflow), (1, None));
                let (events, overflow, residual) = framer.finish();
                assert_eq!((events.len(), overflow, residual), (1, None, None));
                // An unterminated block over the limit is rejected immediately.
                let mut framer = SseFramer::new(4);
                let (events, overflow) = framer.push(b"data: xxxxxxxx");
                assert!(events.is_empty());
                assert_eq!(
                    overflow.map(|o| (o.offset, o.violation.observed)),
                    Some((4, 5))
                );
            },
        );
    }

    #[test]
    fn sse_framer_offsets_continue_after_a_residual_is_taken() {
        crate::test_log::run_logged(
            "sse_framer_offsets_continue_after_a_residual_is_taken",
            |_log| {
                let mut framer = SseFramer::new(1 << 20);
                let (events, _) = framer.push(b"data: a\n\npart");
                assert_eq!(events.len(), 1);
                let residual = framer.take_residual().expect("unterminated block");
                assert_eq!(
                    (residual.start, residual.bytes.as_slice()),
                    (9, &b"part"[..])
                );
                assert_eq!(framer.take_residual(), None);
                let (events, _) = framer.push(b"data: b\n\n");
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].start, 13);
                assert_eq!(events[0].data.as_deref(), Some(&b"b"[..]));
            },
        );
    }

    #[test]
    fn sse_framer_reports_overflow_at_a_fragmentation_independent_offset() {
        crate::test_log::run_logged(
            "sse_framer_reports_overflow_at_a_fragmentation_independent_offset",
            |_log| {
                let input = b"data: ok\n\ndata: 0123456789abcdef\n\n";
                let mut whole = SseFramer::new(12);
                let (events, overflow) = whole.push(input);
                assert_eq!(events.len(), 1);
                let overflow = overflow.expect("second block exceeds 12 bytes");
                assert_eq!(overflow.offset, 10 + 12);
                assert_eq!(overflow.violation.observed, 13);
                for cut in 0..=input.len() {
                    let mut framer = SseFramer::new(12);
                    let (mut events, mut seen) = framer.push(&input[..cut]);
                    if seen.is_none() {
                        let (more, overflow) = framer.push(&input[cut..]);
                        events.extend(more);
                        seen = overflow;
                    }
                    assert_eq!(events.len(), 1, "cut {cut}");
                    assert_eq!(seen, Some(overflow), "cut {cut}");
                }
            },
        );
    }

    #[test]
    fn data_payload_and_replace_data_follow_the_framer() {
        crate::test_log::run_logged("data_payload_and_replace_data_follow_the_framer", |_log| {
            // A BOM, `data:` with and without the optional space, a bare
            // `data` field, `id:` and comment lines between data lines, and
            // CRLF, lone CR, and LF terminators.
            let raw: &[u8] =
                b"\xEF\xBB\xBFdata:{\"a\":\r\nid: 7\r: c\ndata:  1,\ndata\ndata: \"b\":2}\r\n\r\n";
            let payload = b"{\"a\":\n 1,\n\n\"b\":2}";
            assert_eq!(data_payload(raw, true), payload);
            let (events, residual) = frame_all(raw, &[]);
            assert_eq!((events.len(), residual), (1, None));
            assert_eq!(events[0].data.as_deref(), Some(&payload[..]));
            // Away from the stream start a BOM is part of the field name.
            assert_eq!(data_payload(raw, false), b" 1,\n\n\"b\":2}");

            // An unchanged payload keeps every byte.
            assert_eq!(replace_data(raw, true, payload), raw);
            // Fewer lines: surplus data lines are dropped, every other line
            // is kept in place.
            let joined = replace_data(raw, true, b"{\"a\":1,\"b\":2}");
            assert_eq!(
                joined,
                b"\xEF\xBB\xBFdata:{\"a\":1,\"b\":2}\r\nid: 7\r: c\n\r\n"
            );
            assert_eq!(data_payload(&joined, true), b"{\"a\":1,\"b\":2}");
            // Changed values keep or add the one space the framer strips, and
            // a bare `data` field gains its colon.
            let changed: &[u8] = b"{\"a\":\n  2,\n x\n\"b\":3}";
            let rewritten = replace_data(raw, true, changed);
            assert_eq!(
                rewritten,
                b"\xEF\xBB\xBFdata:{\"a\":\r\nid: 7\r: c\ndata:   2,\ndata:  x\ndata: \"b\":3}\r\n\r\n"
            );
            assert_eq!(data_payload(&rewritten, true), changed);
            assert_eq!(replace_data(b"data:x\n\n", false, b" y"), b"data:  y\n\n");
            assert_eq!(replace_data(b"data:x\n\n", false, b"y"), b"data:y\n\n");
            assert_eq!(replace_data(b"data\n\n", false, b"z"), b"data:z\n\n");
            assert_eq!(replace_data(b"data\n\n", false, b" z"), b"data:  z\n\n");
            assert_eq!(replace_data(b"data: a\r\r", false, b"b"), b"data: b\r\r");
            assert_eq!(data_payload(b"event: e\n: only\n\n", false), b"");
            for (input, replacement) in [
                (&b"data:x\n\n"[..], &b" y"[..]),
                (b"data\n\n", b" z"),
                (b"data: a\r\r", b"b"),
            ] {
                let output = replace_data(input, false, replacement);
                let (events, _) = frame_all(&output, &[]);
                assert_eq!(events[0].data.as_deref(), Some(replacement));
            }
        });
    }
}
