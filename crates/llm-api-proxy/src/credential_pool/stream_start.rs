// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The opening of a relayed reply, read before the pool commits to it.
//!
//! A provider can accept a call, answer `200 OK`, and fail it a moment later
//! inside the event stream: a `response.failed` event whose error code is
//! `server_is_overloaded` ("Selected model is at capacity") or `slow_down`.
//! Codex maps both to `ServerOverloaded`, which it never retries, so the turn
//! simply ends:
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/codex-api/src/sse/responses.rs>
//! and
//! <https://github.com/openai/codex/blob/rust-v0.154.0/codex-rs/protocol/src/error.rs>.
//! On 2026-09-14 seven pooled turns ended this way within 40 minutes, each
//! failure arriving between 0.4 and 2 seconds after the reply's headers.
//!
//! Until a reply produces output nothing about it has reached the client and
//! no tool has run on its behalf, so the pool can still discard it and ask
//! again. It therefore reads the stream's opening events, which carry no
//! output (`response.created`, `response.in_progress`, metadata and keep-alive
//! comments), before relaying anything. The first other event commits the
//! reply. An overload failure among the opening events is reported instead,
//! so the caller can wait and retry. Reading is bounded in time and bytes;
//! past either bound the reply is relayed as it is.
//!
//! Framing follows the Server-Sent Events specification:
//! <https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>.
//! Event names are the Responses API streaming events:
//! <https://platform.openai.com/docs/api-reference/responses-streaming>.

use std::{pin::Pin, time::Duration};

use axum::{body::Bytes, http::HeaderMap};
use futures::{Stream, StreamExt};

/// A reply body as the pool relays it.
pub(super) type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

/// How long the pool reads a reply's opening before relaying it regardless.
/// Generous against the observed 0.4 to 2 seconds, and short enough that a
/// provider which sends only an opening for a long time is not held back much.
pub(super) const OPENING_WINDOW: Duration = Duration::from_secs(15);

/// How much of an opening the pool buffers before relaying regardless.
/// `response.created` can repeat the request's instructions and tool
/// definitions, so this leaves ample room for them.
const MAX_OPENING_BYTES: usize = 4 * 1024 * 1024;

/// Events that can open a reply without carrying any of its output. Codex
/// reads the first two as bookkeeping and ignores the rest.
const OPENING_EVENTS: [&str; 5] = [
    "response.created",
    "response.in_progress",
    "response.queued",
    "response.metadata",
    "codex.response.metadata",
];

/// Error codes Codex treats as the provider being overloaded.
const OVERLOAD_CODES: [&str; 2] = ["server_is_overloaded", "slow_down"];

/// First wait before retrying a reply that failed for load. It doubles with
/// each further attempt, within the caller's overall overload budget.
#[cfg(not(test))]
const OVERLOAD_BASE_WAIT: Duration = Duration::from_secs(2);
/// Tests exercise the same schedule without sleeping for seconds.
#[cfg(test)]
const OVERLOAD_BASE_WAIT: Duration = Duration::from_millis(10);

/// What the opening of a reply says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Output, an unrecognised event, the end of the stream, or a bound was
    /// reached: relay the reply.
    Relay,
    /// The provider failed the call for load before producing any output.
    Overloaded,
}

/// A reply whose opening has been read.
pub(super) struct Opening {
    pub(super) verdict: Verdict,
    /// The whole reply as the client should receive it: the bytes already
    /// read, then the rest of the stream.
    pub(super) body: ByteStream,
}

/// Whether a response is an event stream, the only kind with an opening.
pub(super) fn is_event_stream(headers: &HeaderMap) -> bool {
    headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.trim_start().to_ascii_lowercase().starts_with("text/event-stream")
        })
}

/// How long to wait before retry number `attempt` (counting from one) of a
/// reply that failed for load.
pub(super) fn overload_wait(attempt: u32) -> Duration {
    backoff(OVERLOAD_BASE_WAIT, attempt)
}

fn backoff(base: Duration, attempt: u32) -> Duration {
    base.saturating_mul(1_u32 << attempt.saturating_sub(1).min(16))
}

/// Read `stream` until its opening is decided, it ends, or `window` passes.
pub(super) async fn read_opening(stream: ByteStream, window: Duration) -> Opening {
    let deadline = tokio::time::Instant::now() + window;
    // Fused, because the rest of the stream is relayed after this has
    // possibly already seen it end.
    let mut stream = stream.fuse();
    let mut scanner = OpeningScanner::new();
    let mut read: Vec<Result<Bytes, reqwest::Error>> = Vec::new();
    let verdict = loop {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                let decided = scanner.push(&chunk);
                read.push(Ok(chunk));
                if let Some(verdict) = decided {
                    break verdict;
                }
            }
            // A broken stream is relayed as broken, exactly as before the
            // pool read openings: the client decides whether to retry.
            Ok(Some(Err(error))) => {
                read.push(Err(error));
                break Verdict::Relay;
            }
            Ok(None) | Err(_) => break Verdict::Relay,
        }
    };
    Opening {
        verdict,
        body: Box::pin(futures::stream::iter(read).chain(stream)),
    }
}

/// Incremental classifier for a reply's opening events. No IO and no clock,
/// so every framing case can be tested directly.
pub(super) struct OpeningScanner {
    pending: Vec<u8>,
    seen: usize,
}

impl OpeningScanner {
    pub(super) fn new() -> Self {
        Self {
            pending: Vec::new(),
            seen: 0,
        }
    }

    /// Feed the next chunk. Returns the verdict once the opening is decided.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Option<Verdict> {
        self.seen = self.seen.saturating_add(chunk.len());
        self.pending.extend_from_slice(chunk);
        while let Some((content_end, next)) = event_end(&self.pending) {
            let verdict = classify(&self.pending[..content_end]);
            self.pending.drain(..next);
            if verdict.is_some() {
                return verdict;
            }
        }
        (self.seen > MAX_OPENING_BYTES).then_some(Verdict::Relay)
    }
}

/// The end of the first complete event in `buffer`: where its lines end, and
/// where the next event starts after the blank line that terminates it.
fn event_end(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut line_start = 0;
    for (index, &byte) in buffer.iter().enumerate() {
        if byte == b'\n' {
            let line = &buffer[line_start..index];
            if line.strip_suffix(b"\r").unwrap_or(line).is_empty() {
                return Some((line_start, index + 1));
            }
            line_start = index + 1;
        }
    }
    None
}

/// Decide from one complete event, or `None` when it carries no output.
fn classify(block: &[u8]) -> Option<Verdict> {
    let mut name: Option<&[u8]> = None;
    let mut data: Vec<u8> = Vec::new();
    let mut has_data = false;
    for line in block.split(|&byte| byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        // Blank lines cannot occur inside a block; a leading colon is a comment.
        if line.is_empty() || line[0] == b':' {
            continue;
        }
        let (field, value) = match line.iter().position(|&byte| byte == b':') {
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &b""[..]),
        };
        match field {
            b"event" => name = Some(value),
            b"data" => {
                if has_data {
                    data.push(b'\n');
                }
                data.extend_from_slice(value);
                has_data = true;
            }
            _ => {}
        }
    }
    // The specification dispatches nothing for an event without data, so a
    // client never sees it: it cannot be output.
    if !has_data {
        return None;
    }
    let Ok(event) = serde_json::from_slice::<serde_json::Value>(&data) else {
        return Some(Verdict::Relay);
    };
    // Codex reads the payload's own `type`; the `event:` line is only a hint.
    let kind = event
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::as_bytes)
        .or(name);
    match kind {
        Some(kind) if OPENING_EVENTS.iter().any(|opening| opening.as_bytes() == kind) => None,
        Some(b"response.failed") => {
            let code = event.pointer("/response/error/code").and_then(serde_json::Value::as_str);
            Some(if code.is_some_and(|code| OVERLOAD_CODES.contains(&code)) {
                Verdict::Overloaded
            } else {
                Verdict::Relay
            })
        }
        _ => Some(Verdict::Relay),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATED: &str = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n";
    const IN_PROGRESS: &str =
        "event: response.in_progress\ndata: {\"type\":\"response.in_progress\"}\n\n";
    const OVERLOADED: &str = "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_is_overloaded\",\"message\":\"Selected model is at capacity. Please try a different model.\"}}}\n\n";
    const OUTPUT: &str = "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"reasoning\"}}\n\n";

    fn verdict_of(chunks: &[&[u8]]) -> Option<Verdict> {
        let mut scanner = OpeningScanner::new();
        chunks.iter().find_map(|chunk| scanner.push(chunk))
    }

    #[test]
    fn an_overload_failure_in_the_opening_is_recognised_however_it_is_chunked() {
        let whole = format!("{CREATED}{IN_PROGRESS}{OVERLOADED}");
        assert_eq!(verdict_of(&[whole.as_bytes()]), Some(Verdict::Overloaded));
        // Split at every byte boundary: framing must not depend on chunking.
        for split in 1..whole.len() {
            let (head, tail) = whole.as_bytes().split_at(split);
            assert_eq!(
                verdict_of(&[head, tail]),
                Some(Verdict::Overloaded),
                "split at {split}"
            );
        }
        let crlf = whole.replace('\n', "\r\n");
        assert_eq!(verdict_of(&[crlf.as_bytes()]), Some(Verdict::Overloaded));
        let slow_down = OVERLOADED.replace("server_is_overloaded", "slow_down");
        assert_eq!(
            verdict_of(&[slow_down.as_bytes()]),
            Some(Verdict::Overloaded)
        );
    }

    #[test]
    fn output_or_any_other_failure_commits_the_reply() {
        // Once output has started, a later overload must be relayed as it is.
        let after_output = format!("{CREATED}{OUTPUT}{OVERLOADED}");
        assert_eq!(verdict_of(&[after_output.as_bytes()]), Some(Verdict::Relay));
        let other_failure = OVERLOADED.replace("server_is_overloaded", "context_length_exceeded");
        assert_eq!(
            verdict_of(&[other_failure.as_bytes()]),
            Some(Verdict::Relay)
        );
        // Unrecognised or unparseable payloads are not the pool's to hold back.
        assert_eq!(verdict_of(&[b"data: first\n\n"]), Some(Verdict::Relay));
        assert_eq!(
            verdict_of(&[b"data: {\"type\":\"response.completed\"}\n\n"]),
            Some(Verdict::Relay)
        );
    }

    #[test]
    fn openings_comments_and_empty_events_decide_nothing() {
        let quiet = format!(": keep-alive\n\nevent: response.created\n\n{CREATED}{IN_PROGRESS}");
        assert_eq!(verdict_of(&[quiet.as_bytes()]), None);
        // An incomplete event waits for the rest of its bytes.
        assert_eq!(verdict_of(&[&OVERLOADED.as_bytes()[..40]]), None);
        // The payload's own type wins over a misleading event line.
        let renamed = OUTPUT.replacen("response.output_item.added", "response.created", 1);
        assert_eq!(verdict_of(&[renamed.as_bytes()]), Some(Verdict::Relay));
    }

    #[test]
    fn an_opening_past_the_byte_bound_is_relayed() {
        let mut scanner = OpeningScanner::new();
        let filler = format!(": {}\n\n", "x".repeat(64 * 1024));
        let mut verdict = None;
        for _ in 0..=(MAX_OPENING_BYTES / filler.len()) {
            verdict = scanner.push(filler.as_bytes());
            if verdict.is_some() {
                break;
            }
        }
        assert_eq!(verdict, Some(Verdict::Relay));
    }

    #[test]
    fn overload_waits_double_from_the_base() {
        let base = Duration::from_secs(2);
        let waits: Vec<_> = (1..=4).map(|attempt| backoff(base, attempt)).collect();
        assert_eq!(
            waits,
            [2, 4, 8, 16].map(Duration::from_secs).to_vec(),
            "four retries wait 30 seconds in total"
        );
        assert_eq!(
            backoff(base, 40),
            backoff(base, 17),
            "the doubling is capped"
        );
    }

    #[test]
    fn only_event_streams_have_an_opening() {
        let mut headers = HeaderMap::new();
        assert!(!is_event_stream(&headers));
        headers.insert("content-type", "application/json".parse().expect("header"));
        assert!(!is_event_stream(&headers));
        headers.insert(
            "content-type",
            "Text/Event-Stream; charset=utf-8".parse().expect("header"),
        );
        assert!(is_event_stream(&headers));
    }

    fn stream_of(parts: Vec<Result<Bytes, reqwest::Error>>) -> ByteStream {
        Box::pin(futures::stream::iter(parts))
    }

    async fn collect(body: ByteStream) -> Vec<u8> {
        body.fold(Vec::new(), |mut all, part| async move {
            all.extend_from_slice(&part.expect("chunk"));
            all
        })
        .await
    }

    #[tokio::test]
    async fn read_opening_relays_every_byte_it_read_followed_by_the_rest() {
        let parts = [CREATED, IN_PROGRESS, OUTPUT, "data: tail\n\n"];
        let opening = read_opening(
            stream_of(parts.iter().map(|part| Ok(Bytes::from(*part))).collect()),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(opening.verdict, Verdict::Relay);
        assert_eq!(collect(opening.body).await, parts.concat().into_bytes());

        let opening = read_opening(
            stream_of(vec![Ok(Bytes::from(CREATED)), Ok(Bytes::from(OVERLOADED))]),
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(opening.verdict, Verdict::Overloaded);
        // Relayed unchanged if the caller runs out of retries.
        assert_eq!(
            collect(opening.body).await,
            format!("{CREATED}{OVERLOADED}").into_bytes()
        );
    }

    #[tokio::test]
    async fn read_opening_stops_waiting_after_its_window_and_keeps_the_stream() {
        let (sender, receiver) =
            futures::channel::mpsc::unbounded::<Result<Bytes, reqwest::Error>>();
        sender.unbounded_send(Ok(Bytes::from(CREATED))).expect("send");
        let started = tokio::time::Instant::now();
        let opening = read_opening(Box::pin(receiver), Duration::from_millis(50)).await;
        assert_eq!(opening.verdict, Verdict::Relay);
        assert!(started.elapsed() < Duration::from_secs(5));
        // Output arriving after the window still reaches the client, in order.
        sender.unbounded_send(Ok(Bytes::from(OUTPUT))).expect("send");
        drop(sender);
        assert_eq!(
            collect(opening.body).await,
            format!("{CREATED}{OUTPUT}").into_bytes()
        );
    }
}
