// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client for receiving expected event notifications from llm-api-proxy.
//!
//! This module provides a client that connects to the llm-api-proxy notification
//! socket and receives expected events (tool_use blocks from LLM responses).
//!
//! # Protocol
//!
//! The wire protocol uses length-prefixed SSZ encoding:
//! - Message format: [4-byte little-endian length][raw SSZ bytes]
//! - Server sends `ExpectedEventRequest` messages
//! - Client responds with `ExpectedEventResponse` messages
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_core::expected_events_client::ExpectedEventsClient;
//! use std::path::Path;
//!
//! let mut client = ExpectedEventsClient::connect(Path::new("/tmp/llm-events.sock")).await?;
//!
//! loop {
//!     match client.recv_event().await {
//!         Ok(event) => {
//!             println!("Received expected event: {}", event.tool_name_str()?);
//!             client.send_ack(event.event_index).await?;
//!         }
//!         Err(e) => {
//!             eprintln!("Error receiving event: {}", e);
//!             break;
//!         }
//!     }
//! }
//! ```

use ah_ipc::{self, BoxedIpcStream};
use ssz::{Decode, Encode};
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::io;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};

/// Error type for expected events client operations.
#[derive(Debug, thiserror::Error)]
pub enum ExpectedEventsClientError {
    /// IO error during socket communication.
    #[error("IO error: {0}")]
    Io(#[from] io::Error),

    /// SSZ decoding error.
    #[error("SSZ decode error: {0}")]
    Decode(String),

    /// Received unexpected message type.
    #[error("Unexpected message type: expected Event, got SessionEnd")]
    UnexpectedSessionEnd,

    /// UTF-8 decoding error for string fields.
    #[error("UTF-8 error: {0}")]
    Utf8(#[from] std::str::Utf8Error),

    /// Connection was closed by the server.
    #[error("Connection closed by server")]
    ConnectionClosed,
}

/// Expected event notification sent from proxy to listeners.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventRequest {
    /// A new expected event was extracted from an LLM response.
    Event(ExpectedEventData),
    /// The LLM response is complete (session/turn ended).
    SessionEnd(Vec<u8>),
    /// Full LLM API call notification (for comprehensive request tracking).
    ///
    /// Must remain SSZ-compatible with the proxy-side `ExpectedEventRequest`
    /// enum; the recorder consumes this variant into durable AHR `LlmRequest`
    /// session events.
    LlmApiCall(LlmApiCallData),
    /// Sub-agent boundary notification (start or end of sub-agent context).
    ///
    /// Emitted when the proxy detects a system prompt change, indicating
    /// that a sub-agent has been spawned or has returned control to the
    /// main agent.
    SubAgentBoundary(SubAgentBoundaryData),
    /// A tool result was observed in a client request before the next LLM
    /// response is returned.
    ToolResult(ExpectedEventData),
    /// An Outbound Secret Shielding observability event.
    ///
    /// Mirrors the proxy-side variant so SSZ union indices stay aligned. The
    /// recorder consumes this to write `SecretShielded` / `SecretLeakBlocked` /
    /// `SecretShieldDegraded` RecAgentEvent records. The secret **value is never
    /// carried** — only its neutral placeholder name, counts, direction, and a
    /// non-sensitive reason.
    Shielding(ShieldingEventData),
    /// An agent-initiated question the proxy extracted from a genuine question
    /// tool call BEFORE the agent rendered it (the earliest signal).
    ///
    /// Mirrors the proxy-side variant so SSZ union indices stay aligned. The
    /// recorder consumes this to give the native-TUI question pipe the
    /// authoritative question content (prompt, kind, options, `tool_use_id`) —
    /// the recognizer then only signals readiness + confirmation.
    QuestionAsked(QuestionEventData),
    /// Prevented-halt evidence: the proxy absorbed a provider overload inside
    /// one request instead of letting it end the agent's turn
    /// (`specs/Halt-Discovery.md` § "Provider overload absorption", counted
    /// as "Rate-limit absorbed" by `specs/Prevented-Halts-Metric.md`). The
    /// recorder writes it to the session's AHR file as a
    /// `ProxyRateLimitAbsorbed` session event. Appended last so the SSZ union
    /// indices of the earlier variants are unchanged.
    RateLimitAbsorbed(RateLimitAbsorbedData),
    /// One chunk of the full LLM traffic the proxy captured for the AHR
    /// file, or the notice that the capture reached its size cap
    /// (`specs/Halt-Discovery.md` § "LLM traffic capture in AHR"). Appended
    /// last so the SSZ union indices of the earlier variants are unchanged.
    LlmTraffic(LlmTrafficData),
    /// A session-silence incident the proxy raised or closed
    /// (`specs/Halt-Discovery.md` § "Session silence detection", HD-AREQ2):
    /// the session has sent no LLM request for the configured threshold, or
    /// new traffic has closed the incident that said so. Appended last so the
    /// SSZ union indices of the earlier variants are unchanged.
    ProxySilence(ProxySilenceData),
    /// A record of one of the session's LLM traffic sources from the device
    /// relay of a remote-relay launch (`specs/LLM-Traffic-Sources.md`): its
    /// sources declaration, a batch of the remote proxy's request records,
    /// a batch of its own tunnel records, or a source's status. The recorder
    /// writes it as a `SessionEvent::Orchestration` of the same `kind`.
    /// Appended last so the SSZ union indices of the earlier variants are
    /// unchanged.
    TrafficSourceRecords(TrafficSourceRecordsData),
    /// When the response of the [`Self::LlmApiCall`] that follows began
    /// streaming its usage. Mirrors the proxy's variant; sent only to a
    /// recorder that declared it reads it ([`NOTIFICATION_USAGE_TIMING_ENV`]).
    /// [`ExpectedEventsClient::recv_request`] folds it into that call's
    /// [`LlmUsageFacts::first_usage_at_ns`] and never returns it. Appended
    /// last so the SSZ union indices of the earlier variants are unchanged.
    LlmUsageTiming(LlmUsageTimingData),
    /// A spend circuit-breaker signal of the session
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"): the recorder writes
    /// `SessionEvent::SpendWarning` for a soft threshold and
    /// `SessionEvent::BudgetCircuitBreakerTripped` for a tripped breaker.
    /// Appended last so the SSZ union indices of the earlier variants are
    /// unchanged. The proxy's copy of this enum carries the same layout.
    SpendSignal(SpendSignalData),
    /// What answer was held in the [`Self::RateLimitAbsorbed`] episode that
    /// follows it (Session-Analytics M7 D2). Mirrors the proxy's variant;
    /// sent only to a recorder that declared it reads it
    /// ([`NOTIFICATION_HOLD_REASON_ENV`]).
    /// [`ExpectedEventsClient::recv_request`] folds it into that episode's
    /// [`RateLimitAbsorbedData::reason`] and never returns it. Appended last
    /// so the SSZ union indices of the earlier variants are unchanged.
    RateLimitAbsorbedReason(RateLimitAbsorbedReasonData),
    /// A held provider-overload sequence of the session (HD-AREQ6,
    /// `specs/Halt-Discovery.md` § "Resuming after an overload the proxy
    /// could not absorb"): a hand-off the proxy delivered, another error that
    /// answered a request of the sequence (which goes on), or the answer that
    /// ended the sequence. The recorder writes it as
    /// `SessionEvent::ProxyOverloadHold`. Sent only to a recorder that
    /// declared it reads it ([`NOTIFICATION_OVERLOAD_HOLD_ENV`]). Appended
    /// last so the SSZ union indices of the earlier variants are unchanged;
    /// the proxy's copy of this enum carries the same layout.
    OverloadHold(OverloadHoldData),
    /// The proxy's answer to this connection's own
    /// [`ExpectedEventResponse::OverloadProbe`] (HD-AREQ6,
    /// `specs/Halt-Discovery.md` → "Probe before prompting"). The proxy
    /// writes it only on the connection that asked, never broadcast, so a
    /// recorder that does not probe never receives one.
    /// [`ExpectedEventsClient::recv_request`] hands it to the waiting
    /// [`OverloadProber::probe`] and never returns it. Appended last so the
    /// SSZ union indices of the earlier variants are unchanged; the proxy's
    /// copy of this enum carries the same layout.
    OverloadProbeResult(OverloadProbeResultData),
    /// The provider refused the agent's login: the proxy passed a provider
    /// `401` on to the agent (NI-AREQ3, `specs/Session-Activity-States.md`
    /// § An expired login). The recorder applies it to the session's
    /// activity as `Signal::LoginRejected`. Sent only to a recorder that
    /// declared it reads it ([`NOTIFICATION_LOGIN_REJECTED_ENV`]). Appended
    /// last so the SSZ union indices of the earlier variants are unchanged;
    /// the proxy's copy of this enum carries the same layout.
    LoginRejected(LoginRejectedData),
}

/// See [`ExpectedEventRequest::LoginRejected`]; the layout is the proxy's
/// `LoginRejectedData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LoginRejectedData {
    /// The Agent Harbor session (UTF-8), when the proxy knows it.
    pub session_id: Vec<u8>,
    /// The proxy's id of the refused request (UTF-8).
    pub upstream_request_id: Vec<u8>,
    /// The provider host that refused the login (UTF-8).
    pub provider_host: Vec<u8>,
    /// When the proxy passed the refusal on (proxy clock, epoch ns).
    pub received_at_ns: u64,
}

/// See [`ExpectedEventResponse::OverloadProbe`]; the layout is the proxy's
/// `OverloadProbeData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadProbeData {
    /// The held sequence (UTF-8), as its [`OverloadHoldData::sequence_id`].
    pub sequence_id: Vec<u8>,
    /// The recorder's id of this probe, echoed in the answer.
    pub probe_id: u64,
}

/// See [`ExpectedEventResponse::OverloadTurnStarted`]; the layout is the
/// proxy's `OverloadTurnStartedData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadTurnStartedData {
    /// The held sequence (UTF-8), as its [`OverloadHoldData::sequence_id`].
    pub sequence_id: Vec<u8>,
}

/// See [`ExpectedEventRequest::OverloadProbeResult`]; the layout is the
/// proxy's `OverloadProbeResultData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadProbeResultData {
    /// The probe's [`OverloadProbeData::sequence_id`].
    pub sequence_id: Vec<u8>,
    /// The probe's [`OverloadProbeData::probe_id`].
    pub probe_id: u64,
    /// One of [`overload_probe_outcomes`].
    pub outcome: u8,
    /// The provider's HTTP status, when it answered with one; 0 otherwise.
    pub status: u16,
    /// For a failure or an overload, a short description of the provider's
    /// answer (UTF-8); empty otherwise.
    pub detail: Vec<u8>,
}

/// [`OverloadProbeResultData::outcome`] values; the proxy's
/// `overload_probe_outcomes`.
pub mod overload_probe_outcomes {
    /// The provider began answering the probe.
    pub const RECOVERED: u8 = 0;
    /// The provider answered with the overload.
    pub const OVERLOADED: u8 = 1;
    /// The probe failed for another reason.
    pub const FAILED: u8 = 2;
    /// The proxy has no open held sequence of that id.
    pub const NO_SEQUENCE: u8 = 3;
}

/// What a probe found, as [`OverloadProber::probe`] reports it: the proxy's
/// four answers, and [`Self::Unanswered`] when none came in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverloadProbeOutcome {
    /// The provider began answering.
    Recovered,
    /// The provider is still overloaded.
    Overloaded,
    /// The probe failed for another reason (an error answer, a transport
    /// failure, nothing to probe with), or the proxy sent an outcome this
    /// build does not know.
    Failed,
    /// The proxy holds no open sequence of that id.
    NoSequence,
    /// No answer came from the proxy in time: a proxy of an older build
    /// (which does not know the probe), one that is gone, or a connection
    /// that failed.
    Unanswered,
}

/// [`OverloadProber::probe`]'s report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverloadProbeReply {
    /// What the probe found.
    pub outcome: OverloadProbeOutcome,
    /// The provider's HTTP status; 0 when there was none.
    pub status: u16,
    /// The proxy's description of a failure or an overload, or why the
    /// probe went unanswered; empty otherwise.
    pub detail: String,
}

impl OverloadProbeReply {
    /// The reply carrying the proxy's `result`.
    pub fn from_result(result: &OverloadProbeResultData) -> Self {
        let outcome = match result.outcome {
            overload_probe_outcomes::RECOVERED => OverloadProbeOutcome::Recovered,
            overload_probe_outcomes::OVERLOADED => OverloadProbeOutcome::Overloaded,
            overload_probe_outcomes::NO_SEQUENCE => OverloadProbeOutcome::NoSequence,
            _ => OverloadProbeOutcome::Failed,
        };
        Self {
            outcome,
            status: result.status,
            detail: String::from_utf8_lossy(&result.detail).into_owned(),
        }
    }

    /// No answer, for `why`.
    pub fn unanswered(why: impl Into<String>) -> Self {
        Self {
            outcome: OverloadProbeOutcome::Unanswered,
            status: 0,
            detail: why.into(),
        }
    }
}

/// See [`ExpectedEventRequest::OverloadHold`]; the layout is the proxy's
/// `OverloadHoldData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadHoldData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The sequence (UTF-8), shared by its hand-offs and its end.
    pub sequence_id: Vec<u8>,
    /// One of [`overload_hold_phases`].
    pub phase: u8,
    /// For an ended sequence, one of [`overload_hold_outcomes`]; 0
    /// otherwise.
    pub outcome: u8,
    /// The proxy path and transport (the proxy's
    /// `overload_hold_transports`): 0 rewriting HTTP, 1 rewriting WebSocket,
    /// 2 MITM HTTP, 3 MITM WebSocket.
    pub transport: u8,
    /// A hand-off: the overloads retried for this request before it.
    pub attempts: u32,
    /// A hand-off: the backoff this request waited, ms.
    pub waited_ms: u64,
    /// A hand-off: the retry delay handed to the agent, seconds.
    pub retry_after_secs: u64,
    /// Hand-offs delivered in the sequence so far, this one included.
    pub handoffs: u32,
    /// When the sequence began (ns since the Unix epoch, the proxy's clock).
    pub sequence_started_at_ns: u64,
    /// When the proxy sent this notice (ns since the Unix epoch, the proxy's
    /// clock).
    pub sent_at_ns: u64,
}

impl OverloadHoldData {
    /// How long the sequence had held the turn when this notice was sent,
    /// ms: a difference of two proxy-clock times, so it carries no offset
    /// between the proxy's clock and the recorder's.
    pub fn held_ms(&self) -> u64 {
        self.sent_at_ns.saturating_sub(self.sequence_started_at_ns) / 1_000_000
    }

    /// The label the AHR event uses for [`Self::transport`].
    pub fn transport_label(&self) -> &'static str {
        match self.transport {
            0 => "rewriting-http",
            1 => "rewriting-websocket",
            2 => "mitm-http",
            3 => "mitm-websocket",
            _ => "unknown",
        }
    }
}

/// [`OverloadHoldData::phase`] values; the proxy's `overload_hold_phases`.
pub mod overload_hold_phases {
    /// The proxy handed an overload back to the agent and delivered it.
    pub const HANDED_OFF: u8 = 0;
    /// A successful answer reached the agent: the sequence is over.
    pub const ENDED: u8 = 1;
    /// An error other than the overload answered a request of the
    /// sequence, which goes on.
    pub const FAILED: u8 = 2;
}

/// [`OverloadHoldData::outcome`] values; the proxy's
/// `overload_hold_outcomes`.
pub mod overload_hold_outcomes {
    /// A success, the only answer that ends a sequence.
    pub const ANSWERED: u8 = 0;
}

/// One spend signal ([`ExpectedEventRequest::SpendSignal`]); the layout is the
/// proxy's `SpendSignalData`.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SpendSignalData {
    /// Agent Harbor session identifier (UTF-8).
    pub session_id: Vec<u8>,
    /// `0`: a soft-threshold warning; `1`: the breaker is armed.
    pub kind: u8,
    /// The scope the limit belongs to (UTF-8).
    pub scope: Vec<u8>,
    /// The window (UTF-8).
    pub window: Vec<u8>,
    /// The unit that crossed: `usd` or `tokens` (UTF-8).
    pub unit: Vec<u8>,
    /// The cap, in the unit's integer.
    pub limit: u64,
    /// The spend in the window, in the same unit.
    pub spent: u64,
    /// The limit's soft warning threshold, 0-100.
    pub soft_warn_percent: u8,
    /// The limit's hard threshold, 0-100.
    pub hard_limit_percent: u8,
    /// When the turn settled (ms since the Unix epoch).
    pub recorded_at_ms: u64,
}

/// See [`ExpectedEventRequest::LlmUsageTiming`]; mirrors the proxy's type.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LlmUsageTimingData {
    /// The call's [`LlmUsageFacts::request_id`] (UTF-8).
    pub request_id: Vec<u8>,
    /// [`LlmUsageFacts::first_usage_at_ns`].
    pub first_usage_at_ns: u64,
}

/// The environment variable through which a recorder declares that it reads
/// [`ExpectedEventRequest::LlmUsageTiming`]: the notification endpoints it
/// reads (its `AH_NOTIFICATION_SOCKET` and its [`NOTIFICATION_SINK_ENV`]),
/// as a platform path list. The capture (`llm-api-proxy`, which may be
/// another build than the recorder's) sends the frame only on an endpoint
/// the list names, so a reader of an older build never receives a frame it
/// cannot decode. The proxy's `NOTIFICATION_USAGE_TIMING_ENV` is the same
/// name.
pub const NOTIFICATION_USAGE_TIMING_ENV: &str = "AH_NOTIFICATION_USAGE_TIMING";

/// The environment variable through which a recorder declares that it reads
/// [`ExpectedEventRequest::OverloadHold`] (HD-AREQ6): the notification
/// endpoints it reads, as for [`NOTIFICATION_USAGE_TIMING_ENV`]. A recorder
/// that reads usage timing may still predate the overload notices, so each
/// such frame has its own declaration. The proxy's
/// `NOTIFICATION_OVERLOAD_HOLD_ENV` is the same name.
pub const NOTIFICATION_OVERLOAD_HOLD_ENV: &str = "AH_NOTIFICATION_OVERLOAD_HOLD";

/// The environment variable through which a recorder declares that it reads
/// [`ExpectedEventRequest::LoginRejected`] (NI-AREQ3): the notification
/// endpoints it reads, as for [`NOTIFICATION_USAGE_TIMING_ENV`]. The proxy's
/// `NOTIFICATION_LOGIN_REJECTED_ENV` is the same name.
pub const NOTIFICATION_LOGIN_REJECTED_ENV: &str = "AH_NOTIFICATION_LOGIN_REJECTED";

/// The environment variable through which a recorder declares that it reads
/// [`ExpectedEventRequest::RateLimitAbsorbedReason`]: the notification
/// endpoints it reads, as a platform path list, exactly like
/// [`NOTIFICATION_USAGE_TIMING_ENV`]. The proxy's
/// `NOTIFICATION_HOLD_REASON_ENV` is the same name.
pub const NOTIFICATION_HOLD_REASON_ENV: &str = "AH_NOTIFICATION_HOLD_REASON";

/// One traffic-source record ([`ExpectedEventRequest::TrafficSourceRecords`]).
///
/// The payload is the JSON of
/// `ah_rest_api_contract::llm_traffic_sources` for `kind`, versioned there,
/// so this wire type does not change when the payloads gain fields.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct TrafficSourceRecordsData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The Orchestration `kind` (UTF-8): `llm_traffic_sources`,
    /// `llm_proxy_requests`, `relay_tunnels` or `llm_traffic_source_status`.
    pub kind: Vec<u8>,
    /// The payload JSON (UTF-8).
    pub payload: Vec<u8>,
    /// When the relay sent it (ns since the Unix epoch).
    pub sent_at_ns: u64,
}

/// One request's absorbed-overload episode
/// ([`ExpectedEventRequest::RateLimitAbsorbed`]): every retry of one request
/// folds into one episode, the prevented-halts metric's dedup unit.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RateLimitAbsorbedData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// Identifier of the proxied request the episode belongs to (UTF-8).
    pub upstream_request_id: Vec<u8>,
    /// Overload signals absorbed for this request: transparent retries plus
    /// failures rewritten so the agent retries itself.
    pub attempts: u32,
    /// Cumulative time the proxy held the request open retrying, ms.
    pub cumulative_wait_ms: u64,
    /// When the episode ended (ns since the Unix epoch).
    pub received_at_ns: u64,
    /// What answer was held ([`hold_reasons`]).
    ///
    /// Not part of the SSZ layout: the recorder and the capture can be
    /// different builds, and this layout is the one both shipped. The reason
    /// arrives in an [`ExpectedEventRequest::RateLimitAbsorbedReason`] frame
    /// before the episode, which [`ExpectedEventsClient::recv_request`] folds
    /// in here; it stays [`hold_reasons::UNKNOWN`] from a capture that
    /// predates it.
    #[ssz(skip_serializing, skip_deserializing)]
    pub reason: u8,
}

/// What answer the proxy held in the absorbed episode that follows it
/// ([`ExpectedEventRequest::RateLimitAbsorbedReason`]), which the shipped
/// [`RateLimitAbsorbedData`] layout cannot carry.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct RateLimitAbsorbedReasonData {
    /// The episode's [`RateLimitAbsorbedData::upstream_request_id`] (UTF-8),
    /// so the reader matches the reason to the episode it precedes.
    pub upstream_request_id: Vec<u8>,
    /// [`RateLimitAbsorbedData::reason`] ([`hold_reasons`]).
    pub reason: u8,
}

/// The codes of [`RateLimitAbsorbedData::reason`]: what answer the proxy held
/// when it absorbed the episode (Session-Analytics M7 D2), which the
/// prevented-halts metric counts as `proxy.rate_limit` or `proxy.overload`.
pub mod hold_reasons {
    /// Not recorded: a notification of a proxy that predates the reason, or
    /// one whose reason was not sent to this reader.
    pub const UNKNOWN: u8 = 0;
    /// A `429` or another answer in which the provider said the caller is
    /// sending too much.
    pub const RATE_LIMIT: u8 = 1;
    /// A capacity or overload answer: a `529` or `503`, Anthropic's
    /// `overloaded_error`, OpenAI's `server_is_overloaded`.
    pub const OVERLOAD: u8 = 2;
}

/// One notification of the proxy's LLM traffic capture
/// ([`ExpectedEventRequest::LlmTraffic`], `specs/Halt-Discovery.md` § "LLM
/// traffic capture in AHR"): a chunk of the request or response of one
/// exchange, or the notice that the session's capture reached its size cap.
///
/// Bodies travel in chunks so that no notification exceeds the socket's frame
/// limit; the recorder writes each chunk as one AHR `LlmTraffic` event. Every
/// byte here was redacted by the proxy before it was sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LlmTrafficData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The exchange (UTF-8); the `exchange_id` of the linked `LlmApiCall`.
    /// For [`llm_traffic_kinds::CAP_REACHED`], the first exchange dropped.
    pub exchange_id: Vec<u8>,
    /// One of [`llm_traffic_kinds`].
    pub kind: u8,
    /// This chunk's position in its part, from 0.
    pub chunk_index: u32,
    /// How many chunks the part has.
    pub chunk_count: u32,
    /// On chunk 0, the part's head as JSON
    /// (`ah_rest_api_contract::LlmTrafficHead`); empty otherwise.
    pub head_json: Vec<u8>,
    /// This chunk of the redacted body (UTF-8).
    pub body: Vec<u8>,
    /// [`llm_traffic_kinds::CAP_REACHED`]: bytes captured before the cap.
    pub captured_bytes: u64,
    /// The session cap (`monitoring.llm-traffic-max-bytes`), on every
    /// notification: the recorder holds the cap for the whole session with it,
    /// so a proxy that restarts mid-session does not reset it.
    pub max_bytes: u64,
    /// On a body chunk: the redacted size of its whole exchange (both parts
    /// with their heads), the amount it is charged against the cap. Zero on
    /// [`llm_traffic_kinds::CAP_REACHED`].
    pub exchange_bytes: u64,
    /// When the proxy sent it (ns since the Unix epoch).
    pub received_at_ns: u64,
}

/// [`LlmTrafficData::kind`] values.
pub mod llm_traffic_kinds {
    /// A chunk of a request.
    pub const REQUEST: u8 = 0;
    /// A chunk of a response.
    pub const RESPONSE: u8 = 1;
    /// The session's capture reached `monitoring.llm-traffic-max-bytes`.
    pub const CAP_REACHED: u8 = 2;
}

/// One session-silence incident ([`ExpectedEventRequest::ProxySilence`],
/// `specs/Halt-Discovery.md` § "Session silence detection"). Mirrors the
/// proxy side.
///
/// The proxy raises one incident per silent period, classified by how the
/// session's last LLM exchange ended, and closes it when new traffic arrives.
/// `unattended_only` and `on_silence` travel with it because the decisions
/// they drive are the recorder's: only the recorder knows whether a human has
/// typed into the session, and the notification socket is one-way.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ProxySilenceData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The incident (UTF-8): one per silent period, shared by the
    /// notification that opens it and the one that closes it.
    pub incident_id: Vec<u8>,
    /// One of [`silence_states`].
    pub state: u8,
    /// One of [`silence_classes`].
    pub class: u8,
    /// The session's last exchange (UTF-8); empty when there was none.
    pub exchange_id: Vec<u8>,
    /// A short description of that exchange
    /// (`METHOD <endpoint family> -> status`), every part drawn from a
    /// closed vocabulary rather than copied from the request.
    pub detail: Vec<u8>,
    /// When the last exchange ended (ns since the Unix epoch), or 0 when none
    /// has: what a human's typing is compared against.
    pub last_exchange_ended_at_ns: u64,
    /// How long the session had been silent when the incident was raised, ms.
    pub silent_ms: u64,
    /// `[anti_halting.proxy_silence] threshold`, ms.
    pub threshold_ms: u64,
    /// `[anti_halting.proxy_silence] unattended_only`.
    pub unattended_only: bool,
    /// `[anti_halting.proxy_silence] on_silence`: 0 `notify`, 1 `investigate`.
    pub on_silence: u8,
    /// When the proxy sent this notification, **on the proxy's clock**
    /// (ns since the Unix epoch).
    ///
    /// Named for the field it mirrors elsewhere on this socket; the proxy is
    /// the only party that stamps it, and the recorder must not compare it
    /// with its own clock. [`Self::last_exchange_ended_at_ns`] is on the
    /// same clock, and it is their **difference** — how long ago the turn
    /// ended when this was sent — that the recorder uses, because a
    /// single clock's interval carries no offset even when the proxy runs on
    /// another host.
    pub received_at_ns: u64,
}

/// [`ProxySilenceData::state`] values. Mirrors the proxy side.
pub mod silence_states {
    /// The session went silent: the incident is open.
    pub const OPENED: u8 = 0;
    /// New LLM traffic arrived: the incident is closed.
    pub const CLOSED: u8 = 1;
}

/// [`ProxySilenceData::on_silence`] values, the actions of
/// `specs/Halt-Discovery.md` § "Session silence detection" → Configuration.
/// Mirrors the proxy side.
pub mod silence_actions {
    /// Record the incident and deliver it, and nothing more.
    pub const NOTIFY: u8 = 0;
    /// Also launch an investigating agent session (HD-AREQ3). The recorder
    /// owns that launch; see `ah_tui::silence_investigation`.
    pub const INVESTIGATE: u8 = 1;
}

/// [`ProxySilenceData::class`] values, the four classes of
/// `specs/Halt-Discovery.md` § "Session silence detection". Mirrors the proxy
/// side.
pub mod silence_classes {
    /// A request is still in flight, with no response bytes.
    pub const AWAITING_UPSTREAM: u8 = 0;
    /// The response ended by asking for a tool call.
    pub const AWAITING_TOOL: u8 = 1;
    /// The proxy returned an error status or a failed stream.
    pub const ERROR_RETURNED: u8 = 2;
    /// The response ended the turn normally.
    pub const TURN_ENDED: u8 = 3;
}

/// Kind discriminator for [`QuestionEventData::kind`]. Mirrors the proxy side.
pub mod question_kinds {
    /// Free-form text answer.
    pub const FREE_FORM: u8 = 0;
    /// Single-choice selection.
    pub const SINGLE_CHOICE: u8 = 1;
    /// Multi-choice selection.
    pub const MULTI_CHOICE: u8 = 2;
    /// Yes/no confirmation.
    pub const CONFIRMATION: u8 = 3;
}

/// The authoritative content of an agent-initiated question extracted by the
/// proxy from the genuine question tool call.
///
/// This mirrors the type in llm-api-proxy for SSZ compatibility. `options_json`
/// is a JSON-encoded array of `{ id?, label, description? }` objects (empty for
/// free-form / confirmation).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct QuestionEventData {
    /// Session identifier (UTF-8 encoded).
    pub session_id: Vec<u8>,
    /// The genuine question tool's name (UTF-8).
    pub tool_name: Vec<u8>,
    /// Tool use / question id (UTF-8).
    pub tool_use_id: Vec<u8>,
    /// Question kind (see [`question_kinds`]).
    pub kind: u8,
    /// The exact prompt text (UTF-8).
    pub prompt: Vec<u8>,
    /// JSON-encoded option array. Empty for free-form / confirmation.
    pub options_json: Vec<u8>,
    /// Timestamp when the question was extracted (ns since Unix epoch).
    pub received_at_ns: u64,
}

impl QuestionEventData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the tool name as a string.
    pub fn tool_name_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_name)
    }

    /// Get the tool use id as a string.
    pub fn tool_use_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_use_id)
    }

    /// Get the prompt as a string.
    pub fn prompt_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.prompt)
    }
}

/// Kind discriminator for [`ShieldingEventData`]. Mirrors the proxy side.
pub mod shielding_event_kinds {
    /// `SecretShielded { secret_name, occurrences, direction }`.
    pub const SHIELDED: u8 = 0;
    /// `SecretLeakBlocked { secret_name, reason }`.
    pub const LEAK_BLOCKED: u8 = 1;
    /// `SecretShieldDegraded { reason }`.
    pub const DEGRADED: u8 = 2;
}

/// Direction discriminator for [`ShieldingEventData`]. Mirrors the proxy side.
pub mod shielding_directions {
    /// Outbound request (real → placeholder).
    pub const REQUEST: u8 = 0;
    /// Inbound response (placeholder → real).
    pub const RESPONSE: u8 = 1;
    /// Not applicable.
    pub const NONE: u8 = 2;
}

/// Data for an Outbound Secret Shielding observability event.
///
/// This mirrors the type in llm-api-proxy for SSZ compatibility. Carries only
/// non-sensitive metadata — never the real secret value.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ShieldingEventData {
    /// Session identifier (UTF-8 encoded; the proxy uses the origin host).
    pub session_id: Vec<u8>,
    /// Event kind (see [`shielding_event_kinds`]).
    pub kind: u8,
    /// Neutral placeholder / source name. Empty for `DEGRADED`.
    pub secret_name: Vec<u8>,
    /// Number of occurrences shielded (`SHIELDED` only; 0 else).
    pub occurrences: u32,
    /// Direction (see [`shielding_directions`]).
    pub direction: u8,
    /// Non-sensitive reason (`LEAK_BLOCKED` / `DEGRADED`; empty for `SHIELDED`).
    pub reason: Vec<u8>,
    /// Timestamp when the event was produced (ns since Unix epoch).
    pub received_at_ns: u64,
}

impl ShieldingEventData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the secret name as a string.
    pub fn secret_name_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.secret_name)
    }

    /// Get the reason as a string.
    pub fn reason_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.reason)
    }

    /// Stable lowercase wire name for the direction.
    pub fn direction_str(&self) -> &'static str {
        match self.direction {
            shielding_directions::REQUEST => "request",
            shielding_directions::RESPONSE => "response",
            _ => "none",
        }
    }
}

/// Data for an LLM API call notification (full request tracking).
///
/// This mirrors the type in llm-api-proxy for SSZ compatibility. Keep this
/// struct in lockstep with the proxy-side wire type; SSZ struct decoding is
/// positional, so missing fields cause the recorder to drop live LLM request
/// notifications before they can be written to AHR.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LlmApiCallData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Model name (UTF-8 encoded)
    pub model: Vec<u8>,
    /// Number of messages in the request
    pub message_count: u32,
    /// Whether response contained tool calls
    pub has_tool_calls: bool,
    /// Input token count (0 if unavailable)
    pub input_tokens: u64,
    /// Output token count (0 if unavailable)
    pub output_tokens: u64,
    /// Raw provider usage object JSON, if the proxy observed one.
    pub raw_usage_json: Vec<u8>,
    /// Response summary (UTF-8, first 500 chars of text content)
    pub response_summary: Vec<u8>,
    /// Timestamp when the response was received (ns since epoch)
    pub received_at_ns: u64,
    /// Wall-clock timestamp when the request STARTED (ns since epoch); `0` when
    /// the start was not captured. Mirrors the proxy-side field (Session-Analytics
    /// M0) so the SSZ container layout stays byte-compatible with the encoder.
    pub request_started_at_ns: u64,
    /// Total wall-clock the request was outstanding (start → response), ms.
    /// Mirrors the proxy-side field for SSZ compatibility.
    pub latency_ms: u64,
    /// Time the proxy spent rotating/refreshing credentials inside this request,
    /// ms. Mirrors the proxy-side field for SSZ compatibility.
    pub credential_wait_ms: u64,
    /// Time the proxy spent absorbing 429/529 capacity throttles inside this
    /// request, ms. Mirrors the proxy-side field for SSZ compatibility.
    pub rate_limit_wait_ms: u64,
    /// Serving credentials-account name the proxy used for THIS request
    /// (Platform-Analytics PM1). UTF-8 encoded; empty when not recorded. The
    /// proxy may switch credentials mid-session under throttling, so the
    /// account is per-request and drives per-subscription cost attribution.
    pub serving_credential_account: Vec<u8>,
    /// Provider host the request was captured for (EP14). `session_id` used to
    /// carry this; it now carries the Agent Harbor session.
    pub provider_host: Vec<u8>,
    /// Agent Harbor task the session belongs to (UTF-8; empty when unknown).
    pub task_id: Vec<u8>,
    /// Typed cache counts (EP14), from the shared usage normaliser: input
    /// tokens read from the prompt cache (Anthropic `cache_read_input_tokens`,
    /// OpenAI `cached_tokens`, Gemini `cachedContentTokenCount`).
    pub cache_read_tokens: u64,
    /// Input tokens written to the prompt cache, every lifetime tier.
    pub cache_write_tokens: u64,
    /// Of `cache_write_tokens`, written with a 5-minute lifetime.
    pub cache_write_5m_tokens: u64,
    /// Of `cache_write_tokens`, written with a 1-hour lifetime.
    pub cache_write_1h_tokens: u64,
    /// JSON of the request's `ah_llm_cost::CacheObservation` (cache directives
    /// and prefix fingerprints); empty when the request body was not seen.
    pub cache_observation_json: Vec<u8>,
    /// EP16: the remote compaction protocol the request used
    /// (`llm_api_proxy::compaction::RemoteCompaction::label`:
    /// `responses_compact` or `compaction_trigger`), UTF-8; empty for every
    /// ordinary request, a local compaction included. A remote compaction
    /// reads none of the substrate's compaction instructions.
    pub remote_compaction: Vec<u8>,
    /// The captured exchange this call is (UTF-8): the `exchange_id` of the
    /// [`LlmTrafficData`] chunks that hold its full request and response, when
    /// the session captures its LLM traffic; empty otherwise.
    pub exchange_id: Vec<u8>,
    /// LRC-AREQ1 (`specs/LLM-Request-Capture.md`): what the call's usage
    /// record needs beyond the usage. Behind an `Arc`, which SSZ encodes as
    /// its contents, so the facts do not size every `ExpectedEventRequest`
    /// (`clippy::large_enum_variant`).
    pub usage_facts: std::sync::Arc<LlmUsageFacts>,
}

/// What an [`LlmApiCallData`]'s usage record needs beyond the usage
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1).
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LlmUsageFacts {
    /// The provider's id of the request
    /// (`ah_llm_cost::live_usage::provider_request_id`), UTF-8; empty when
    /// unknown. The key the usage record is de-duplicated by.
    pub request_id: Vec<u8>,
    /// Who made the request (`main`, `subagent`, `compaction`, `auxiliary`;
    /// `ah_llm_cost::live_usage::classify_request_role`), UTF-8.
    pub role: Vec<u8>,
    /// The response's usage-window headers as a JSON object of lower-case
    /// name to value; empty when it had none.
    pub window_headers_json: Vec<u8>,
    /// The usage is partly estimated (a stream cut before its final usage,
    /// counted from `message_start` plus estimated output).
    pub estimated: bool,
    /// When the response's first usage event streamed through the proxy, ns
    /// since the Unix epoch; 0 when it saw none. Not part of the SSZ layout
    /// (the proxy and the recorder may be different builds, and this layout
    /// is the one both shipped): [`ExpectedEventsClient::recv_request`] sets
    /// it from the [`ExpectedEventRequest::LlmUsageTiming`] frame a capture
    /// sends before the call.
    #[ssz(skip_serializing, skip_deserializing)]
    pub first_usage_at_ns: u64,
}

impl LlmApiCallData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the model as a string.
    pub fn model_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.model)
    }

    /// Get the response summary as a string.
    pub fn response_summary_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.response_summary)
    }

    /// Proxy-attributable wait time for this request, in milliseconds.
    pub fn proxy_wait_ms(&self) -> u64 {
        self.credential_wait_ms.saturating_add(self.rate_limit_wait_ms)
    }

    /// Model-attributable wait time for this request, in milliseconds.
    pub fn model_wait_ms(&self) -> u64 {
        self.latency_ms.saturating_sub(self.proxy_wait_ms())
    }
}

/// Data for a sub-agent boundary notification.
///
/// Emitted when the proxy detects that the system prompt in an LLM request
/// differs from the "main" agent's system prompt, indicating a sub-agent
/// context switch. A `is_start = true` notification marks the beginning of
/// a sub-agent, and `is_start = false` marks the return to the main agent.
///
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SubAgentBoundaryData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// `true` = sub-agent started, `false` = sub-agent ended
    pub is_start: bool,
    /// Sub-agent identifier (UTF-8 encoded, e.g., "sub-agent-1")
    pub sub_agent_id: Vec<u8>,
    /// Description extracted from the new system prompt (UTF-8, first 200 chars)
    pub description: Vec<u8>,
    /// Timestamp when the boundary was detected (ns since epoch)
    pub received_at_ns: u64,
}

impl SubAgentBoundaryData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the sub-agent ID as a string.
    pub fn sub_agent_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.sub_agent_id)
    }

    /// Get the description as a string.
    pub fn description_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.description)
    }
}

/// Data for an expected event notification.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ExpectedEventData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Sequential index in the expected event timeline
    pub event_index: u32,
    /// Tool name (UTF-8 encoded)
    pub tool_name: Vec<u8>,
    /// Tool use ID from the LLM response (UTF-8 encoded)
    pub tool_use_id: Vec<u8>,
    /// Type of signature for matching (0=FilePath, 1=CommandPrefix, 2=ArgsHash)
    pub signature_type: u8,
    /// Signature value (interpretation depends on signature_type)
    pub signature_value: Vec<u8>,
    /// Whether this tool may modify the filesystem
    pub may_modify_fs: bool,
    /// Source format (0=OpenAI, 1=Anthropic)
    pub source_format: u8,
    /// When the LLM response was received (nanoseconds since Unix epoch)
    pub received_at_ns: u64,
}

impl ExpectedEventData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the tool name as a string.
    pub fn tool_name_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_name)
    }

    /// Get the tool use ID as a string.
    pub fn tool_use_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.tool_use_id)
    }

    /// Get the signature value as a string.
    pub fn signature_value_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.signature_value)
    }
}

/// Response from client acknowledging expected event notifications.
/// This mirrors the type in llm-api-proxy for SSZ compatibility.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventResponse {
    /// Acknowledgement of a received event.
    Ack(u32),
    /// Error response.
    Error(Vec<u8>),
    /// The recorder's current `ah.turn` context, as a W3C `traceparent`
    /// value (UTF-8) — the value an `ah-traceparent` request header would
    /// carry (`specs/OpenTelemetry-Observability-Export.md` § "W3C Trace
    /// Context Propagation Across Process Boundaries", item 2). The capture
    /// parents the `gen_ai.*` span of a request that names no
    /// `ah-traceparent` under it. Sent whenever a turn opens. Appended last,
    /// so the earlier variants keep their union indices; a capture that
    /// predates it never reads client frames at all.
    TurnContext(Vec<u8>),
    /// Ask the proxy to probe the provider of a held overload sequence
    /// (HD-AREQ6, `specs/Halt-Discovery.md` → "Probe before prompting"); it
    /// answers on this connection with an
    /// [`ExpectedEventRequest::OverloadProbeResult`]. Send it through
    /// [`OverloadProber::probe`]. A proxy that predates it cannot decode it
    /// and stops reading this connection's frames (its notifications go on),
    /// so the probe goes unanswered. Appended last, so the earlier variants
    /// keep their union indices.
    OverloadProbe(OverloadProbeData),
    /// The recorder began a new agent turn while the held overload sequence
    /// it names is open (HD-AREQ7, `specs/Halt-Discovery.md` → "One turn's
    /// hold is capped"): it typed its resume prompt, or a human typed into
    /// the session. The proxy restarts that sequence's turn hold, so the new
    /// turn is held under the whole `max_hold` while the agent's re-sends of
    /// one turn stay capped together. Send it through
    /// [`OverloadProber::turn_started`]. Sent only for a sequence the proxy
    /// published, and every proxy that publishes held sequences reads it;
    /// one that cannot decode it stops reading this connection's frames, as
    /// for [`Self::OverloadProbe`]. Appended last, so the earlier variants
    /// keep their union indices.
    OverloadTurnStarted(OverloadTurnStartedData),
}

/// The environment variable naming the recorder's notification sink: a
/// listener the recorder binds, outside any sandbox, that a sandboxed capture
/// connects to and delivers its notifications over
/// (`specs/LLM-Request-Capture.md` § "The notification sink").
pub const NOTIFICATION_SINK_ENV: &str = "AH_NOTIFICATION_SINK_SOCKET";

/// Client that receives expected event notifications from llm-api-proxy.
///
/// The client connects to the notification socket and receives events as they
/// are extracted from LLM responses. Events are sent in length-prefixed SSZ format.
pub struct ExpectedEventsClient {
    /// Buffered reader over the read half of the platform IPC stream
    reader: BufReader<ReadHalf<BoxedIpcStream>>,
    /// The write half, shared with [`ExpectedEventsResponder`]s so another
    /// task can answer the capture while a read is in flight.
    responder: ExpectedEventsResponder,
    /// The last [`ExpectedEventRequest::LlmUsageTiming`] read, waiting for
    /// the call it precedes.
    pending_usage_timing: Option<LlmUsageTimingData>,
    /// The last [`ExpectedEventRequest::RateLimitAbsorbedReason`] read,
    /// waiting for the episode it precedes.
    pending_hold_reason: Option<RateLimitAbsorbedReasonData>,
    /// The probes sent over this connection that wait for their answer.
    probes: PendingProbes,
}

/// The [`OverloadProber::probe`]s of one connection that wait for their
/// answer, by probe id. Cloning shares them.
#[derive(Clone, Default)]
struct PendingProbes(
    std::sync::Arc<
        std::sync::Mutex<
            std::collections::HashMap<u64, tokio::sync::oneshot::Sender<OverloadProbeResultData>>,
        >,
    >,
);

impl PendingProbes {
    /// The waiting probes, locked. A poisoned lock still holds a consistent
    /// map: every update is one insert or remove.
    fn lock(
        &self,
    ) -> std::sync::MutexGuard<
        '_,
        std::collections::HashMap<u64, tokio::sync::oneshot::Sender<OverloadProbeResultData>>,
    > {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Hand `result` to the probe it answers; a late answer, whose probe
    /// gave up, is dropped.
    fn answer(&self, result: OverloadProbeResultData) {
        if let Some(waiting) = self.lock().remove(&result.probe_id) {
            // The probe may have timed out just now: nobody to tell then.
            let _ = waiting.send(result);
        }
    }
}

/// Sends [`ExpectedEventResponse::OverloadProbe`]s over an
/// [`ExpectedEventsClient`]'s connection and waits for their answers, which
/// that client's reads deliver ([`ExpectedEventsClient::recv_request`]), so
/// the client must keep being read while a probe waits. Cheap to clone; the
/// clones share the connection.
#[derive(Clone)]
pub struct OverloadProber {
    responder: ExpectedEventsResponder,
    probes: PendingProbes,
}

impl std::fmt::Debug for OverloadProber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OverloadProber(..)")
    }
}

impl OverloadProber {
    /// Ask the proxy to probe the provider of the held sequence
    /// `sequence_id`, as probe `probe_id` (unique on this connection), and
    /// wait at most `timeout` for its answer. No answer in time, a
    /// connection that cannot be written or one that closes first is
    /// [`OverloadProbeOutcome::Unanswered`]. An answer that comes after the
    /// timeout is dropped.
    pub async fn probe(
        &self,
        sequence_id: &str,
        probe_id: u64,
        timeout: std::time::Duration,
    ) -> OverloadProbeReply {
        let (answered, answer) = tokio::sync::oneshot::channel();
        self.probes.lock().insert(probe_id, answered);
        // Whichever way this ends, the probe stops waiting.
        struct StopWaiting<'a>(&'a PendingProbes, u64);
        impl Drop for StopWaiting<'_> {
            fn drop(&mut self) {
                self.0.lock().remove(&self.1);
            }
        }
        let _stop_waiting = StopWaiting(&self.probes, probe_id);
        let probe = ExpectedEventResponse::OverloadProbe(OverloadProbeData {
            sequence_id: sequence_id.as_bytes().to_vec(),
            probe_id,
        });
        let asked = async {
            self.responder.send(&probe).await?;
            Ok::<_, ExpectedEventsClientError>(answer.await)
        };
        match tokio::time::timeout(timeout, asked).await {
            Ok(Ok(Ok(result))) => OverloadProbeReply::from_result(&result),
            Ok(Ok(Err(_))) => OverloadProbeReply::unanswered("the connection was dropped"),
            Ok(Err(error)) => OverloadProbeReply::unanswered(format!("not sent: {error}")),
            Err(_) => OverloadProbeReply::unanswered(format!(
                "no answer within {} ms",
                timeout.as_millis()
            )),
        }
    }

    /// Tell the proxy that a new agent turn began while the held sequence
    /// `sequence_id` is open ([`ExpectedEventResponse::OverloadTurnStarted`]).
    /// Nothing answers it.
    pub async fn turn_started(&self, sequence_id: &str) -> Result<(), ExpectedEventsClientError> {
        self.responder
            .send(&ExpectedEventResponse::OverloadTurnStarted(
                OverloadTurnStartedData {
                    sequence_id: sequence_id.as_bytes().to_vec(),
                },
            ))
            .await
    }
}

/// A handle that writes [`ExpectedEventResponse`] frames to the capture over
/// an [`ExpectedEventsClient`]'s connection, independently of its reads
/// (`recv_request` is not cancel-safe, so the reading task cannot also be
/// the one that writes). Cheap to clone; frames from clones never
/// interleave.
#[derive(Clone)]
pub struct ExpectedEventsResponder {
    writer: std::sync::Arc<tokio::sync::Mutex<WriteHalf<BoxedIpcStream>>>,
}

impl std::fmt::Debug for ExpectedEventsResponder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ExpectedEventsResponder(..)")
    }
}

impl ExpectedEventsResponder {
    /// Write one length-prefixed SSZ response frame.
    pub async fn send(
        &self,
        response: &ExpectedEventResponse,
    ) -> Result<(), ExpectedEventsClientError> {
        let bytes = response.as_ssz_bytes();
        let mut frame = (bytes.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&bytes);
        let mut writer = self.writer.lock().await;
        writer.write_all(&frame).await?;
        writer.flush().await?;
        Ok(())
    }

    /// Tell the capture which `ah.turn` is current
    /// ([`ExpectedEventResponse::TurnContext`]).
    pub async fn send_turn_context(
        &self,
        traceparent: &str,
    ) -> Result<(), ExpectedEventsClientError> {
        self.send(&ExpectedEventResponse::TurnContext(
            traceparent.as_bytes().to_vec(),
        ))
        .await
    }
}

impl ExpectedEventsClient {
    /// Connect to the notification socket.
    ///
    /// # Arguments
    ///
    /// * `socket_path` - Path to the Unix socket created by llm-api-proxy
    ///
    /// # Errors
    ///
    /// Returns an error if the connection fails.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let client = ExpectedEventsClient::connect(Path::new("/tmp/events.sock")).await?;
    /// ```
    pub async fn connect(socket_path: &Path) -> Result<Self, ExpectedEventsClientError> {
        let stream = ah_ipc::connect(socket_path).await?;
        Ok(Self::from_stream(stream))
    }

    /// A client over a connection the capture made to a listener the
    /// recorder bound: the notification sink of a sandboxed capture, which
    /// cannot bind a socket where the recorder connects
    /// (`specs/LLM-Request-Capture.md` § "The notification sink"). The stream
    /// carries the same frames as a connection to the capture's own socket.
    pub fn from_stream(stream: BoxedIpcStream) -> Self {
        let (read, write) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(read),
            responder: ExpectedEventsResponder {
                writer: std::sync::Arc::new(tokio::sync::Mutex::new(write)),
            },
            pending_usage_timing: None,
            probes: PendingProbes::default(),
            pending_hold_reason: None,
        }
    }

    /// A handle that writes responses over this connection from another task.
    pub fn responder(&self) -> ExpectedEventsResponder {
        self.responder.clone()
    }

    /// A handle that probes the provider of a held overload sequence over
    /// this connection from another task ([`OverloadProber::probe`]). Its
    /// answers arrive through this client's reads, so keep reading it.
    pub fn overload_prober(&self) -> OverloadProber {
        OverloadProber {
            responder: self.responder.clone(),
            probes: self.probes.clone(),
        }
    }

    /// Receive the next expected event.
    ///
    /// This method blocks until an event is received from the server.
    /// The event is decoded from length-prefixed SSZ format.
    ///
    /// # Returns
    ///
    /// The received `ExpectedEventData`, or an error if:
    /// - The connection is closed
    /// - SSZ decoding fails
    /// - A SessionEnd message is received (use `recv_request` for that)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let event = client.recv_event().await?;
    /// println!("Tool: {}", event.tool_name_str()?);
    /// ```
    pub async fn recv_event(&mut self) -> Result<ExpectedEventData, ExpectedEventsClientError> {
        loop {
            let request = self.recv_request().await?;
            match request {
                ExpectedEventRequest::Event(data) => return Ok(data),
                ExpectedEventRequest::SessionEnd(_) => {
                    return Err(ExpectedEventsClientError::UnexpectedSessionEnd);
                }
                // Skip non-event request types (SubAgentBoundary, etc.)
                // when calling recv_event. Use recv_request for full access.
                _ => continue,
            }
        }
    }

    /// Receive the next request (either Event or SessionEnd).
    ///
    /// Use this method when you need to handle both event types.
    ///
    /// # Returns
    ///
    /// The received `ExpectedEventRequest`, or an error if the connection
    /// is closed or SSZ decoding fails. An
    /// [`ExpectedEventRequest::LlmUsageTiming`] frame is not returned: its
    /// time is set on the `LlmApiCall` it precedes, when the request ids
    /// match. Nor is an [`ExpectedEventRequest::OverloadProbeResult`]: it
    /// goes to the [`OverloadProber::probe`] waiting for it.
    pub async fn recv_request(
        &mut self,
    ) -> Result<ExpectedEventRequest, ExpectedEventsClientError> {
        loop {
            match self.recv_frame().await? {
                // The time of the call that follows (LRC-AREQ2 "Spending
                // rate"): kept for it, never returned.
                ExpectedEventRequest::LlmUsageTiming(timing) => {
                    self.pending_usage_timing = Some(timing);
                }
                // HD-AREQ6: the answer to a probe of this connection.
                ExpectedEventRequest::OverloadProbeResult(result) => self.probes.answer(result),
                ExpectedEventRequest::LlmApiCall(mut call) => {
                    if let Some(timing) = self.pending_usage_timing.take() {
                        if timing.request_id == call.usage_facts.request_id {
                            std::sync::Arc::make_mut(&mut call.usage_facts).first_usage_at_ns =
                                timing.first_usage_at_ns;
                        }
                    }
                    return Ok(ExpectedEventRequest::LlmApiCall(call));
                }
                // What the episode that follows held (Session-Analytics M7
                // D2): kept for it, never returned.
                ExpectedEventRequest::RateLimitAbsorbedReason(reason) => {
                    self.pending_hold_reason = Some(reason);
                }
                ExpectedEventRequest::RateLimitAbsorbed(mut episode) => {
                    if let Some(reason) = self.pending_hold_reason.take() {
                        if reason.upstream_request_id == episode.upstream_request_id {
                            episode.reason = reason.reason;
                        }
                    }
                    return Ok(ExpectedEventRequest::RateLimitAbsorbed(episode));
                }
                request => return Ok(request),
            }
        }
    }

    /// Read and decode one length-prefixed frame.
    async fn recv_frame(&mut self) -> Result<ExpectedEventRequest, ExpectedEventsClientError> {
        // Read 4-byte length prefix (little-endian)
        let mut len_buf = [0u8; 4];
        match self.reader.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(ExpectedEventsClientError::ConnectionClosed);
            }
            Err(e) => return Err(e.into()),
        }
        let msg_len = u32::from_le_bytes(len_buf) as usize;

        // Validate message length to prevent excessive allocation
        if msg_len > 1024 * 1024 {
            return Err(ExpectedEventsClientError::Decode(format!(
                "Message too large: {} bytes",
                msg_len
            )));
        }

        // Read SSZ bytes
        let mut msg_buf = vec![0u8; msg_len];
        self.reader.read_exact(&mut msg_buf).await?;

        // Decode SSZ
        let request = ExpectedEventRequest::from_ssz_bytes(&msg_buf)
            .map_err(|e| ExpectedEventsClientError::Decode(format!("{:?}", e)))?;

        Ok(request)
    }

    /// Send an acknowledgment for a received event.
    ///
    /// # Arguments
    ///
    /// * `event_index` - The event index to acknowledge
    ///
    /// # Errors
    ///
    /// Returns an error if sending fails.
    pub async fn send_ack(&mut self, event_index: u32) -> Result<(), ExpectedEventsClientError> {
        let response = ExpectedEventResponse::Ack(event_index);
        self.send_response(response).await
    }

    /// Send an error response.
    ///
    /// # Arguments
    ///
    /// * `message` - The error message to send
    ///
    /// # Errors
    ///
    /// Returns an error if sending fails.
    pub async fn send_error(&mut self, message: &str) -> Result<(), ExpectedEventsClientError> {
        let response = ExpectedEventResponse::Error(message.as_bytes().to_vec());
        self.send_response(response).await
    }

    /// Send a response to the server.
    async fn send_response(
        &mut self,
        response: ExpectedEventResponse,
    ) -> Result<(), ExpectedEventsClientError> {
        self.responder.send(&response).await
    }

    /// Check if the connection is still alive.
    ///
    /// This performs a non-destructive check by peeking at the socket.
    pub async fn is_connected(&self) -> bool {
        // We don't have a cross-platform peer-cred equivalent for named pipes.
        // Consider the stream connected while no read/write error has occurred.
        true
    }
}

/// Signature type constants for `ExpectedEventData::signature_type`.
pub mod signature_types {
    /// Signature is a file path
    pub const FILE_PATH: u8 = 0;
    /// Signature is a command prefix
    pub const COMMAND_PREFIX: u8 = 1;
    /// Signature is a hash of the full arguments
    pub const ARGS_HASH: u8 = 2;
}

/// Source format constants for `ExpectedEventData::source_format`.
pub mod source_formats {
    /// OpenAI API format
    pub const OPENAI: u8 = 0;
    /// Anthropic API format
    pub const ANTHROPIC: u8 = 1;
    /// Google Gemini API format
    pub const GEMINI: u8 = 2;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test SSZ encoding and decoding of ExpectedEventData.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_data_ssz_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"test-session".to_vec(),
            event_index: 42,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc123".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        let encoded = data.as_ssz_bytes();
        let decoded = ExpectedEventData::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, data);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session");
        assert_eq!(decoded.tool_name_str().unwrap(), "read_file");
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::Event.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_event_roundtrip() {
        let data = ExpectedEventData {
            session_id: b"session-1".to_vec(),
            event_index: 0,
            tool_name: b"bash".to_vec(),
            tool_use_id: b"call_xyz".to_vec(),
            signature_type: signature_types::COMMAND_PREFIX,
            signature_value: b"cargo".to_vec(),
            may_modify_fs: true,
            source_format: source_formats::OPENAI,
            received_at_ns: 0,
        };

        let request = ExpectedEventRequest::Event(data);
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::SessionEnd.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_session_end_roundtrip() {
        let request = ExpectedEventRequest::SessionEnd(b"session-ended".to_vec());
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::SubAgentBoundary.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_sub_agent_boundary_roundtrip() {
        let boundary = SubAgentBoundaryData {
            session_id: b"session-1".to_vec(),
            is_start: true,
            sub_agent_id: b"sub-agent-1".to_vec(),
            description: b"Task agent for code review".to_vec(),
            received_at_ns: 1_706_300_000_000_000_000,
        };
        let request = ExpectedEventRequest::SubAgentBoundary(boundary);
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, request);
        if let ExpectedEventRequest::SubAgentBoundary(data) = decoded {
            assert_eq!(data.session_id_str().unwrap(), "session-1");
            assert_eq!(data.sub_agent_id_str().unwrap(), "sub-agent-1");
            assert!(data.is_start);
        } else {
            panic!("Expected SubAgentBoundary variant");
        }
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::Shielding.
    ///
    /// This guards the SSZ union-index alignment with the proxy-side enum: a
    /// `Shielding` payload encoded on the proxy must decode here as the same
    /// variant. It also asserts no raw secret value rides along.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_shielding_roundtrip() {
        let data = ShieldingEventData {
            session_id: b"api.test.local".to_vec(),
            kind: shielding_event_kinds::LEAK_BLOCKED,
            secret_name: b"[AH_TKN_0123456789ab]".to_vec(),
            occurrences: 0,
            direction: shielding_directions::NONE,
            reason: b"unscannable body blocked in strict mode".to_vec(),
            received_at_ns: 1_706_300_000_000_000_000,
        };
        let request = ExpectedEventRequest::Shielding(data.clone());
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");
        assert_eq!(decoded, request);
        if let ExpectedEventRequest::Shielding(got) = decoded {
            assert_eq!(got, data);
            assert_eq!(got.kind, shielding_event_kinds::LEAK_BLOCKED);
            assert_eq!(got.direction_str(), "none");
        } else {
            panic!("Expected Shielding variant");
        }
    }

    /// SSZ round trip of `ExpectedEventRequest::ProxySilence`, pinned to
    /// union selector 9: the proxy-side enum appends the same variant last,
    /// and the proxy's own test pins the same selector, so a silence incident
    /// decodes here as itself rather than as another variant.
    /// SSZ round trip of `ExpectedEventRequest::TrafficSourceRecords`, pinned
    /// to union selector 10: both copies of the enum append it last
    /// (specs/LLM-Traffic-Sources.md), so a relay's record decodes on the
    /// recorder's side as itself.
    #[test]
    fn test_expected_event_request_traffic_source_records_roundtrip() {
        let data = TrafficSourceRecordsData {
            session_id: b"sess-traffic".to_vec(),
            kind: b"llm_proxy_requests".to_vec(),
            payload: br#"{"captureSessionId":"cs-1","records":[]}"#.to_vec(),
            sent_at_ns: 1_793_959_200_000_000_000,
        };
        let request = ExpectedEventRequest::TrafficSourceRecords(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 10, "union selector of TrafficSourceRecords");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::TrafficSourceRecords(data));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_proxy_silence_roundtrip() {
        let data = ProxySilenceData {
            session_id: b"sess-silence".to_vec(),
            incident_id: b"sil-1".to_vec(),
            state: silence_states::OPENED,
            class: silence_classes::AWAITING_TOOL,
            exchange_id: b"x-3".to_vec(),
            detail: b"POST /v1/responses -> 200".to_vec(),
            last_exchange_ended_at_ns: 1_706_300_000_000_000_000,
            silent_ms: 600_000,
            threshold_ms: 600_000,
            unattended_only: true,
            on_silence: 1,
            received_at_ns: 1_706_300_600_000_000_000,
        };
        let request = ExpectedEventRequest::ProxySilence(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 9, "union selector of ProxySilence");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::ProxySilence(data));
    }

    /// SSZ round trip of `ExpectedEventRequest::OverloadHold`, pinned to
    /// union selector 14: both enums append it after `RateLimitAbsorbedReason`
    /// (selector 13), and the proxy's own test pins the same selector and
    /// field layout.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_overload_hold_roundtrip() {
        let data = OverloadHoldData {
            session_id: b"sess-hold".to_vec(),
            sequence_id: b"seq-1".to_vec(),
            phase: overload_hold_phases::ENDED,
            outcome: overload_hold_outcomes::ANSWERED,
            transport: 3,
            attempts: 0,
            waited_ms: 0,
            retry_after_secs: 0,
            handoffs: 2,
            sequence_started_at_ns: 1_706_300_000_000_000_000,
            sent_at_ns: 1_706_300_362_500_000_000,
        };
        assert_eq!(data.held_ms(), 362_500);
        assert_eq!(data.transport_label(), "mitm-websocket");
        let request = ExpectedEventRequest::OverloadHold(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 14, "union selector of OverloadHold");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::OverloadHold(data));
    }

    /// The SSZ bytes of the probe answer, pinned with its union selector 15
    /// (after `OverloadHold`) and its field layout. The proxy's own test pins
    /// the same bytes, so an answer encoded there decodes here as itself.
    const OVERLOAD_PROBE_RESULT_HEX: &str =
        "0f13000000070000000000000001f701180000007365712d3162757379";

    /// The SSZ bytes of the probe request, pinned with its union selector 3
    /// (after `TurnContext`); the proxy's test pins the same bytes.
    const OVERLOAD_PROBE_HEX: &str = "030c00000007000000000000007365712d31";

    fn hex_of(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// `ExpectedEventRequest::OverloadProbeResult` and
    /// `ExpectedEventResponse::OverloadProbe` encode to the pinned bytes and
    /// decode back.
    #[test]
    #[serial_test::parallel(env)]
    fn test_overload_probe_frames_roundtrip() {
        let result = ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
            sequence_id: b"seq-1".to_vec(),
            probe_id: 7,
            outcome: overload_probe_outcomes::OVERLOADED,
            status: 503,
            detail: b"busy".to_vec(),
        });
        let encoded = result.as_ssz_bytes();
        assert_eq!(encoded[0], 15, "union selector of OverloadProbeResult");
        assert_eq!(hex_of(&encoded), OVERLOAD_PROBE_RESULT_HEX);
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode"),
            result
        );
        let probe = ExpectedEventResponse::OverloadProbe(OverloadProbeData {
            sequence_id: b"seq-1".to_vec(),
            probe_id: 7,
        });
        let encoded = probe.as_ssz_bytes();
        assert_eq!(encoded[0], 3, "union selector of OverloadProbe");
        assert_eq!(hex_of(&encoded), OVERLOAD_PROBE_HEX);
        assert_eq!(
            ExpectedEventResponse::from_ssz_bytes(&encoded).expect("decode"),
            probe
        );
    }

    /// `ExpectedEventResponse::OverloadTurnStarted` encodes to the pinned
    /// bytes, union selector 4 (after `OverloadProbe`), and decodes back;
    /// the proxy's test pins the same bytes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_overload_turn_started_frame_roundtrip() {
        let started = ExpectedEventResponse::OverloadTurnStarted(OverloadTurnStartedData {
            sequence_id: b"seq-1".to_vec(),
        });
        let encoded = started.as_ssz_bytes();
        assert_eq!(encoded[0], 4, "union selector of OverloadTurnStarted");
        assert_eq!(hex_of(&encoded), "04040000007365712d31");
        assert_eq!(
            ExpectedEventResponse::from_ssz_bytes(&encoded).expect("decode"),
            started
        );
    }

    /// SSZ round trip of `ExpectedEventRequest::LlmTraffic`, pinned to union
    /// selector 8: both enums append it after `RateLimitAbsorbed`, and the
    /// mirror test on the other side pins the same selector, so a traffic
    /// chunk decodes in the recorder as itself.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_llm_traffic_roundtrip() {
        let data = LlmTrafficData {
            session_id: b"sess-traffic".to_vec(),
            exchange_id: b"x-1".to_vec(),
            kind: llm_traffic_kinds::RESPONSE,
            chunk_index: 1,
            chunk_count: 3,
            head_json: Vec::new(),
            body: b"data: {\"type\":\"response.completed\"}\n\n".to_vec(),
            captured_bytes: 0,
            max_bytes: 4096,
            exchange_bytes: 512,
            received_at_ns: 1_706_300_000_000_000_000,
        };
        let request = ExpectedEventRequest::LlmTraffic(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 8, "union selector of LlmTraffic");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::LlmTraffic(data));
    }

    /// SSZ round trip of `ExpectedEventRequest::RateLimitAbsorbed`, pinned to
    /// union selector 7: the proxy-side enum appends the same variant last,
    /// and the proxy's own test pins the same selector, so an absorbed-overload
    /// notification decodes here as itself rather than as another variant.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_rate_limit_absorbed_roundtrip() {
        let data = RateLimitAbsorbedData {
            session_id: b"sess-overload".to_vec(),
            upstream_request_id: b"req-1".to_vec(),
            attempts: 3,
            cumulative_wait_ms: 7_000,
            received_at_ns: 1_706_300_000_000_000_000,
            // Not in the SSZ layout, so the round trip keeps it unknown.
            reason: hold_reasons::UNKNOWN,
        };
        let request = ExpectedEventRequest::RateLimitAbsorbed(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 7, "union selector of RateLimitAbsorbed");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::RateLimitAbsorbed(data));
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::QuestionAsked.
    ///
    /// Guards the SSZ union-index alignment with the proxy-side enum: a
    /// `QuestionAsked` payload encoded on the proxy must decode here as the same
    /// variant (both enums append it as the last variant). The recorder converts
    /// this into the native-TUI pipe's authoritative question content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_question_asked_roundtrip() {
        let data = QuestionEventData {
            session_id: b"sess-q".to_vec(),
            tool_name: b"request_user_input".to_vec(),
            tool_use_id: b"auth_method".to_vec(),
            kind: question_kinds::SINGLE_CHOICE,
            prompt: b"Which auth method?".to_vec(),
            options_json: br#"[{"label":"JWT (Recommended)","description":"Stateless"}]"#.to_vec(),
            received_at_ns: 1_706_300_000_000_000_000,
        };
        let request = ExpectedEventRequest::QuestionAsked(data.clone());
        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("Failed to decode");
        assert_eq!(decoded, request);
        if let ExpectedEventRequest::QuestionAsked(got) = decoded {
            assert_eq!(got, data);
            assert_eq!(got.tool_name_str().unwrap(), "request_user_input");
            assert_eq!(got.prompt_str().unwrap(), "Which auth method?");
            assert_eq!(got.kind, question_kinds::SINGLE_CHOICE);
        } else {
            panic!("Expected QuestionAsked variant");
        }
    }

    /// Test SSZ encoding and decoding of ExpectedEventRequest::LlmApiCall.
    ///
    /// The proxy emits this variant on the live notification socket. The
    /// recorder-side mirror must include the timing fields the proxy added for
    /// wait-time analytics, otherwise SSZ decode fails and the recorder silently
    /// loses the request event.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_request_llm_api_call_roundtrip_with_timing_fields() {
        let data = LlmApiCallData {
            session_id: b"api.anthropic.com".to_vec(),
            model: b"claude-3-5-sonnet-20241022".to_vec(),
            message_count: 1,
            has_tool_calls: false,
            input_tokens: 11,
            output_tokens: 7,
            raw_usage_json: br#"{"input_tokens":11,"output_tokens":7}"#.to_vec(),
            response_summary: b"hi".to_vec(),
            received_at_ns: 1_706_400_002_000_000_000,
            request_started_at_ns: 1_706_400_000_000_000_000,
            latency_ms: 2_000,
            credential_wait_ms: 300,
            rate_limit_wait_ms: 500,
            serving_credential_account: b"primary".to_vec(),
            provider_host: b"api.anthropic.com".to_vec(),
            task_id: b"task-1".to_vec(),
            cache_read_tokens: 900,
            cache_write_tokens: 300,
            cache_write_5m_tokens: 100,
            cache_write_1h_tokens: 200,
            cache_observation_json: br#"{"schemaVersion":1}"#.to_vec(),
            remote_compaction: b"compaction_trigger".to_vec(),
            exchange_id: b"x-7".to_vec(),
            usage_facts: std::sync::Arc::new(LlmUsageFacts {
                request_id: b"req_7".to_vec(),
                role: b"subagent".to_vec(),
                window_headers_json: br#"{"x-codex-primary-used-percent":"3"}"#.to_vec(),
                estimated: true,
                // Not in the SSZ layout (see `the_usage_timing_frame_*`).
                first_usage_at_ns: 0,
            }),
        };
        let request = ExpectedEventRequest::LlmApiCall(data.clone());

        let encoded = request.as_ssz_bytes();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode LlmApiCall");

        assert_eq!(decoded, request);
        let ExpectedEventRequest::LlmApiCall(decoded) = decoded else {
            panic!("expected LlmApiCall variant");
        };
        assert_eq!(decoded.session_id_str().unwrap(), "api.anthropic.com");
        assert_eq!(decoded.model_str().unwrap(), "claude-3-5-sonnet-20241022");
        assert_eq!(decoded.response_summary_str().unwrap(), "hi");
        assert_eq!(decoded.proxy_wait_ms(), 800);
        assert_eq!(decoded.model_wait_ms(), 1_200);
        assert_eq!(decoded.serving_credential_account, b"primary");
    }

    /// Test SSZ encoding and decoding of ExpectedEventResponse::Ack.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_response_ack_roundtrip() {
        let response = ExpectedEventResponse::Ack(123);
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, response);
    }

    /// Test SSZ encoding and decoding of ExpectedEventResponse::Error.
    #[test]
    #[serial_test::parallel(env)]
    fn test_expected_event_response_error_roundtrip() {
        let response = ExpectedEventResponse::Error(b"Something failed".to_vec());
        let encoded = response.as_ssz_bytes();
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded).expect("Failed to decode");

        assert_eq!(decoded, response);
    }

    /// Test signature type constants match server values.
    #[test]
    #[serial_test::parallel(env)]
    fn test_signature_type_constants() {
        assert_eq!(signature_types::FILE_PATH, 0);
        assert_eq!(signature_types::COMMAND_PREFIX, 1);
        assert_eq!(signature_types::ARGS_HASH, 2);
    }

    /// Test source format constants match server values.
    #[test]
    #[serial_test::parallel(env)]
    fn test_source_format_constants() {
        assert_eq!(source_formats::OPENAI, 0);
        assert_eq!(source_formats::ANTHROPIC, 1);
        assert_eq!(source_formats::GEMINI, 2);
    }
}

/// The first-usage time of a captured call crosses the notification socket
/// without changing the shipped `LlmApiCall` layout
/// (`specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate"): the recorder
/// and `llm-api-proxy` are resolved apart and can be different builds.
///
/// No mocks: the real client reads real frames from an in-memory duplex
/// stream, as it reads them from the socket.
#[cfg(test)]
mod usage_timing_tests {
    use super::*;
    use ssz::Encode;
    use tokio::io::AsyncWriteExt;

    /// `ExpectedEventRequest::LlmApiCall` of [`call`], as the base build
    /// 21210bc43 (whose `LlmUsageFacts` has no time, the layout the fleet's
    /// proxies and recorders ship) encodes it.
    const SHIPPED_CALL_HEX: &str = concat!(
        "02890000009500000003000000010b000000000000000700000000000000a4000000c90000000094",
        "efcbc259ae170000ba54c259ae17d0070000000000002c01000000000000f401000000000000cb00",
        "0000d2000000e300000084030000000000002c010000000000006400000000000000c80000000000",
        "0000e9000000fc0000000e0100001101000061682d73657373696f6e2d31636c617564652d6f7075",
        "732d352d357b22696e7075745f746f6b656e73223a31312c226f75747075745f746f6b656e73223a",
        "377d68697072696d6172796170692e616e7468726f7069632e636f6d7461736b2d317b2273636865",
        "6d6156657273696f6e223a317d636f6d70616374696f6e5f74726967676572782d370d0000001200",
        "000016000000007265715f376d61696e7b22782d636f6465782d7072696d6172792d757365642d70",
        "657263656e74223a2233227d",
    );

    fn call(first_usage_at_ns: u64) -> LlmApiCallData {
        LlmApiCallData {
            session_id: b"ah-session-1".to_vec(),
            model: b"claude-opus-5-5".to_vec(),
            message_count: 3,
            has_tool_calls: true,
            input_tokens: 11,
            output_tokens: 7,
            raw_usage_json: br#"{"input_tokens":11,"output_tokens":7}"#.to_vec(),
            response_summary: b"hi".to_vec(),
            received_at_ns: 1_706_400_002_000_000_000,
            request_started_at_ns: 1_706_400_000_000_000_000,
            latency_ms: 2_000,
            credential_wait_ms: 300,
            rate_limit_wait_ms: 500,
            serving_credential_account: b"primary".to_vec(),
            provider_host: b"api.anthropic.com".to_vec(),
            task_id: b"task-1".to_vec(),
            cache_read_tokens: 900,
            cache_write_tokens: 300,
            cache_write_5m_tokens: 100,
            cache_write_1h_tokens: 200,
            cache_observation_json: br#"{"schemaVersion":1}"#.to_vec(),
            remote_compaction: b"compaction_trigger".to_vec(),
            exchange_id: b"x-7".to_vec(),
            usage_facts: std::sync::Arc::new(LlmUsageFacts {
                request_id: b"req_7".to_vec(),
                role: b"main".to_vec(),
                window_headers_json: br#"{"x-codex-primary-used-percent":"3"}"#.to_vec(),
                estimated: false,
                first_usage_at_ns,
            }),
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// A client reading `frames`, written as a capture writes them.
    async fn client_reading(frames: Vec<Vec<u8>>) -> ExpectedEventsClient {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let mut capture = capture;
        for frame in frames {
            capture.write_all(&(frame.len() as u32).to_le_bytes()).await.expect("write");
            capture.write_all(&frame).await.expect("write");
        }
        drop(capture);
        client
    }

    /// A newer recorder reading an older capture, and an older recorder
    /// reading a newer capture that was not told it reads the time: the
    /// call's bytes are the shipped ones whatever the time, and they decode
    /// with the time unknown.
    #[test]
    fn the_call_keeps_the_shipped_layout() {
        let timed = ExpectedEventRequest::LlmApiCall(call(1_706_400_001_000_000_000));
        assert_eq!(hex(&timed.as_ssz_bytes()), SHIPPED_CALL_HEX);
        let shipped: Vec<u8> = (0..SHIPPED_CALL_HEX.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&SHIPPED_CALL_HEX[at..at + 2], 16).expect("hex"))
            .collect();
        let decoded = ExpectedEventRequest::from_ssz_bytes(&shipped).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::LlmApiCall(call(0)));
    }

    /// Session-Analytics M7 D2: a capture that was told the recorder reads
    /// the hold reason sends it before the absorbed episode; the client sets
    /// it on the episode and never returns the reason frame. A reason for
    /// another request sets nothing, and an episode without one keeps the
    /// unknown reason.
    #[tokio::test]
    async fn the_hold_reason_frame_sets_the_reason_of_the_episode_it_precedes() {
        let reason = |request_id: &[u8], code: u8| {
            ExpectedEventRequest::RateLimitAbsorbedReason(RateLimitAbsorbedReasonData {
                upstream_request_id: request_id.to_vec(),
                reason: code,
            })
            .as_ssz_bytes()
        };
        let episode = |code: u8| RateLimitAbsorbedData {
            session_id: b"sess".to_vec(),
            upstream_request_id: b"req-9".to_vec(),
            attempts: 6,
            cumulative_wait_ms: 3150,
            received_at_ns: 7,
            reason: code,
        };
        let episode_frame =
            ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::UNKNOWN)).as_ssz_bytes();
        let mut client = client_reading(vec![
            reason(b"req-9", hold_reasons::OVERLOAD),
            episode_frame.clone(),
            reason(b"another", hold_reasons::RATE_LIMIT),
            episode_frame.clone(),
            episode_frame,
        ])
        .await;
        assert_eq!(
            client.recv_request().await.expect("first"),
            ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::OVERLOAD))
        );
        assert_eq!(
            client.recv_request().await.expect("second"),
            ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::UNKNOWN)),
            "another request's reason"
        );
        assert_eq!(
            client.recv_request().await.expect("third"),
            ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::UNKNOWN)),
            "no reason frame"
        );
        assert!(matches!(
            client.recv_request().await,
            Err(ExpectedEventsClientError::ConnectionClosed)
        ));
    }

    /// A capture that was told the recorder reads the time sends it first;
    /// the client sets it on the call and never returns the timing frame.
    /// A timing frame for another request sets nothing.
    #[tokio::test]
    async fn the_usage_timing_frame_sets_the_time_of_the_call_it_precedes() {
        let timing = |request_id: &[u8], at: u64| {
            ExpectedEventRequest::LlmUsageTiming(LlmUsageTimingData {
                request_id: request_id.to_vec(),
                first_usage_at_ns: at,
            })
            .as_ssz_bytes()
        };
        let call_frame = ExpectedEventRequest::LlmApiCall(call(0)).as_ssz_bytes();
        let mut client = client_reading(vec![
            timing(b"req_7", 1_706_400_001_000_000_000),
            call_frame.clone(),
            timing(b"another", 5),
            call_frame.clone(),
            call_frame,
        ])
        .await;
        let first = client.recv_request().await.expect("first");
        assert_eq!(
            first,
            ExpectedEventRequest::LlmApiCall(call(1_706_400_001_000_000_000))
        );
        let second = client.recv_request().await.expect("second");
        assert_eq!(
            second,
            ExpectedEventRequest::LlmApiCall(call(0)),
            "another request's time"
        );
        let third = client.recv_request().await.expect("third");
        assert_eq!(
            third,
            ExpectedEventRequest::LlmApiCall(call(0)),
            "no timing frame"
        );
        assert!(matches!(
            client.recv_request().await,
            Err(ExpectedEventsClientError::ConnectionClosed)
        ));
    }
}

/// The recorder's half of the provider probe (HD-AREQ6): the probe frame
/// goes out on the client's connection and the answer comes back through the
/// client's reads, to the probe waiting for it and never to the reader.
///
/// The capture's end is scripted over an in-memory stream: it reads the probe
/// frame and writes the frames a proxy would. The real proxy is driven with
/// this client in `llm-api-proxy`'s `tests/overload_probe.rs`.
#[cfg(test)]
mod overload_probe_tests {
    use super::*;

    async fn write_frame(
        stream: &mut (impl tokio::io::AsyncWrite + Unpin),
        request: ExpectedEventRequest,
    ) {
        let bytes = request.as_ssz_bytes();
        stream.write_all(&(bytes.len() as u32).to_le_bytes()).await.expect("write");
        stream.write_all(&bytes).await.expect("write");
    }

    /// The answer reaches the probe that asked; an answer to a probe nobody
    /// waits for is dropped; neither is returned by `recv_request`, which
    /// returns the notifications around them.
    #[tokio::test]
    async fn a_probe_gets_its_answer_through_the_clients_reads() {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let mut client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let prober = client.overload_prober();
        let (mut capture_read, mut capture_write) = tokio::io::split(capture);
        let reader = tokio::spawn(async move {
            let mut read = Vec::new();
            while let Ok(request) = client.recv_request().await {
                read.push(request);
            }
            read
        });
        let capture_task = tokio::spawn(async move {
            let mut len = [0u8; 4];
            capture_read.read_exact(&mut len).await.expect("probe length");
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            capture_read.read_exact(&mut frame).await.expect("probe frame");
            let probe = match ExpectedEventResponse::from_ssz_bytes(&frame).expect("decode") {
                ExpectedEventResponse::OverloadProbe(probe) => probe,
                other => panic!("expected a probe, got {other:?}"),
            };
            assert_eq!(
                (probe.sequence_id.as_slice(), probe.probe_id),
                (&b"seq-9"[..], 3)
            );
            write_frame(
                &mut capture_write,
                ExpectedEventRequest::SessionEnd(b"before".to_vec()),
            )
            .await;
            let answer = |probe_id| {
                ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
                    sequence_id: b"seq-9".to_vec(),
                    probe_id,
                    outcome: overload_probe_outcomes::RECOVERED,
                    status: 200,
                    detail: Vec::new(),
                })
            };
            write_frame(&mut capture_write, answer(99)).await;
            write_frame(&mut capture_write, answer(3)).await;
            write_frame(
                &mut capture_write,
                ExpectedEventRequest::SessionEnd(b"after".to_vec()),
            )
            .await;
            capture_write
        });
        let reply = prober.probe("seq-9", 3, std::time::Duration::from_secs(10)).await;
        assert_eq!(
            reply,
            OverloadProbeReply {
                outcome: OverloadProbeOutcome::Recovered,
                status: 200,
                detail: String::new(),
            }
        );
        drop(capture_task.await.expect("capture"));
        let read = reader.await.expect("reader");
        assert_eq!(
            read,
            vec![
                ExpectedEventRequest::SessionEnd(b"before".to_vec()),
                ExpectedEventRequest::SessionEnd(b"after".to_vec()),
            ],
            "the answers are not returned to the reader"
        );
    }

    /// A new turn reaches the capture as one `OverloadTurnStarted` frame
    /// naming the held sequence, on the same connection as the probes; a
    /// connection that cannot carry it reports the error.
    #[tokio::test]
    async fn a_new_turn_is_sent_to_the_capture() {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let prober = client.overload_prober();
        let (mut capture_read, capture_write) = tokio::io::split(capture);
        prober.turn_started("seq-4").await.expect("sent");
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut len = [0u8; 4];
            capture_read.read_exact(&mut len).await.expect("frame length");
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            capture_read.read_exact(&mut frame).await.expect("frame");
            frame
        })
        .await
        .expect("the frame within 5 s");
        assert_eq!(
            ExpectedEventResponse::from_ssz_bytes(&frame).expect("decode"),
            ExpectedEventResponse::OverloadTurnStarted(OverloadTurnStartedData {
                sequence_id: b"seq-4".to_vec(),
            })
        );
        drop(capture_read);
        drop(capture_write);
        assert!(
            prober.turn_started("seq-4").await.is_err(),
            "the capture is gone"
        );
    }

    /// A connection that cannot carry the probe, or a capture that never
    /// answers, leaves the probe unanswered; an unknown outcome is a failure.
    #[tokio::test]
    async fn an_unsent_or_unanswered_probe_is_unanswered() {
        let (capture, recorder) = tokio::io::duplex(1024);
        let client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let prober = client.overload_prober();
        let started = std::time::Instant::now();
        let reply = prober.probe("seq", 1, std::time::Duration::from_millis(200)).await;
        assert_eq!(reply.outcome, OverloadProbeOutcome::Unanswered, "{reply:?}");
        assert!(started.elapsed() >= std::time::Duration::from_millis(200));
        drop(capture);
        let reply = prober.probe("seq", 2, std::time::Duration::from_secs(5)).await;
        assert_eq!(reply.outcome, OverloadProbeOutcome::Unanswered, "{reply:?}");
        assert!(reply.detail.starts_with("not sent"), "{}", reply.detail);
        let unknown = OverloadProbeReply::from_result(&OverloadProbeResultData {
            outcome: 42,
            ..OverloadProbeResultData::default()
        });
        assert_eq!(unknown.outcome, OverloadProbeOutcome::Failed);
    }
}

#[cfg(test)]
mod login_rejected_mirror_tests {
    use super::*;
    use ssz::{Decode, Encode};

    /// The bytes the proxy's `LoginRejected` frame encodes to (selector 16,
    /// after `OverloadProbeResult`, then the same four fields) decode here as
    /// the same notice: the proxy's `a_login_rejection_is_appended_and_
    /// reaches_only_its_readers` pins the proxy's side.
    #[test]
    fn a_login_rejection_decodes_as_the_proxy_encodes_it() {
        let data = LoginRejectedData {
            session_id: b"sess-1".to_vec(),
            upstream_request_id: b"req-1".to_vec(),
            provider_host: b"api.anthropic.com".to_vec(),
            received_at_ns: 1_796_751_856_213_000_000,
        };
        let encoded = ExpectedEventRequest::LoginRejected(data.clone()).as_ssz_bytes();
        assert_eq!(encoded[0], 16, "union selector after OverloadProbeResult");
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode"),
            ExpectedEventRequest::LoginRejected(data)
        );
    }
}
