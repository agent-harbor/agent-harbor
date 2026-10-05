// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Assembler output: raw frames with their item correlation, completed items,
//! typed failures, lifecycle, and usage.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::item::{
    ByteSpan, FrameId, ItemIdentity, ItemRef, LifecycleEvent, LogicalItem, RepresentationRole,
    Transport, UsageReport,
};
use crate::limits::LimitViolation;

/// Classification of one raw frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FrameKind {
    /// A complete non-streaming JSON body.
    JsonBody,
    /// An SSE event whose `data` the decoder understands.
    Event {
        /// SSE `event:` field, if any.
        event: Option<String>,
        /// Provider event type (`data.type`, or `chunk` for OpenAI Chat and
        /// Gemini, which carry no type field).
        data_type: String,
    },
    /// An SSE event of a type the decoder does not model. It is preserved and
    /// released in order but is never transformable.
    UnknownEvent {
        /// SSE `event:` field, if any.
        event: Option<String>,
        /// `data.type`, if the payload had one.
        data_type: Option<String>,
    },
    /// An SSE block without a `data` field (comments, keep-alives, `retry:`).
    Comment,
    /// The OpenAI-style `data: [DONE]` sentinel.
    DoneSentinel,
    /// A frame whose payload could not be decoded (not UTF-8, not JSON, or
    /// over the JSON shape limits). Preserved verbatim.
    Undecodable {
        /// Why decoding failed.
        reason: String,
    },
    /// Bytes left after the last complete SSE event when the stream ended.
    Trailing,
    /// Bytes passed through untouched after a stream-level failure.
    Bypass,
    /// A WebSocket control message (ping, pong, or close). It carries no
    /// item and is released in order.
    Control,
}

/// The kind of one complete WebSocket message (RFC 6455 §5.2 opcodes of a
/// whole message; continuation frames never appear in a complete message).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// A text message (UTF-8 payload).
    Text,
    /// A binary message.
    Binary,
    /// A ping.
    Ping,
    /// A pong.
    Pong,
    /// A close message; its payload is the RFC 6455 §5.5.1 close body.
    Close,
}

/// How a frame travels on its transport, which decides how its payload is
/// read and how it is sent downstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameCarrier {
    /// A contiguous slice of a byte-stream body (a JSON body or an SSE event,
    /// over HTTP/1.1 or in HTTP/2 DATA frames, whose boundaries carry no
    /// meaning).
    Body,
    /// One complete WebSocket message of this kind; `raw` is its payload.
    Message(MessageKind),
}

/// An item representation carried by a frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CarriedRepresentation {
    /// Item represented.
    pub item: ItemRef,
    /// Representation role.
    pub role: RepresentationRole,
    /// RFC 6901 pointer into the frame's JSON payload.
    pub pointer: String,
}

/// One raw provider frame and its item correlation.
///
/// Concatenating `raw` of every frame an assembler emits, in order, reproduces
/// the input bytes exactly. A frame may be released downstream as soon as every
/// earlier frame has been released and every item it carries has been resolved
/// (see [`crate::ReleaseGate`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameRecord {
    /// Frame handle.
    pub id: FrameId,
    /// Byte span of the frame in the decoded response body.
    pub span: ByteSpan,
    /// Exact frame bytes, including SSE field lines and the terminating blank
    /// line.
    pub raw: Arc<[u8]>,
    /// Frame classification.
    pub kind: FrameKind,
    /// Eligible item representations the frame carries.
    pub carries: Vec<CarriedRepresentation>,
    /// How the frame travels on its transport.
    pub carrier: FrameCarrier,
}

/// Cause of an explicit abort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortCause {
    /// The downstream agent connection closed.
    DownstreamDisconnect,
    /// The upstream provider request was cancelled or its connection failed.
    UpstreamCancelled,
}

/// Why an eligible item could not be completed. A failed item is never handed
/// onward as a complete item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemFailureKind {
    /// A mandatory limit was exceeded.
    #[error("{0}")]
    LimitExceeded(LimitViolation),
    /// The stream ended, or the provider reported a length/token cutoff,
    /// before the item was complete.
    #[error("item truncated: {detail}")]
    Truncated {
        /// What proved the truncation.
        detail: String,
    },
    /// The provider ended or failed the response (error event, failed status,
    /// content filter, refusal) while the item was open.
    #[error("provider terminated the item: {reason}")]
    ProviderTerminated {
        /// Provider reason.
        reason: String,
    },
    /// The response was aborted.
    #[error("item cancelled: {cause:?}")]
    Cancelled {
        /// Abort cause.
        cause: AbortCause,
    },
    /// Two representations of the same item disagree.
    #[error("inconsistent item representation: {detail}")]
    InconsistentRepresentation {
        /// What disagreed.
        detail: String,
    },
    /// An event the decoder does not model referenced the open item, so its
    /// completeness cannot be proven.
    #[error("unknown representation of an open item: {event_type}")]
    UnknownRepresentation {
        /// Event or delta type.
        event_type: String,
    },
    /// A frame that could not be decoded arrived while the item was open.
    #[error("undecodable frame {frame} while the item was open: {reason}")]
    UndecodableFrame {
        /// Frame that could not be decoded.
        frame: FrameId,
        /// Why.
        reason: String,
    },
    /// Item content arrived for an item whose opening event was never seen.
    #[error("representation of an item that was never opened: {detail}")]
    OrphanRepresentation {
        /// Routing key that could not be resolved.
        detail: String,
    },
    /// The item reused an identifier of another item in the same response,
    /// or a later representation changed its identifier.
    #[error("identifier conflict: {identifier}")]
    IdentifierConflict {
        /// Conflicting identifier.
        identifier: String,
    },
    /// The provider used a representation the assembler cannot assemble
    /// completely (for example Gemini streamed `partialArgs`).
    #[error("unsupported representation: {detail}")]
    UnsupportedRepresentation {
        /// What was unsupported.
        detail: String,
    },
    /// The whole stream fell back to raw pass-through.
    #[error("stream failed: {failure}")]
    StreamFailed {
        /// Stream failure.
        failure: StreamFailureKind,
    },
}

/// A typed item failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemFailure {
    /// Failed item.
    pub item: ItemRef,
    /// Identifiers known when the item failed.
    pub identity: ItemIdentity,
    /// Failure.
    pub kind: ItemFailureKind,
    /// Frame at which the failure was detected, if any.
    pub detected_at: Option<FrameId>,
}

/// Why a whole stream fell back to raw pass-through.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamFailureKind {
    /// A limit that bounds the decoder itself was exceeded.
    #[error("{0}")]
    LimitExceeded(LimitViolation),
    /// Input of another transport reached the assembler: byte-stream chunks
    /// for a WebSocket response, or a WebSocket message for a JSON or SSE
    /// body. The input and everything after it pass through untouched.
    #[error("{received:?} input for a {expected:?} assembler")]
    TransportMismatch {
        /// The assembler's transport.
        expected: Transport,
        /// The transport of the input.
        received: Transport,
    },
}

/// Why the decoder could not decode a frame's payload. The frame is
/// preserved verbatim as [`FrameKind::Undecodable`] either way.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UndecodableCause {
    /// The payload exceeds the JSON depth or token limit, so it was never
    /// parsed.
    #[error("{0}")]
    Limit(LimitViolation),
    /// The payload is not UTF-8 or not one JSON document.
    #[error("{reason}")]
    Malformed {
        /// The parser's reason.
        reason: String,
    },
}

/// A WebSocket response ended at a message the decoder could not decode
/// but that the shared terminal predicate (the one a bypassed response ends
/// at) reads as the response's terminal event.
///
/// The response ended, and every item still open failed with the
/// undecodable frame (a [`ItemFailureKind::LimitExceeded`] for a limit).
/// Nothing the decoder would have read from the event is reported: no
/// [`AssemblyEvent::Lifecycle`] (its status or error detail), no
/// [`AssemblyEvent::Usage`], not the response identifier it restates, and
/// no check of its output echoes against completed items. This event
/// records that loss instead of dropping it silently.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UndecodedTerminal {
    /// The terminal event's frame (a [`FrameKind::Undecodable`] frame).
    pub frame: FrameId,
    /// The terminal event type the predicate read (`response.completed`,
    /// `response.incomplete`, `response.failed` or `error`).
    pub event_type: String,
    /// The response identifier decoded from an earlier event of the
    /// response (`response.created`), if any; the terminal event's own copy
    /// was not decoded.
    pub response_id: Option<String>,
    /// Why the decoder could not decode the event.
    pub cause: UndecodableCause,
}

/// A stream-level failure: decoding stopped at `offset` and every later byte
/// is emitted as [`FrameKind::Bypass`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFailure {
    /// Failure.
    pub kind: StreamFailureKind,
    /// Body offset of the first byte that could not be decoded.
    pub offset: u64,
}

/// One assembler output event.
#[derive(Clone, Debug, PartialEq)]
pub enum AssemblyEvent {
    /// A raw frame. It precedes every other event the frame caused.
    Frame(FrameRecord),
    /// An eligible item completed. Its content is final and immutable.
    ItemCompleted(Arc<LogicalItem>),
    /// An eligible item failed and will never complete.
    ItemFailed(ItemFailure),
    /// A later representation of an already completed item disagrees with it.
    /// The completed item stays immutable; the consumer must treat this like a
    /// failure of the item's transaction.
    RepresentationConflict {
        /// Completed item.
        item: ItemRef,
        /// Frame with the disagreeing representation.
        frame: FrameId,
        /// What disagreed.
        detail: String,
    },
    /// A lifecycle transition.
    Lifecycle(LifecycleEvent),
    /// Provider usage.
    Usage(UsageReport),
    /// The stream fell back to raw pass-through.
    StreamFailed(StreamFailure),
    /// A WebSocket response ended at a terminal event the decoder could not
    /// decode; what it would have reported is lost.
    UndecodedTerminal(UndecodedTerminal),
}
