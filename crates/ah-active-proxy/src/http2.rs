// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP/2 response streams: the frame source and the DATA-frame sink.
//!
//! An HTTP/2 response body is the same JSON or SSE byte stream as over
//! HTTP/1.1, carried in DATA frames (RFC 9113 §6.1). DATA-frame boundaries
//! carry no meaning, so the source feeds each frame's payload to the
//! [`ItemAssembler`] as one more arbitrary chunk; HTTP/2 adds only
//! stream-level framing:
//!
//! * `END_STREAM` on a DATA frame, or a trailing HEADERS frame (trailers,
//!   which always carry `END_STREAM`, RFC 9113 §8.1), ends the body: the
//!   assembler finishes, so an item still open fails as truncated.
//! * `RST_STREAM` from the upstream server ends the stream abnormally
//!   (RFC 9113 §6.4): the response is aborted as
//!   [`AbortCause::UpstreamCancelled`].
//! * Once the stream ended, the peer may send no further DATA or HEADERS
//!   (RFC 9113 §5.1, "half-closed (remote)"); such a frame is a typed
//!   [`Http2StreamError`] and is not assembled.
//!
//! The types are the MITM's own: `h2::RecvStream` yields each DATA payload as
//! `bytes::Bytes` and trailers as an `http::HeaderMap`
//! (`crates/llm-api-proxy/src/mitm.rs`, `send_h2_upstream_response_stream`
//! and `send_h2_data`). An `RST_STREAM` error code is passed as its `u32`
//! value (`h2::Reason` is a lossless `u32` newtype), so this I/O-free crate
//! does not link the `h2` runtime.
//!
//! The sink turns released frames back into DATA frames. A released frame's
//! bytes are shared, never copied (`Bytes::from_owner` over the frame's
//! `Arc<[u8]>`), so an unchanged frame reaches the wire as the assembler's own
//! allocation. A frame longer than the peer's `SETTINGS_MAX_FRAME_SIZE`
//! (RFC 9113 §6.5.2) is re-chunked into zero-copy slices; a re-encoded frame
//! may be longer than the provider's, and that is the only re-chunking HTTP/2
//! needs. `END_STREAM` and the trailers are deferred until every frame of the
//! response has been released, so the downstream stream never ends before a
//! withheld item.

use std::time::Instant;

use bytes::Bytes;
use http::HeaderMap;

use crate::assembler::ItemAssembler;
use crate::event::{AbortCause, AssemblyEvent};
use crate::rewriter::{ReleasedFrame, ResponseRewriter};

/// How the upstream HTTP/2 stream ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Http2End {
    /// `END_STREAM` on a DATA frame (possibly an empty one).
    EndStream,
    /// A trailing HEADERS frame with these fields.
    Trailers(HeaderMap),
    /// `RST_STREAM` with this error code (RFC 9113 §7).
    Reset(u32),
}

/// A frame the upstream sent after its stream ended.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Http2StreamError {
    /// DATA or trailers after `END_STREAM`, trailers or `RST_STREAM`.
    #[error("HTTP/2 {frame} frame after the stream ended ({end:?})")]
    FrameAfterEnd {
        /// The offending frame type.
        frame: &'static str,
        /// How the stream had ended.
        end: Http2End,
    },
}

/// The upstream side of one HTTP/2 response stream.
#[derive(Debug)]
pub struct Http2ResponseSource {
    assembler: ItemAssembler,
    end: Option<Http2End>,
}

impl Http2ResponseSource {
    /// A source feeding `assembler`, which was built for the response's
    /// JSON or SSE body.
    pub fn new(assembler: ItemAssembler) -> Self {
        Self {
            assembler,
            end: None,
        }
    }

    /// The assembler.
    pub fn assembler(&self) -> &ItemAssembler {
        &self.assembler
    }

    /// How the upstream stream ended, once it did.
    pub fn end(&self) -> Option<&Http2End> {
        self.end.as_ref()
    }

    fn open(&self, frame: &'static str) -> Result<(), Http2StreamError> {
        match &self.end {
            None => Ok(()),
            Some(end) => Err(Http2StreamError::FrameAfterEnd {
                frame,
                end: end.clone(),
            }),
        }
    }

    /// One DATA frame payload received at `now`; `end_stream` is its
    /// `END_STREAM` flag.
    pub fn data(
        &mut self,
        payload: &[u8],
        end_stream: bool,
        now: Instant,
    ) -> Result<Vec<AssemblyEvent>, Http2StreamError> {
        self.open("DATA")?;
        let mut events = self.assembler.push(payload, now);
        if end_stream {
            self.end = Some(Http2End::EndStream);
            events.extend(self.assembler.finish(now));
        }
        Ok(events)
    }

    /// The trailing HEADERS frame, which ends the stream.
    pub fn trailers(
        &mut self,
        trailers: HeaderMap,
        now: Instant,
    ) -> Result<Vec<AssemblyEvent>, Http2StreamError> {
        self.open("HEADERS")?;
        self.end = Some(Http2End::Trailers(trailers));
        Ok(self.assembler.finish(now))
    }

    /// `RST_STREAM` from the upstream server. Before the stream ended, the
    /// provider response is cancelled. After a complete response (an
    /// `END_STREAM` or trailers) a server may still reset the stream, with
    /// `NO_ERROR`, only to stop the request upload (RFC 9113 §8.1); that
    /// changes nothing about the response and is accepted.
    pub fn reset(&mut self, reason: u32) -> Result<Vec<AssemblyEvent>, Http2StreamError> {
        match &self.end {
            None => {
                self.end = Some(Http2End::Reset(reason));
                Ok(self.assembler.abort(AbortCause::UpstreamCancelled))
            }
            Some(Http2End::EndStream | Http2End::Trailers(_)) => Ok(Vec::new()),
            Some(end @ Http2End::Reset(_)) => Err(Http2StreamError::FrameAfterEnd {
                frame: "RST_STREAM",
                end: end.clone(),
            }),
        }
    }

    /// Abort the response for `cause` (a downstream disconnect, or an
    /// upstream connection failure that reached no `RST_STREAM`). The
    /// upstream stream end, if any, is kept.
    pub fn abort(&mut self, cause: AbortCause) -> Vec<AssemblyEvent> {
        self.assembler.abort(cause)
    }

    /// Enforce the buffering-duration limit at `now`.
    pub fn poll(&mut self, now: Instant) -> Vec<AssemblyEvent> {
        self.assembler.poll(now)
    }
}

/// One frame for the downstream HTTP/2 stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Http2Frame {
    /// A DATA frame.
    Data {
        /// Payload: a zero-copy view of a released frame's bytes.
        payload: Bytes,
        /// The `END_STREAM` flag.
        end_stream: bool,
    },
    /// The trailing HEADERS frame (with `END_STREAM`).
    Trailers(HeaderMap),
    /// `RST_STREAM` with this error code.
    Reset(u32),
}

/// The downstream side of one HTTP/2 response stream.
#[derive(Debug)]
pub struct Http2ResponseSink {
    max_frame_size: usize,
    ended: bool,
}

impl Http2ResponseSink {
    /// The initial `SETTINGS_MAX_FRAME_SIZE` (RFC 9113 §6.5.2).
    pub const DEFAULT_MAX_FRAME_SIZE: u32 = 16_384;
    /// The largest `SETTINGS_MAX_FRAME_SIZE` a peer may advertise.
    pub const LARGEST_MAX_FRAME_SIZE: u32 = 16_777_215;

    /// A sink for a peer that advertised `max_frame_size`, clamped to the
    /// range RFC 9113 §6.5.2 allows.
    pub fn new(max_frame_size: u32) -> Self {
        let size = max_frame_size.clamp(Self::DEFAULT_MAX_FRAME_SIZE, Self::LARGEST_MAX_FRAME_SIZE);
        Self {
            max_frame_size: usize::try_from(size).unwrap_or(usize::MAX),
            ended: false,
        }
    }

    /// Whether the downstream stream has ended.
    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// DATA frames for `released`, in order, none longer than the maximum
    /// frame size. Nothing is sent once the stream has ended (RFC 9113
    /// §5.1).
    pub fn send(&mut self, released: Vec<ReleasedFrame>) -> Vec<Http2Frame> {
        if self.ended {
            return Vec::new();
        }
        let mut frames = Vec::new();
        for frame in released {
            let length = frame.bytes.len();
            let bytes = Bytes::from_owner(frame.bytes);
            let mut start = 0;
            while start < length {
                let end = length.min(start + self.max_frame_size);
                frames.push(Http2Frame::Data {
                    payload: bytes.slice(start..end),
                    end_stream: false,
                });
                start = end;
            }
        }
        frames
    }

    /// End the downstream stream the way the upstream stream ended, once
    /// `rewriter` holds no frame. An upstream reset is propagated at once:
    /// frames still withheld are never sent. Returns `None` while a frame is
    /// still withheld after a normal end (a pending or blocked item); the
    /// caller must not end the stream then. A disconnected downstream needs
    /// no frame.
    pub fn finish(
        &mut self,
        end: &Http2End,
        rewriter: &ResponseRewriter,
    ) -> Option<Vec<Http2Frame>> {
        if self.ended || rewriter.is_disconnected() {
            self.ended = true;
            return Some(Vec::new());
        }
        let frame = match end {
            Http2End::Reset(reason) => Http2Frame::Reset(*reason),
            _ if rewriter.held_frames() > 0 => return None,
            Http2End::EndStream => Http2Frame::Data {
                payload: Bytes::new(),
                end_stream: true,
            },
            Http2End::Trailers(trailers) => Http2Frame::Trailers(trailers.clone()),
        };
        self.ended = true;
        Some(vec![frame])
    }
}
