// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Active Proxy provider-neutral logical items and item-scoped assembly.
//!
//! This crate is the M2 "provider-neutral logical-item transaction seam" of
//! `milestones/Active-Proxy.milestones.org` and implements the "Provider
//! protocol decoder" and "Complete logical item buffer" of
//! `specs/Active-Proxy.md`:
//!
//! * [`item`] — immutable [`LogicalItem`]s (tool calls, text, file-write
//!   candidates), identifiers, lifecycle events, and usage, each retaining the
//!   raw-frame correlation needed for lossless pass-through.
//! * [`ItemAssembler`] — an item-scoped assembler for non-streaming JSON and
//!   SSE bodies of every JSON/SSE wire format the LLM API proxy intercepts
//!   (OpenAI Chat Completions, OpenAI Responses, Anthropic Messages, Gemini
//!   `generateContent`), with independent keying of parallel calls and
//!   mandatory typed [`AssemblyLimits`].
//! * [`ReleaseGate`] — in-order release that holds only the frames of
//!   unresolved items.
//!
//! The crate is a leaf library with no I/O and no clock; the proxy constructs
//! an assembler only for a session that opted into a non-`off` Active Proxy
//! mode, so the `off` path neither links nor runs any of it. The correction
//! plugin interface, item transactions, and the lossless re-encoder build on
//! these types (M2b); HTTP/2 DATA-frame correlation, WebSocket messages, and
//! cancellation propagation plug into [`ItemAssembler`] as additional frame
//! sources (M2c).

mod assembler;
mod event;
pub mod item;
mod json_span;
mod limits;
mod release;
mod sse;
#[cfg(test)]
mod test_log;
mod wire;

pub use assembler::{ItemAssembler, ItemSelection};
pub use event::{
    AbortCause, AssemblyEvent, CarriedRepresentation, FrameKind, FrameRecord, ItemFailure,
    ItemFailureKind, StreamFailure, StreamFailureKind,
};
pub use item::{
    ArgumentCarrier, ByteSpan, FileWriteCandidate, FileWriteShape, FrameId, ItemBody, ItemIdentity,
    ItemPosition, ItemRef, JsonArguments, LifecycleEvent, LifecycleKind, LogicalItem,
    NormalizedUsage, Representation, RepresentationRole, TextChannel, TextItem, ToolCallItem,
    ToolInput, Transport, UsageReport, WireFormat,
};
pub use limits::{AssemblyLimits, JsonShapeMeter, LimitKind, LimitViolation};
pub use release::ReleaseGate;
