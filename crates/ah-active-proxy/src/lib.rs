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
//! * [`CorrectionPlugin`] and [`DecisionPipeline`] — the one asynchronous
//!   correction interface and the host-owned pipeline every built-in rule
//!   and plugin adapter goes through ("Programmable correction interface").
//! * [`ItemTransaction`] — the immutable provider-original item, private
//!   candidate revisions, proposals that must name their input revision and
//!   keyed precondition [`ItemDigest`], and a single commit point.
//! * [`ResponseRewriter`] — settles each transaction (the single commit or
//!   rollback), releases unchanged frames as the identical raw bytes, and
//!   re-encodes every representation of a committed correction ("Provider
//!   protocol encoder").
//!
//! * [`Http2ResponseSource`] / [`Http2ResponseSink`] and [`websocket`] — the
//!   HTTP/2 and WebSocket frame sources and sinks (M2c): DATA frames,
//!   trailers, `END_STREAM` and `RST_STREAM`, and one WebSocket message per
//!   provider event, over the same decoders, release gate and encoder.
//! * [`CancelSignal`] — upstream cancellation and downstream disconnect
//!   propagated through every in-flight item transaction (M2c), with the
//!   `item/cancel` notification [`CorrectionPlugin::cancel`].
//! * [`shield`] — the department shield pattern registry (`iban`, `routing_number`,
//!   `tax_id_ein_ssn`, `stripe_live_key`, `crm_contact_pii`,
//!   `contract_signatory_pii`) and its reversible, trust-class-gated tokenizer
//!   (Department SaaS Connectors M2).
//!
//! * [`telemetry`] (feature `otel`) — the `ah.active_proxy.transaction`
//!   OpenTelemetry span of each item transaction, a child of the exchange's
//!   LLM generation span (`specs/OpenTelemetry-Observability-Export.md`).
//!
//! The crate is a leaf library with no I/O and no clock (the `otel` feature's
//! span timestamps are read through `ah_otel`); the proxy constructs an
//! assembler only for a session that opted into a non-`off` Active Proxy
//! mode, so the `off` path neither links nor runs any of it.

mod assembler;
mod cancel;
mod digest;
mod encoder;
mod event;
mod http2;
pub mod item;
mod json_span;
mod limits;
mod pipeline;
mod plain_json;
mod release;
mod rewriter;
mod settlement;
pub mod shield;
mod sse;
#[cfg(feature = "otel")]
pub mod telemetry;
#[cfg(test)]
mod test_log;
mod transaction;
pub mod websocket;
mod wire;

pub use assembler::{ItemAssembler, ItemSelection};
pub use cancel::CancelSignal;
pub use digest::{DigestKey, ItemDigest};
pub use encoder::EncodeError;
pub use event::{
    AbortCause, AssemblyEvent, CarriedRepresentation, FrameCarrier, FrameKind, FrameRecord,
    ItemFailure, ItemFailureKind, MessageKind, StreamFailure, StreamFailureKind, UndecodableCause,
    UndecodedTerminal,
};
pub use http2::{Http2End, Http2Frame, Http2ResponseSink, Http2ResponseSource, Http2StreamError};
pub use item::{
    ArgumentCarrier, ByteSpan, FileWriteCandidate, FileWriteShape, FrameId, ItemBody, ItemIdentity,
    ItemPosition, ItemRef, JsonArguments, LifecycleEvent, LifecycleKind, LogicalItem,
    NormalizedUsage, Representation, RepresentationRole, TextChannel, TextItem, ToolCallItem,
    ToolInput, Transport, UsageReport, WireFormat,
};
pub use limits::{AssemblyLimits, JsonShapeMeter, LimitKind, LimitViolation};
pub use pipeline::{
    CancelNotice, CorrectionPlugin, DecisionKind, DecisionPipeline, Disposition, EvaluationRequest,
    HostFailure, ItemDecision, PipelineMode, PipelineOutcome, PipelineStage, PluginFuture,
    StageDecision, StageRecord, StageResult,
};
pub use release::ReleaseGate;
pub use rewriter::{ReleasedFrame, ResponseRewriter};
pub use settlement::{DeliveredTurn, TurnSettlement, deliver_settled_turn, settle_turn_usage};
pub use transaction::{
    AppliedRule, CandidateRevision, CandidateSnapshot, CommittedCorrection, ItemTransaction,
    Proposal, ProposalRejection, Replacement, RuleRevision, StageOrdinal,
};
