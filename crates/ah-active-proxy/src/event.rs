// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Assembler output: raw frames with their item correlation, completed items,
//! typed failures, lifecycle, and usage.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::item::{
    ByteSpan, FrameId, ItemIdentity, ItemRef, LifecycleEvent, LogicalItem, RepresentationRole,
    UsageReport,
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
}

/// Cause of an explicit abort.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
}
