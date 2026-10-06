// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ending a relayed reply whose output has stalled behind keep-alives.
//!
//! A provider can start an output item, such as a tool call, and then stop
//! producing it while still sending a `keepalive` event every 30 seconds.
//! Codex counts every event as activity, so its idle timeout never fires and
//! the turn shows "thinking" until the person interrupts it. On 2026-10-06 one
//! thread stalled this way three times, for 6, 8.5 and more than 10 minutes,
//! each time just after a `function_call` item was added.
//!
//! Once a reply has added an output item other than reasoning, it streams that
//! item continuously, so a long run of nothing but keep-alives means it has
//! stalled. The guard then ends the relayed stream. Codex reports a stream that
//! ends before `response.completed` as a disconnect and retries the request.
//! While the reply is still reasoning, keep-alives can legitimately run for a
//! long time, so the guard waits; the request timeout still bounds that phase.
//!
//! The guard never delays, alters or buffers relayed bytes; it keeps only the
//! head of each event's data to read its type.

use std::{future::Future, time::Duration};

use super::*;

/// How long a reply may send only keep-alives after adding a non-reasoning
/// output item. Healthy output streams deltas within seconds.
pub(super) const OUTPUT_STALL_LIMIT: Duration = Duration::from_secs(180);

/// Enough of an event's data to read its `type` and its item's `type`.
const PROBE_BYTES: usize = 512;

/// Events that keep a connection open without carrying any output.
const KEEPALIVE_EVENTS: [&str; 2] = ["keepalive", "ping"];

pub(super) struct StallGuard {
    inner: stream_start::ByteStream,
    scanner: EventScanner,
    limit: Duration,
    deadline: Pin<Box<tokio::time::Sleep>>,
    thread: Option<String>,
    started: std::time::Instant,
    ended: bool,
}

impl StallGuard {
    pub(super) fn new(inner: stream_start::ByteStream, thread: Option<[u8; 32]>) -> Self {
        Self::with_limit(inner, thread, OUTPUT_STALL_LIMIT)
    }

    pub(super) fn with_limit(
        inner: stream_start::ByteStream,
        thread: Option<[u8; 32]>,
        limit: Duration,
    ) -> Self {
        Self {
            inner,
            scanner: EventScanner::new(),
            limit,
            deadline: Box::pin(tokio::time::sleep(limit)),
            thread: thread.map(|hash| hash[..8].iter().map(|byte| format!("{byte:02x}")).collect()),
            started: std::time::Instant::now(),
            ended: false,
        }
    }
}

impl Stream for StallGuard {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        let polled = self.inner.as_mut().poll_next(cx);
        match &polled {
            Poll::Ready(Some(Ok(chunk))) => {
                if self.scanner.push(chunk) {
                    let next = tokio::time::Instant::now() + self.limit;
                    self.deadline.as_mut().reset(next);
                }
            }
            Poll::Ready(_) => self.ended = true,
            Poll::Pending => {
                if self.scanner.producing_output && self.deadline.as_mut().poll(cx).is_ready() {
                    self.ended = true;
                    tracing::warn!(
                        thread = self.thread.as_deref(),
                        stream_age_ms = millis(self.started.elapsed()),
                        stalled_ms = millis(self.limit),
                        "Credential pool ended a reply whose output stalled behind keep-alives"
                    );
                    return Poll::Ready(None);
                }
            }
        }
        polled
    }
}

/// Incremental reader of event types. No IO and no clock, so framing can be
/// tested directly.
pub(super) struct EventScanner {
    line: Vec<u8>,
    line_overflowed: bool,
    name: Option<Vec<u8>>,
    data: Vec<u8>,
    has_data: bool,
    /// The reply has added an output item other than reasoning.
    pub(super) producing_output: bool,
}

impl EventScanner {
    pub(super) fn new() -> Self {
        Self {
            line: Vec::new(),
            line_overflowed: false,
            name: None,
            data: Vec::new(),
            has_data: false,
            producing_output: false,
        }
    }

    /// Feed the next chunk. Returns whether it completed any event that is
    /// progress, that is, anything but a keep-alive.
    pub(super) fn push(&mut self, chunk: &[u8]) -> bool {
        let mut progressed = false;
        for &byte in chunk {
            if byte == b'\n' {
                progressed |= self.end_line();
            } else if self.line.len() < PROBE_BYTES {
                self.line.push(byte);
            } else {
                self.line_overflowed = true;
            }
        }
        progressed
    }

    fn end_line(&mut self) -> bool {
        let line = std::mem::take(&mut self.line);
        let overflowed = std::mem::replace(&mut self.line_overflowed, false);
        let line = line.strip_suffix(b"\r").unwrap_or(&line);
        if line.is_empty() && !overflowed {
            return self.end_event();
        }
        // A leading colon is a comment, which carries nothing.
        if line.first() == Some(&b':') {
            return false;
        }
        let (field, value) = match line.iter().position(|&byte| byte == b':') {
            Some(colon) => {
                let value = &line[colon + 1..];
                (&line[..colon], value.strip_prefix(b" ").unwrap_or(value))
            }
            None => (line, &b""[..]),
        };
        match field {
            b"event" => self.name = Some(value.to_vec()),
            b"data" => {
                if self.has_data {
                    self.data.push(b'\n');
                }
                let room = PROBE_BYTES.saturating_sub(self.data.len());
                self.data.extend_from_slice(&value[..value.len().min(room)]);
                self.has_data = true;
            }
            _ => {}
        }
        false
    }

    fn end_event(&mut self) -> bool {
        let name = self.name.take();
        let data = std::mem::take(&mut self.data);
        // The specification dispatches nothing for an event without data.
        if !std::mem::replace(&mut self.has_data, false) {
            return false;
        }
        // Codex reads the payload's own `type`; the `event:` line is a hint.
        let kind = first_string_field(&data, b"type").or(name);
        let Some(kind) = kind else {
            return true;
        };
        if KEEPALIVE_EVENTS.iter().any(|keepalive| keepalive.as_bytes() == kind.as_slice()) {
            return false;
        }
        if kind == b"response.output_item.added" {
            let item = find(&data, b"\"item\"")
                .and_then(|start| first_string_field(&data[start..], b"type"));
            self.producing_output = item.as_deref() != Some(b"reasoning".as_slice());
        }
        true
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// The first `"key": "value"` string in a JSON prefix that may be truncated.
fn first_string_field(json: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let quoted = [b"\"".as_slice(), key, b"\""].concat();
    let rest = &json[find(json, &quoted)? + quoted.len()..];
    let rest = rest.trim_ascii_start().strip_prefix(b":")?.trim_ascii_start();
    let rest = rest.strip_prefix(b"\"")?;
    let end = rest.iter().position(|&byte| byte == b'"')?;
    Some(rest[..end].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATED: &str = "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n";
    const REASONING: &str = "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\"}}\n\n";
    const FUNCTION_CALL: &str = "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"id\":\"fc_1\",\"type\":\"function_call\",\"arguments\":\"\"}}\n\n";
    const ARGUMENTS: &str = "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{\"}\n\n";
    const KEEPALIVE: &str =
        "event: keepalive\ndata: {\"type\":\"keepalive\",\"sequence_number\":7}\n\n";
    const COMPLETED: &str =
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{}}\n\n";

    #[test]
    fn keepalives_and_comments_are_not_progress() {
        let mut scanner = EventScanner::new();
        assert!(!scanner.push(KEEPALIVE.as_bytes()));
        assert!(!scanner.push(b": ping\n\n"));
        let unnamed = "data: {\"type\":\"keepalive\"}\n\n";
        assert!(!scanner.push(unnamed.as_bytes()));
        assert!(scanner.push(CREATED.as_bytes()));
    }

    #[test]
    fn only_a_non_reasoning_output_item_arms_the_guard_however_it_is_chunked() {
        let whole = format!("{CREATED}{REASONING}{FUNCTION_CALL}");
        for split in 1..whole.len() {
            let (head, tail) = whole.as_bytes().split_at(split);
            let mut scanner = EventScanner::new();
            scanner.push(head);
            scanner.push(tail);
            assert!(scanner.producing_output, "split at {split}");
        }
        let mut scanner = EventScanner::new();
        scanner.push(format!("{CREATED}{REASONING}").as_bytes());
        assert!(!scanner.producing_output);
        scanner.push(FUNCTION_CALL.as_bytes());
        assert!(scanner.producing_output);
        // A later reasoning item is a new thinking phase.
        scanner.push(REASONING.replace("\n", "\r\n").as_bytes());
        assert!(!scanner.producing_output);
    }

    #[test]
    fn an_oversized_event_is_still_framed() {
        let big = format!(
            "event: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"delta\":\"{}\"}}\n\n",
            "x".repeat(10 * PROBE_BYTES)
        );
        let mut scanner = EventScanner::new();
        assert!(scanner.push(big.as_bytes()));
        assert!(!scanner.push(KEEPALIVE.as_bytes()));
    }

    fn guarded(
        limit: Duration,
    ) -> (
        futures::channel::mpsc::UnboundedSender<Result<Bytes, reqwest::Error>>,
        StallGuard,
    ) {
        let (sender, receiver) = futures::channel::mpsc::unbounded();
        (
            sender,
            StallGuard::with_limit(Box::pin(receiver), None, limit),
        )
    }

    fn send(
        sender: &futures::channel::mpsc::UnboundedSender<Result<Bytes, reqwest::Error>>,
        event: &str,
    ) {
        sender.unbounded_send(Ok(Bytes::from(event.to_owned()))).expect("send");
    }

    /// Regression for the 2026-10-06 hang: a tool call starts, then only
    /// keep-alives arrive. The relay must end so Codex retries.
    #[tokio::test(start_paused = true)]
    async fn a_tool_call_followed_only_by_keepalives_is_ended() {
        let limit = Duration::from_secs(180);
        let (sender, mut guard) = guarded(limit);
        for event in [CREATED, REASONING, FUNCTION_CALL] {
            send(&sender, event);
            assert_eq!(guard.next().await.expect("relayed").expect("ok"), event);
        }
        let stalled_at = tokio::time::Instant::now();
        let feeder = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(40)).await;
                if sender.unbounded_send(Ok(Bytes::from_static(KEEPALIVE.as_bytes()))).is_err() {
                    break;
                }
            }
        });
        let mut keepalives = 0;
        while let Some(chunk) = guard.next().await {
            assert_eq!(chunk.expect("ok"), KEEPALIVE);
            keepalives += 1;
        }
        assert_eq!(tokio::time::Instant::now() - stalled_at, limit);
        assert_eq!(keepalives, 4);
        drop(guard);
        feeder.await.expect("feeder");
    }

    #[tokio::test(start_paused = true)]
    async fn reasoning_behind_keepalives_and_steady_output_are_relayed_to_the_end() {
        let limit = Duration::from_secs(180);
        let (sender, mut guard) = guarded(limit);
        send(&sender, CREATED);
        send(&sender, REASONING);
        guard.next().await.expect("created").expect("ok");
        guard.next().await.expect("reasoning").expect("ok");
        // Twenty minutes of keep-alives while reasoning: not a stall.
        for _ in 0..40 {
            tokio::time::advance(Duration::from_secs(30)).await;
            send(&sender, KEEPALIVE);
            guard.next().await.expect("keepalive").expect("ok");
        }
        // Output that keeps progressing within the limit: not a stall.
        send(&sender, FUNCTION_CALL);
        guard.next().await.expect("call").expect("ok");
        for _ in 0..10 {
            tokio::time::advance(limit - Duration::from_secs(1)).await;
            send(&sender, ARGUMENTS);
            guard.next().await.expect("arguments").expect("ok");
        }
        send(&sender, COMPLETED);
        drop(sender);
        assert_eq!(
            guard.next().await.expect("completed").expect("ok"),
            COMPLETED
        );
        assert!(guard.next().await.is_none());
    }
}
