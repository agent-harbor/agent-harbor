// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Server-Sent Events stream read over a [`RestClient`]'s own HTTP
//! connection pool (Federated-Remote-Daemon M1).
//!
//! [`crate::sse::SessionEventStream`] connects through `eventsource-client`,
//! which dials its own connection. The local daemon's upstream connection pool
//! needs the opposite: its long-lived stream must ride the *same* connection as
//! every other request it sends to that server (HTTP/2 multiplexes them onto
//! one TCP/TLS connection), and its credential must be renewed by the same
//! [`crate::CredentialRenewal`] hook. [`RestClient::open_event_stream`] sends
//! the request through the client's single authenticated send path, and
//! [`EventStream`] decodes the body with [`SseDecoder`].
//!
//! The decoder follows the WHATWG "event stream interpretation" rules
//! (<https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>):
//! lines end in LF, CR or CRLF; a line starting with `:` is a comment; a blank
//! line dispatches the buffered event; `data` lines are joined with LF.
//! Comments are surfaced (as [`SseItem::Comment`]) because a server's
//! keep-alive comments are exactly what a liveness watchdog wants to see.

use std::pin::Pin;
use std::task::{Context, Poll};

use futures::Stream;
use futures::StreamExt;
use reqwest::{Response, Version};

use crate::error::{RestClientError, RestClientResult};

/// Upper bound on one buffered line or one event's accumulated data. A server
/// that streams an unterminated line forever would otherwise grow the buffer
/// without limit; exceeding it ends the stream with an error.
pub const MAX_SSE_EVENT_BYTES: usize = 1024 * 1024;

/// One dispatched Server-Sent Event.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    /// The `event:` field, or `None` for the default `message` type.
    pub event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub data: String,
    /// The last `id:` field seen in this event, if any.
    pub id: Option<String>,
}

/// One unit read from an event stream: a dispatched event, or a comment line
/// (typically a keep-alive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    Event(SseEvent),
    Comment(String),
}

/// Incremental `text/event-stream` decoder: feed it body chunks, get back the
/// events and comments they complete.
#[derive(Debug)]
pub struct SseDecoder {
    /// The largest line or event accepted ([`MAX_SSE_EVENT_BYTES`] unless set
    /// with [`SseDecoder::with_max_bytes`]).
    max_bytes: usize,
    /// Bytes of the current, not yet terminated line.
    line: Vec<u8>,
    /// The previous chunk ended in CR, so a leading LF of the next chunk is
    /// the second half of a CRLF terminator, not an empty line.
    pending_cr: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
    id: Option<String>,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::with_max_bytes(MAX_SSE_EVENT_BYTES)
    }
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// A decoder that accepts lines and events of up to `max_bytes`, for a
    /// stream whose events may be larger than [`MAX_SSE_EVENT_BYTES`] (the
    /// account limits snapshot of a whole fleet, milestone AL40).
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            line: Vec::new(),
            pending_cr: false,
            event: None,
            data: String::new(),
            has_data: false,
            id: None,
        }
    }

    /// Decode `chunk`, returning every item it completes. Fails when a line or
    /// an event exceeds the decoder's limit ([`MAX_SSE_EVENT_BYTES`] by default).
    pub fn push(&mut self, chunk: &[u8]) -> RestClientResult<Vec<SseItem>> {
        let mut items = Vec::new();
        for &byte in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\n' => self.finish_line(&mut items)?,
                b'\r' => {
                    self.pending_cr = true;
                    self.finish_line(&mut items)?;
                }
                other => {
                    if self.line.len() >= self.max_bytes {
                        return Err(RestClientError::Sse(
                            "event stream line exceeds the size limit".to_string(),
                        ));
                    }
                    self.line.push(other);
                }
            }
        }
        Ok(items)
    }

    fn finish_line(&mut self, items: &mut Vec<SseItem>) -> RestClientResult<()> {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        if line.is_empty() {
            // Dispatch. An event with no data lines is discarded, per spec.
            if self.has_data {
                items.push(SseItem::Event(SseEvent {
                    event: self.event.take(),
                    data: std::mem::take(&mut self.data),
                    id: self.id.take(),
                }));
            } else {
                self.event = None;
                self.id = None;
            }
            self.has_data = false;
            return Ok(());
        }
        if let Some(comment) = line.strip_prefix(':') {
            items.push(SseItem::Comment(comment.trim_start().to_string()));
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
                if self.data.len() > self.max_bytes {
                    return Err(RestClientError::Sse(
                        "event stream event exceeds the size limit".to_string(),
                    ));
                }
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_string()),
            // `retry` and unknown fields are ignored: reconnect timing belongs
            // to the caller's own backoff policy.
            _ => {}
        }
        Ok(())
    }
}

type ItemStream = Pin<Box<dyn Stream<Item = RestClientResult<SseItem>> + Send>>;

/// An open event stream on a [`crate::RestClient`]'s connection pool
/// ([`crate::RestClient::open_event_stream`]).
///
/// Yields every event and comment until the server ends the response (the
/// stream then ends) or the transport fails (one `Err`, then the end).
pub struct EventStream {
    version: Version,
    items: ItemStream,
    /// What [`Self::holding`] keeps alive for as long as the stream is.
    held: Vec<Box<dyn std::any::Any + Send + Sync>>,
}

impl EventStream {
    /// Wrap a successful `text/event-stream` response.
    pub(crate) fn from_response(response: Response) -> Self {
        let version = response.version();
        let body = response.bytes_stream();
        let items = futures::stream::unfold(
            (
                body,
                SseDecoder::new(),
                std::collections::VecDeque::new(),
                false,
            ),
            |(mut body, mut decoder, mut queued, mut failed)| async move {
                loop {
                    if let Some(item) = queued.pop_front() {
                        return Some((Ok(item), (body, decoder, queued, failed)));
                    }
                    if failed {
                        return None;
                    }
                    match body.next().await {
                        Some(Ok(chunk)) => match decoder.push(&chunk) {
                            Ok(items) => queued.extend(items),
                            Err(err) => {
                                failed = true;
                                return Some((Err(err), (body, decoder, queued, failed)));
                            }
                        },
                        Some(Err(err)) => {
                            failed = true;
                            return Some((
                                Err(RestClientError::Http(err)),
                                (body, decoder, queued, failed),
                            ));
                        }
                        None => return None,
                    }
                }
            },
        );
        Self {
            version,
            items: Box::pin(items),
            held: Vec::new(),
        }
    }

    /// Keep `value` alive for as long as this stream is, and drop it with the
    /// stream, however the stream ends: consumed, dropped, or dropped with the
    /// task that held it. A caller that counts its open streams keeps its
    /// count's guard here, so no way the stream ends leaves it counted.
    #[must_use]
    pub fn holding(mut self, value: impl std::any::Any + Send + Sync) -> Self {
        self.held.push(Box::new(value));
        self
    }

    /// The HTTP version the server answered with: `HTTP/2` when the stream is
    /// multiplexed on a shared connection, `HTTP/1.1` when it holds one.
    pub fn version(&self) -> Version {
        self.version
    }

    /// [`Self::version`] as a label for status reports (`HTTP/2`, `HTTP/1.1`).
    pub fn protocol_label(&self) -> &'static str {
        match self.version {
            Version::HTTP_2 => "HTTP/2",
            Version::HTTP_11 => "HTTP/1.1",
            Version::HTTP_10 => "HTTP/1.0",
            Version::HTTP_09 => "HTTP/0.9",
            Version::HTTP_3 => "HTTP/3",
            _ => "unknown",
        }
    }
}

impl Stream for EventStream {
    type Item = RestClientResult<SseItem>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.items.as_mut().poll_next(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(items: Vec<SseItem>) -> Vec<SseEvent> {
        items
            .into_iter()
            .filter_map(|item| match item {
                SseItem::Event(event) => Some(event),
                SseItem::Comment(_) => None,
            })
            .collect()
    }

    #[test]
    fn decodes_events_split_across_chunks() {
        let mut decoder = SseDecoder::new();
        assert!(decoder.push(b"event: tick\nda").unwrap().is_empty());
        let items = decoder.push(b"ta: {\"a\":1}\nid: 7\n\n").unwrap();
        assert_eq!(
            events(items),
            vec![SseEvent {
                event: Some("tick".to_string()),
                data: "{\"a\":1}".to_string(),
                id: Some("7".to_string()),
            }]
        );
    }

    #[test]
    fn joins_multiline_data_and_accepts_crlf_split_across_chunks() {
        let mut decoder = SseDecoder::new();
        let mut items = decoder.push(b"data: one\r").unwrap();
        items.extend(decoder.push(b"\ndata: two\r\n\r").unwrap());
        items.extend(decoder.push(b"\n").unwrap());
        assert_eq!(
            events(items),
            vec![SseEvent {
                event: None,
                data: "one\ntwo".to_string(),
                id: None,
            }]
        );
    }

    #[test]
    fn surfaces_comments_and_drops_events_without_data() {
        let mut decoder = SseDecoder::new();
        let items = decoder.push(b":keep-alive\n\nevent: empty\n\n").unwrap();
        assert_eq!(items, vec![SseItem::Comment("keep-alive".to_string())]);
    }

    #[test]
    fn rejects_an_unterminated_line_beyond_the_limit() {
        let mut decoder = SseDecoder::new();
        let chunk = vec![b'a'; MAX_SSE_EVENT_BYTES + 1];
        assert!(decoder.push(&chunk).is_err());
    }

    /// A decoder accepts lines and events of up to its limit
    /// ([`SseDecoder::with_max_bytes`]): an event of exactly the limit,
    /// however its data lines split it, and a line of exactly the limit
    /// pass; one byte more of either is refused.
    #[test]
    fn an_event_or_a_line_of_the_limit_passes_and_one_byte_more_fails() {
        // Two data lines joined with `\n`: 8 + 1 + 7 = 16 bytes of data.
        let mut decoder = SseDecoder::with_max_bytes(16);
        let items = decoder.push(b"data: aaaaaaaa\ndata: bbbbbbb\n\n").unwrap();
        assert_eq!(
            events(items),
            vec![SseEvent {
                event: None,
                data: "aaaaaaaa\nbbbbbbb".to_string(),
                id: None,
            }]
        );
        // 8 + 1 + 8 = 17 bytes.
        let mut decoder = SseDecoder::with_max_bytes(16);
        assert!(decoder.push(b"data: aaaaaaaa\ndata: bbbbbbbb\n\n").is_err());

        // A line of 16 bytes, then one of 17.
        let mut decoder = SseDecoder::with_max_bytes(16);
        let items = decoder.push(b"data: 0123456789\n\n").unwrap();
        assert_eq!(events(items)[0].data, "0123456789");
        let mut decoder = SseDecoder::with_max_bytes(16);
        assert!(decoder.push(b"data: 0123456789A\n").is_err());
    }

    /// A stream reports the HTTP version the server answered with, and names
    /// it for status reports.
    #[test]
    fn a_stream_reports_and_names_the_http_version_of_its_answer() {
        for (version, label) in [
            (Version::HTTP_2, "HTTP/2"),
            (Version::HTTP_11, "HTTP/1.1"),
            (Version::HTTP_10, "HTTP/1.0"),
            (Version::HTTP_09, "HTTP/0.9"),
            (Version::HTTP_3, "HTTP/3"),
        ] {
            let answer = axum::http::Response::builder()
                .version(version)
                .header("content-type", "text/event-stream")
                .body(Vec::<u8>::new())
                .expect("a response");
            let stream = EventStream::from_response(Response::from(answer));
            assert_eq!(stream.version(), version);
            assert_eq!(stream.protocol_label(), label);
        }
    }
}
