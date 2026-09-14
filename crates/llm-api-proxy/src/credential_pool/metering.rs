// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Token usage read from the replies the pool relays.
//!
//! Budgets used to count requests, which punishes someone running many quick
//! parallel sessions and barely limits one enormous thread: a single call can
//! carry 200,000 tokens of context or 2,000. The provider reports what each
//! call actually consumed in the reply's terminal Server-Sent Event,
//! `response.completed` (or `response.incomplete`), as `response.usage`:
//! <https://platform.openai.com/docs/api-reference/responses-streaming/response/completed>.
//!
//! The meter watches the relayed bytes as they stream past. It never delays or
//! alters them, keeps only the terminal event, and gives up quietly on anything
//! it cannot parse: an unmetered reply is simply not charged.

/// Tokens one reply consumed, as the provider reported them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ReplyUsage {
    pub input: u64,
    /// The part of `input` read from the prompt cache.
    pub cached_input: u64,
    pub output: u64,
    /// The part of `output` spent on reasoning.
    pub reasoning_output: u64,
}

impl ReplyUsage {
    fn from_event(event: &serde_json::Value) -> Option<Self> {
        let kind = event.get("type").and_then(serde_json::Value::as_str)?;
        if !TERMINAL_EVENTS.contains(&kind) {
            return None;
        }
        let usage = event.get("response")?.get("usage")?;
        let number = |value: Option<&serde_json::Value>| value.and_then(serde_json::Value::as_u64);
        Some(Self {
            input: number(usage.get("input_tokens"))?,
            cached_input: number(usage.pointer("/input_tokens_details/cached_tokens")).unwrap_or(0),
            output: number(usage.get("output_tokens")).unwrap_or(0),
            reasoning_output: number(usage.pointer("/output_tokens_details/reasoning_tokens"))
                .unwrap_or(0),
        })
    }

    /// Usage as one number for budgets: uncached input at full weight, cached
    /// input and output at the policy's relative weights.
    pub(super) fn weighted(&self, cached_input_weight: f64, output_weight: f64) -> u64 {
        let cached = self.cached_input.min(self.input);
        let total = (self.input - cached) as f64
            + cached as f64 * cached_input_weight
            + self.output as f64 * output_weight;
        if total.is_finite() && total > 0.0 {
            total.round() as u64
        } else {
            0
        }
    }
}

/// Events that end a reply and carry its final usage.
const TERMINAL_EVENTS: [&str; 2] = ["response.completed", "response.incomplete"];

/// The terminal event repeats the whole response, output included, so it can
/// be large. Past this the meter stops rather than buffer without bound.
pub(super) const MAX_TERMINAL_EVENT_BYTES: usize = 32 * 1024 * 1024;

/// Enough of a line to tell `event:` from `data:`.
const LINE_HEAD_BYTES: usize = 6;

/// A data-only event (no `event:` line) is kept only while its first bytes
/// could still turn out to name a terminal event.
const UNNAMED_PROBE_BYTES: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Line {
    /// Not yet long enough to classify.
    Undecided,
    EventName,
    Data,
    Discard,
}

/// Incremental reader for one relayed Server-Sent Events stream.
pub(super) struct UsageMeter {
    limit: usize,
    line: Line,
    head: Vec<u8>,
    name: Vec<u8>,
    /// The current event's name, once its `event:` line has been read.
    event: Option<Vec<u8>>,
    data: Vec<u8>,
    overflowed: bool,
    done: bool,
}

impl UsageMeter {
    pub(super) fn new() -> Self {
        Self::with_limit(MAX_TERMINAL_EVENT_BYTES)
    }

    pub(super) fn with_limit(limit: usize) -> Self {
        Self {
            limit,
            line: Line::Undecided,
            head: Vec::with_capacity(LINE_HEAD_BYTES),
            name: Vec::new(),
            event: None,
            data: Vec::new(),
            overflowed: false,
            done: false,
        }
    }

    /// Feed the next relayed chunk. Returns the reply's usage once, when its
    /// terminal event completes.
    pub(super) fn observe(&mut self, chunk: &[u8]) -> Option<ReplyUsage> {
        if self.done {
            return None;
        }
        for &byte in chunk {
            if byte == b'\n' {
                if let Some(usage) = self.end_line() {
                    self.done = true;
                    return Some(usage);
                }
                continue;
            }
            match self.line {
                Line::Undecided => {
                    self.head.push(byte);
                    if self.head.len() == LINE_HEAD_BYTES {
                        self.classify();
                    }
                }
                Line::EventName => {
                    if self.name.len() < 64 {
                        self.name.push(byte);
                    }
                }
                Line::Data => self.push_data(byte),
                Line::Discard => {}
            }
        }
        None
    }

    fn capturing(&self) -> bool {
        !self.overflowed
            && match &self.event {
                Some(name) => {
                    TERMINAL_EVENTS.iter().any(|terminal| terminal.as_bytes() == name.as_slice())
                }
                // No `event:` line: keep a short probe and decide from its content.
                None => self.data.len() < UNNAMED_PROBE_BYTES || self.unnamed_probe_matches(),
            }
    }

    fn unnamed_probe_matches(&self) -> bool {
        let probe = &self.data[..self.data.len().min(UNNAMED_PROBE_BYTES)];
        TERMINAL_EVENTS.iter().any(|terminal| {
            probe.windows(terminal.len()).any(|window| window == terminal.as_bytes())
        })
    }

    fn classify(&mut self) {
        let head = std::mem::take(&mut self.head);
        if let Some(rest) = head.strip_prefix(b"event:") {
            self.line = Line::EventName;
            self.name.extend_from_slice(rest);
        } else if let Some(rest) = head.strip_prefix(b"data:") {
            if self.capturing() {
                self.line = Line::Data;
                if !self.data.is_empty() {
                    // Multiple data lines of one event join with a newline.
                    self.push_data(b'\n');
                }
                let rest = rest.strip_prefix(b" ").unwrap_or(rest);
                for &byte in rest {
                    self.push_data(byte);
                }
            } else {
                self.line = Line::Discard;
            }
        } else {
            self.line = Line::Discard;
        }
    }

    fn push_data(&mut self, byte: u8) {
        if self.data.len() >= self.limit {
            self.overflowed = true;
            self.line = Line::Discard;
            return;
        }
        self.data.push(byte);
        if self.event.is_none()
            && self.data.len() == UNNAMED_PROBE_BYTES
            && !self.unnamed_probe_matches()
        {
            self.line = Line::Discard;
            self.overflowed = true;
        }
    }

    fn end_line(&mut self) -> Option<ReplyUsage> {
        if self.line == Line::Undecided {
            // A line shorter than the classification head.
            let head = std::mem::take(&mut self.head);
            let head = head.strip_suffix(b"\r").unwrap_or(&head);
            if head.is_empty() {
                return self.end_event();
            }
            self.head = head.to_vec();
            self.classify();
        }
        match self.line {
            Line::EventName => {
                let name = std::mem::take(&mut self.name);
                let name = name.strip_suffix(b"\r").unwrap_or(&name);
                let name = name.strip_prefix(b" ").unwrap_or(name);
                self.event = Some(name.to_vec());
            }
            Line::Data => {
                if self.data.last() == Some(&b'\r') {
                    self.data.pop();
                }
            }
            Line::Undecided | Line::Discard => {}
        }
        self.line = Line::Undecided;
        self.head.clear();
        None
    }

    fn end_event(&mut self) -> Option<ReplyUsage> {
        let usage = (self.capturing() && !self.data.is_empty())
            .then(|| serde_json::from_slice::<serde_json::Value>(&self.data).ok())
            .flatten()
            .and_then(|event| ReplyUsage::from_event(&event));
        self.event = None;
        self.data.clear();
        self.overflowed = false;
        self.line = Line::Undecided;
        usage
    }
}
