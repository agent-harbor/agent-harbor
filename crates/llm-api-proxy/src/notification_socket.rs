// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SSZ-based notification protocol types for expected events.
//!
//! This module defines the binary protocol used to notify listeners (like the
//! snapshot daemon) about expected events extracted from LLM responses. The
//! protocol uses SSZ (Simple Serialize) encoding for efficiency and type safety.
//!
//! # Protocol Overview
//!
//! The LLM API proxy sends `ExpectedEventRequest` messages when it extracts
//! tool_use blocks from LLM responses. Listeners acknowledge receipt with
//! `ExpectedEventResponse` messages.
//!
//! ## Message Flow
//!
//! ```text
//! LLM API Proxy                          Snapshot Daemon
//!      |                                       |
//!      |--- ExpectedEventRequest::Event -->    |  (tool_use extracted)
//!      |<-- ExpectedEventResponse::Ack ----    |
//!      |                                       |
//!      |--- ExpectedEventRequest::Event -->    |  (another tool_use)
//!      |<-- ExpectedEventResponse::Ack ----    |
//!      |                                       |
//!      |--- ExpectedEventRequest::SessionEnd ->|  (LLM response complete)
//!      |<-- ExpectedEventResponse::Ack ----    |
//! ```
//!
//! # SSZ Type Constraints
//!
//! SSZ has specific requirements that affect our type definitions:
//! - Strings must be represented as `Vec<u8>`
//! - Timestamps use nanoseconds as `u64`
//! - Enums use union encoding with variant selector byte
//!
//! # Example
//!
//! ```rust
//! use llm_api_proxy::notification_socket::{ExpectedEventRequest, ExpectedEventData};
//! use ssz::Encode;
//!
//! let event_data = ExpectedEventData {
//!     session_id: b"session-123".to_vec(),
//!     event_index: 0,
//!     tool_name: b"read_file".to_vec(),
//!     tool_use_id: b"toolu_abc123".to_vec(),
//!     signature_type: 0, // FilePath
//!     signature_value: b"src/main.rs".to_vec(),
//!     may_modify_fs: false,
//!     source_format: 1, // Anthropic
//!     received_at_ns: 1234567890_000_000_000,
//! };
//!
//! let request = ExpectedEventRequest::Event(event_data);
//! let encoded = request.as_ssz_bytes();
//! ```

use ssz::Encode;
use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::io;
use std::path::Path;
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, error, info, warn};

/// Expected event notification sent from proxy to listeners.
///
/// This is the top-level message type sent over the notification socket.
/// Each variant represents a different type of notification.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventRequest {
    /// A new expected event was extracted from an LLM response.
    Event(ExpectedEventData),
    /// The LLM response is complete (session/turn ended).
    ///
    /// The payload is the session_id as bytes.
    SessionEnd(Vec<u8>),
    /// Full LLM API call notification (for comprehensive request tracking).
    ///
    /// This captures all LLM requests/responses, not just those containing
    /// tool calls. Enables tracking of thinking, planning, and text-only
    /// responses in the ObservedEventTimeline.
    LlmApiCall(LlmApiCallData),
    /// Sub-agent boundary notification (start or end of sub-agent context).
    ///
    /// Emitted when the proxy detects a system prompt change, indicating
    /// that a sub-agent has been spawned or has returned control to the
    /// main agent.
    SubAgentBoundary(SubAgentBoundaryData),
    /// A tool result was observed in a client request before the next LLM
    /// response is returned.
    ///
    /// This is used by native protocols whose tools execute silently inside
    /// the agent process: receipt of the result proves the tool has completed.
    ToolResult(ExpectedEventData),
    /// An Outbound Secret Shielding observability event.
    ///
    /// Emitted when the proxy tokenizes a secret on an outbound request,
    /// rehydrates one on a response, blocks an unscannable body in `strict`
    /// mode, or forwards a body it could not fully scan in `on` mode. The
    /// **secret value is never carried** — only its neutral placeholder name,
    /// occurrence counts, direction, and a non-sensitive reason. See
    /// `specs/AHR-Event-Fusion.md` → *Outbound Secret Shielding Events*.
    Shielding(ShieldingEventData),
    /// An agent-initiated **question** the proxy extracted from a genuine
    /// question tool call (`request_user_input`, `AskUserQuestion`, `ask_user`,
    /// …) BEFORE the agent rendered it (the "earliest signal" of
    /// `specs/AHR-Event-Fusion.md`).
    ///
    /// This carries the FULL question content (prompt, kind, options,
    /// `tool_use_id`) so the native-TUI question pipe can park with the
    /// authoritative content from the proxy rather than screen-scraping it. The
    /// recorder's recognizer is then only responsible for readiness (when the
    /// question is on screen) and confirmation.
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
    /// When the response of the [`Self::LlmApiCall`] that follows it began
    /// streaming its usage (`specs/LLM-Request-Capture.md` LRC-AREQ2
    /// "Spending rate"): [`LlmUsageFacts::first_usage_at_ns`], which the
    /// shipped `LlmApiCall` layout cannot carry. Sent only on a connection
    /// whose reader declared it reads it ([`NOTIFICATION_USAGE_TIMING_ENV`]),
    /// immediately before its call, because a reader that predates it ends
    /// its connection on a frame it cannot decode. Appended last so the SSZ
    /// union indices of the earlier variants are unchanged.
    LlmUsageTiming(LlmUsageTimingData),
    /// A spend circuit-breaker signal of the session, raised by the turn that
    /// crossed a limit or by a turn the gate refused
    /// (`specs/Spend-Circuit-Breakers.md` §"Boundary 1"): the recorder writes
    /// `SessionEvent::SpendWarning` for a soft threshold and
    /// `SessionEvent::BudgetCircuitBreakerTripped` for a tripped breaker. Appended last
    /// so the SSZ union indices of the earlier variants are unchanged.
    SpendSignal(SpendSignalData),
    /// What answer was held in the [`Self::RateLimitAbsorbed`] episode that
    /// follows it (Session-Analytics M7 D2): a rate limit or an overload,
    /// which the shipped [`RateLimitAbsorbedData`] layout cannot carry. Sent
    /// only on a connection whose reader declared it reads it
    /// ([`NOTIFICATION_HOLD_REASON_ENV`]), immediately before its episode,
    /// because a reader that predates it ends its connection on a frame it
    /// cannot decode. Appended last so the SSZ union indices of the earlier
    /// variants are unchanged.
    RateLimitAbsorbedReason(RateLimitAbsorbedReasonData),
    /// A held provider-overload sequence of the session (HD-AREQ6,
    /// `specs/Halt-Discovery.md` § "Resuming after an overload the proxy
    /// could not absorb"): a hand-off the proxy delivered to the agent at
    /// the end of its overload hold, another error that answered a request
    /// of the sequence (which goes on), or the answer that ended the
    /// sequence. The recorder writes it as `SessionEvent::ProxyOverloadHold` and opens
    /// an overload-resume episode when the agent's turn ends after a
    /// hand-off. Sent only on a connection whose reader declared it reads it
    /// ([`NOTIFICATION_OVERLOAD_HOLD_ENV`]), as
    /// [`Self::LlmUsageTiming`] is, because a reader that predates it ends
    /// its connection on a frame it cannot decode and would lose every
    /// notification after the first hand-off. Appended last so the SSZ union
    /// indices of the earlier variants are unchanged.
    OverloadHold(OverloadHoldData),
    /// The answer to a recorder's [`ExpectedEventResponse::OverloadProbe`]
    /// (HD-AREQ6, `specs/Halt-Discovery.md` → "Probe before prompting"):
    /// what one minimal request to the provider of the held sequence found.
    /// Written only on the connection whose recorder sent that probe, never
    /// broadcast: a recorder that never probes (one of an older build, which
    /// ends its connection on a frame it cannot decode) is never sent one.
    /// Appended last so the SSZ union indices of the earlier variants are
    /// unchanged; the recorder's copy of this enum carries the same layout.
    OverloadProbeResult(OverloadProbeResultData),
    /// The provider refused the agent's login: the proxy passed a provider
    /// `401` on to the agent ([`passes_on_login_rejection`];
    /// `specs/Session-Activity-States.md` § An expired login, NI-AREQ3). The
    /// recorder applies it to the session's activity as
    /// `Signal::LoginRejected`, so a turn that ends after it waits on the
    /// operator as an expired login. Sent only on a connection whose reader
    /// declared it reads it ([`NOTIFICATION_LOGIN_REJECTED_ENV`]), because a
    /// reader that predates it ends its connection on a frame it cannot
    /// decode. Appended last so the SSZ union indices of the earlier variants
    /// are unchanged; the recorder's copy of this enum carries the same
    /// layout.
    LoginRejected(LoginRejectedData),
}

/// A provider `401` the proxy passed on to the agent
/// ([`ExpectedEventRequest::LoginRejected`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LoginRejectedData {
    /// The Agent Harbor session (UTF-8) when the proxy knows it; empty
    /// otherwise (the recorder applies it to its own session).
    pub session_id: Vec<u8>,
    /// The proxy's id of the refused request (UTF-8).
    pub upstream_request_id: Vec<u8>,
    /// The provider host that refused the login (UTF-8).
    pub provider_host: Vec<u8>,
    /// When the proxy passed the refusal on (proxy clock, epoch ns).
    pub received_at_ns: u64,
}

/// Whether an answer the proxy sends the agent is the provider refusing the
/// agent's login (NI-AREQ3, `specs/Session-Activity-States.md` § An expired
/// login): a `401` the provider sent (`local_answer` false: not the proxy's
/// own `401`/`407`, nor the `401` a switch coordinator sends to make the
/// agent re-read its login), that is not the organization refusal, which
/// keeps its own handling (`specs/Remote-LLM-Proxy-Account-Selection.md`
/// § The organization refusal). A request the proxy detoured to another
/// account reaches the agent with the detour's answer, so a detour that
/// succeeded is never one. `body` is the answer's body, or as much of it as
/// the proxy holds.
pub fn passes_on_login_rejection(status: u16, local_answer: bool, body: &[u8]) -> bool {
    status == 401
        && !local_answer
        && !ah_credentials::account_health::is_organization_refusal(status, body)
}

/// A recorder's request to probe the provider of a held sequence
/// ([`ExpectedEventResponse::OverloadProbe`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadProbeData {
    /// The held sequence (UTF-8), as its [`OverloadHoldData::sequence_id`].
    pub sequence_id: Vec<u8>,
    /// The recorder's id of this probe, echoed in the answer.
    pub probe_id: u64,
}

/// A recorder's word that a new agent turn began while a held sequence is
/// open ([`ExpectedEventResponse::OverloadTurnStarted`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadTurnStartedData {
    /// The held sequence (UTF-8), as its [`OverloadHoldData::sequence_id`].
    pub sequence_id: Vec<u8>,
}

/// What a probe found ([`ExpectedEventRequest::OverloadProbeResult`]).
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
    /// For [`overload_probe_outcomes::FAILED`] and
    /// [`overload_probe_outcomes::OVERLOADED`], a short description of what
    /// the provider answered (UTF-8, at most
    /// [`crate::overload_probe::MAX_DETAIL_CHARS`] characters, never a
    /// credential); empty otherwise.
    pub detail: Vec<u8>,
}

/// [`OverloadProbeResultData::outcome`] values. The recorder's
/// `unanswered` is not among them: it is what the recorder concludes when no
/// answer comes.
pub mod overload_probe_outcomes {
    /// The provider began answering the probe.
    pub const RECOVERED: u8 = 0;
    /// The provider answered with the overload (`server_is_overloaded`).
    pub const OVERLOADED: u8 = 1;
    /// The probe failed for another reason: another error answer, a
    /// transport failure, no answer in time, or nothing to probe with.
    pub const FAILED: u8 = 2;
    /// No held sequence of that id is open.
    pub const NO_SEQUENCE: u8 = 3;
}

/// One notice of a held provider-overload sequence
/// ([`ExpectedEventRequest::OverloadHold`]).
///
/// A sequence is the overload hold of one agent turn across the requests the
/// agent sends for it: it opens with the first overload of a request the
/// proxy hands back to the agent, carries on through the agent's re-sends
/// (each opens a fresh overload budget), and ends when an answer that is not
/// a hand-off reaches the agent. Times are on the proxy's clock; the recorder
/// uses only their differences.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct OverloadHoldData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The sequence (UTF-8), shared by its hand-offs and its end.
    pub sequence_id: Vec<u8>,
    /// One of [`overload_hold_phases`].
    pub phase: u8,
    /// For [`overload_hold_phases::ENDED`], one of [`overload_hold_outcomes`];
    /// 0 otherwise (a [`overload_hold_phases::FAILED`] notice says it in its
    /// phase).
    pub outcome: u8,
    /// One of [`overload_hold_transports`].
    pub transport: u8,
    /// [`overload_hold_phases::HANDED_OFF`]: the overloads retried for this
    /// request before the hand-off.
    pub attempts: u32,
    /// [`overload_hold_phases::HANDED_OFF`]: the backoff this request
    /// waited, ms.
    pub waited_ms: u64,
    /// [`overload_hold_phases::HANDED_OFF`]: the retry delay handed to the
    /// agent, seconds.
    pub retry_after_secs: u64,
    /// Hand-offs delivered in the sequence so far, this one included.
    pub handoffs: u32,
    /// When the sequence began: the first overload of its first handed-off
    /// request (ns since the Unix epoch, the proxy's clock).
    pub sequence_started_at_ns: u64,
    /// When the proxy sent this notice (ns since the Unix epoch, the
    /// proxy's clock). Minus [`Self::sequence_started_at_ns`], how long the
    /// sequence has held the turn.
    pub sent_at_ns: u64,
}

impl OverloadHoldData {
    /// How long the sequence had held the turn when this notice was sent, ms.
    pub fn held_ms(&self) -> u64 {
        self.sent_at_ns.saturating_sub(self.sequence_started_at_ns) / 1_000_000
    }
}

/// [`OverloadHoldData::phase`] values.
pub mod overload_hold_phases {
    /// The proxy handed an overload back to the agent and delivered it.
    pub const HANDED_OFF: u8 = 0;
    /// An answer that was not a hand-off reached the agent: the sequence is
    /// over.
    pub const ENDED: u8 = 1;
    /// An error other than the overload the proxy holds answered a request
    /// of the sequence. The sequence is not over: it ends only with an
    /// answer of the main conversation ([`ENDED`]), so a turn the agent
    /// resumes after the failure still ends the same sequence.
    pub const FAILED: u8 = 2;
}

/// [`OverloadHoldData::outcome`] values of an ended sequence. Only an answer
/// ends one: another error is a [`overload_hold_phases::FAILED`] notice of
/// a sequence that goes on, so outcome `1` (the `failed` end of an earlier
/// build) is no longer sent.
pub mod overload_hold_outcomes {
    /// A success: a 2xx answer, or on the Responses WebSocket a
    /// `response.completed`.
    pub const ANSWERED: u8 = 0;
}

/// [`OverloadHoldData::transport`] values: the proxy path and the transport.
pub mod overload_hold_transports {
    /// The request-rewriting proxy, HTTP.
    pub const REWRITING_HTTP: u8 = 0;
    /// The request-rewriting proxy, the Responses WebSocket.
    pub const REWRITING_WEBSOCKET: u8 = 1;
    /// The TLS MITM, HTTP.
    pub const MITM_HTTP: u8 = 2;
    /// The TLS MITM, the Responses WebSocket.
    pub const MITM_WEBSOCKET: u8 = 3;
}

/// One spend signal ([`ExpectedEventRequest::SpendSignal`]): a limit of one
/// window, as the turn that settled it left the limit.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct SpendSignalData {
    /// Agent Harbor session identifier (UTF-8).
    pub session_id: Vec<u8>,
    /// `0`: a soft-threshold warning. `1`: the hard threshold was reached and
    /// the breaker is armed.
    pub kind: u8,
    /// The scope the limit belongs to, named as the 429 body names it
    /// (`branch`, `campaign`, `role:<id>`, `department:<id>`, `org`) (UTF-8).
    pub scope: Vec<u8>,
    /// The window (`per_branch`, `per_campaign`, `daily`, `weekly`, `monthly`)
    /// (UTF-8).
    pub window: Vec<u8>,
    /// The unit that crossed: `usd` or `tokens` (UTF-8).
    pub unit: Vec<u8>,
    /// The cap, in the unit's integer: microdollars for `usd`, tokens for
    /// `tokens`.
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

/// See [`ExpectedEventRequest::LlmUsageTiming`].
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct LlmUsageTimingData {
    /// The call's [`LlmUsageFacts::request_id`] (UTF-8), so the reader
    /// matches the time to the call it precedes.
    pub request_id: Vec<u8>,
    /// [`LlmUsageFacts::first_usage_at_ns`].
    pub first_usage_at_ns: u64,
}

/// The environment variable a recorder exports to the command it records to
/// declare that it reads [`ExpectedEventRequest::LlmUsageTiming`]: the
/// notification endpoints it reads (its `AH_NOTIFICATION_SOCKET` and its
/// sink), as a platform path list ([`std::env::split_paths`]). A capture
/// sends the frame only on an endpoint the list names, so a recorder of an
/// older build (which exports no list, and replaces its enclosing recorder's
/// endpoints with its own) is never sent a frame it cannot decode. The
/// recorder's `ah_core::expected_events_client::NOTIFICATION_USAGE_TIMING_ENV`
/// is the same name.
pub const NOTIFICATION_USAGE_TIMING_ENV: &str = "AH_NOTIFICATION_USAGE_TIMING";

/// The environment variable a recorder exports to the command it records to
/// declare that it reads [`ExpectedEventRequest::OverloadHold`] (HD-AREQ6):
/// the notification endpoints it reads, as a platform path list, with the
/// semantics of [`NOTIFICATION_USAGE_TIMING_ENV`]. A recorder that declared
/// usage timing may still predate the overload notices, so each frame a
/// reader may not decode has its own declaration. The recorder's
/// `ah_core::expected_events_client::NOTIFICATION_OVERLOAD_HOLD_ENV` is the
/// same name.
pub const NOTIFICATION_OVERLOAD_HOLD_ENV: &str = "AH_NOTIFICATION_OVERLOAD_HOLD";

/// The environment variable a recorder exports to the command it records to
/// declare that it reads [`ExpectedEventRequest::RateLimitAbsorbedReason`]:
/// the notification endpoints it reads, as a platform path list, exactly like
/// [`NOTIFICATION_USAGE_TIMING_ENV`] (and for the same reason: a recorder of an
/// older build is never sent a frame it cannot decode). The recorder's
/// `ah_core::expected_events_client::NOTIFICATION_HOLD_REASON_ENV` is the same
/// name.
pub const NOTIFICATION_HOLD_REASON_ENV: &str = "AH_NOTIFICATION_HOLD_REASON";

/// The environment variable a recorder exports to the command it records to
/// declare that it reads [`ExpectedEventRequest::LoginRejected`] (NI-AREQ3):
/// the notification endpoints it reads, as a platform path list, with the
/// semantics of [`NOTIFICATION_USAGE_TIMING_ENV`]. The recorder's
/// `ah_core::expected_events_client::NOTIFICATION_LOGIN_REJECTED_ENV` is the
/// same name.
pub const NOTIFICATION_LOGIN_REJECTED_ENV: &str = "AH_NOTIFICATION_LOGIN_REJECTED";

/// Whether the reader of `endpoint` declared, in `declared` (the value of
/// [`NOTIFICATION_USAGE_TIMING_ENV`], [`NOTIFICATION_OVERLOAD_HOLD_ENV`] or
/// [`NOTIFICATION_HOLD_REASON_ENV`]), that it reads the frame that variable
/// stands for: whether the platform path list `declared` names `endpoint`.
pub fn reader_declared(declared: Option<&std::ffi::OsStr>, endpoint: &Path) -> bool {
    declared.is_some_and(|declared| std::env::split_paths(declared).any(|path| path == endpoint))
}

/// Whether the reader of `endpoint` declared, in `declared` (the value of
/// [`NOTIFICATION_USAGE_TIMING_ENV`]), that it reads
/// [`ExpectedEventRequest::LlmUsageTiming`].
pub fn reads_usage_timing(declared: Option<&std::ffi::OsStr>, endpoint: &Path) -> bool {
    reader_declared(declared, endpoint)
}

/// Whether the reader of `endpoint` declared, in `declared` (the value of
/// [`NOTIFICATION_HOLD_REASON_ENV`]), that it reads
/// [`ExpectedEventRequest::RateLimitAbsorbedReason`].
pub fn reads_hold_reason(declared: Option<&std::ffi::OsStr>, endpoint: &Path) -> bool {
    reader_declared(declared, endpoint)
}

/// The declarations a server read when it was bound: for each frame an older
/// reader cannot decode, the endpoints whose readers read it.
#[derive(Debug, Clone, Default)]
struct ReaderDeclarations {
    /// [`NOTIFICATION_USAGE_TIMING_ENV`].
    usage_timing: Option<std::ffi::OsString>,
    /// [`NOTIFICATION_OVERLOAD_HOLD_ENV`].
    overload_hold: Option<std::ffi::OsString>,
    /// [`NOTIFICATION_HOLD_REASON_ENV`].
    hold_reason: Option<std::ffi::OsString>,
    /// [`NOTIFICATION_LOGIN_REJECTED_ENV`].
    login_rejected: Option<std::ffi::OsString>,
}

impl ReaderDeclarations {
    /// The declarations in this process's environment.
    fn from_env() -> Self {
        Self {
            usage_timing: std::env::var_os(NOTIFICATION_USAGE_TIMING_ENV),
            overload_hold: std::env::var_os(NOTIFICATION_OVERLOAD_HOLD_ENV),
            hold_reason: std::env::var_os(NOTIFICATION_HOLD_REASON_ENV),
            login_rejected: std::env::var_os(NOTIFICATION_LOGIN_REJECTED_ENV),
        }
    }

    /// What the reader of `endpoint` declared it reads.
    fn of(&self, endpoint: &Path) -> ReaderFrames {
        ReaderFrames {
            usage_timing: reads_usage_timing(self.usage_timing.as_deref(), endpoint),
            overload_hold: reader_declared(self.overload_hold.as_deref(), endpoint),
            hold_reason: reads_hold_reason(self.hold_reason.as_deref(), endpoint),
            login_rejected: reader_declared(self.login_rejected.as_deref(), endpoint),
        }
    }
}

/// The frames a connection's reader declared it reads beyond the layouts
/// every reader shares.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ReaderFrames {
    /// [`ExpectedEventRequest::LlmUsageTiming`] ([`reads_usage_timing`]).
    pub(crate) usage_timing: bool,
    /// [`ExpectedEventRequest::OverloadHold`].
    pub(crate) overload_hold: bool,
    /// [`ExpectedEventRequest::RateLimitAbsorbedReason`]
    /// ([`reads_hold_reason`]).
    pub(crate) hold_reason: bool,
    /// [`ExpectedEventRequest::LoginRejected`].
    pub(crate) login_rejected: bool,
}

/// The frames that deliver `request` to a reader: the request alone, or,
/// for a reader that reads [`ExpectedEventRequest::LlmUsageTiming`], an
/// `LlmApiCall` whose response streamed usage preceded by its time, and for
/// one that reads [`ExpectedEventRequest::RateLimitAbsorbedReason`], an
/// absorbed episode whose reason is known preceded by its reason. An
/// [`ExpectedEventRequest::OverloadHold`] reaches only a reader that declared
/// it reads it; any other gets nothing for it.
fn frames_for(request: ExpectedEventRequest, reads: ReaderFrames) -> Vec<ExpectedEventRequest> {
    if matches!(request, ExpectedEventRequest::OverloadHold(_)) && !reads.overload_hold {
        return Vec::new();
    }
    if matches!(request, ExpectedEventRequest::LoginRejected(_)) && !reads.login_rejected {
        return Vec::new();
    }
    if reads.hold_reason {
        if let ExpectedEventRequest::RateLimitAbsorbed(episode) = &request {
            if episode.reason != hold_reasons::UNKNOWN {
                let reason =
                    ExpectedEventRequest::RateLimitAbsorbedReason(RateLimitAbsorbedReasonData {
                        upstream_request_id: episode.upstream_request_id.clone(),
                        reason: episode.reason,
                    });
                return vec![reason, request];
            }
        }
    }
    if reads.usage_timing {
        if let ExpectedEventRequest::LlmApiCall(call) = &request {
            let facts = &call.usage_facts;
            if facts.first_usage_at_ns > 0 && !facts.request_id.is_empty() {
                let timing = ExpectedEventRequest::LlmUsageTiming(LlmUsageTimingData {
                    request_id: facts.request_id.clone(),
                    first_usage_at_ns: facts.first_usage_at_ns,
                });
                return vec![timing, request];
            }
        }
    }
    vec![request]
}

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
    /// reaches a reader that declared it reads it in an
    /// [`ExpectedEventRequest::RateLimitAbsorbedReason`] frame before the
    /// episode ([`NOTIFICATION_HOLD_REASON_ENV`]); every other reader decodes
    /// the episode as before, with the reason unknown.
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

/// The [`hold_reasons`] code of `reason`.
pub fn hold_reason_code(reason: ah_rest_api_contract::ProxyHoldReason) -> u8 {
    match reason {
        ah_rest_api_contract::ProxyHoldReason::RateLimit => hold_reasons::RATE_LIMIT,
        ah_rest_api_contract::ProxyHoldReason::Overload => hold_reasons::OVERLOAD,
    }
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
/// `specs/Halt-Discovery.md` § "Session silence detection").
///
/// The proxy raises one incident per silent period, classified by how the
/// session's last LLM exchange ended, and closes it when new traffic arrives.
/// The recorder writes each to the session's AHR file and delivers it on the
/// notification channel.
///
/// `unattended_only` and `on_silence` are the configuration as the proxy
/// received it, carried here because the two decisions they drive belong to
/// the recorder: only it knows whether a human has typed into the session,
/// and only it can launch an investigation. The notification socket is
/// one-way, so the proxy cannot ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ProxySilenceData {
    /// Agent Harbor session identifier (UTF-8; empty when unknown).
    pub session_id: Vec<u8>,
    /// The incident (UTF-8): one per silent period, shared by the notification
    /// that opens it and the one that closes it.
    pub incident_id: Vec<u8>,
    /// One of [`silence_states`].
    pub state: u8,
    /// One of [`silence_classes`].
    pub class: u8,
    /// The session's last exchange (UTF-8), the `exchange_id` of its captured
    /// traffic when the session captures any; empty when there was none.
    pub exchange_id: Vec<u8>,
    /// A short description of that exchange
    /// (`METHOD <endpoint family> -> status`), for a reader of the AHR file.
    /// Every part is matched against a fixed list
    /// ([`crate::traffic_capture::exchange_detail`]), never copied from the
    /// request, a provider's text or anything else the agent wrote.
    pub detail: Vec<u8>,
    /// When the last exchange ended (ns since the Unix epoch), or 0 when none
    /// has. The recorder's attended/unattended rule compares a human's typing
    /// against it: a human who typed *after* the turn ended is attending.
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

/// [`ProxySilenceData::state`] values.
pub mod silence_states {
    /// The session went silent: the incident is open.
    pub const OPENED: u8 = 0;
    /// New LLM traffic arrived: the incident is closed.
    pub const CLOSED: u8 = 1;
}

/// [`ProxySilenceData::class`] values, the four classes of
/// `specs/Halt-Discovery.md` § "Session silence detection".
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

/// Kind discriminator for [`QuestionEventData::kind`], mirroring the contract
/// `SessionAgentQuestionKind`.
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

/// The authoritative content of an agent-initiated question, extracted by the
/// proxy from the genuine question tool call.
///
/// `options_json` is a JSON-encoded array of option objects
/// (`[{ "id"?, "label", "description"? }, …]`); it is empty for free-form /
/// confirmation questions. Keeping the options as a JSON blob avoids growing the
/// SSZ union with a nested variable-length option list while still carrying the
/// exact labels the pipe surfaces.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct QuestionEventData {
    /// Session identifier (UTF-8 encoded).
    pub session_id: Vec<u8>,
    /// The genuine question tool's name (UTF-8, e.g. `request_user_input`).
    pub tool_name: Vec<u8>,
    /// Tool use / question id correlating this content with the rendered
    /// question (UTF-8).
    pub tool_use_id: Vec<u8>,
    /// Question kind (see [`question_kinds`]).
    pub kind: u8,
    /// The exact prompt text (UTF-8).
    pub prompt: Vec<u8>,
    /// JSON-encoded option array (see the struct docs). Empty for free-form /
    /// confirmation.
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

/// Kind discriminator for [`ShieldingEventData`].
pub mod shielding_event_kinds {
    /// `SecretShielded { secret_name, occurrences, direction }` — a known or
    /// detected secret was tokenized on a request (or rehydrated on a response).
    pub const SHIELDED: u8 = 0;
    /// `SecretLeakBlocked { secret_name, reason }` — in `strict` mode an
    /// outbound body could not be fully scanned and the request was blocked.
    pub const LEAK_BLOCKED: u8 = 1;
    /// `SecretShieldDegraded { reason }` — `on` mode forwarded a body it could
    /// not fully scan, or the pattern backstop was disabled.
    pub const DEGRADED: u8 = 2;
}

/// Direction discriminator for [`ShieldingEventData`].
pub mod shielding_directions {
    /// Outbound request: real secret values replaced with placeholders.
    pub const REQUEST: u8 = 0;
    /// Inbound response: placeholders restored to real values.
    pub const RESPONSE: u8 = 1;
    /// Not applicable (block/degraded events have no direction).
    pub const NONE: u8 = 2;
}

/// Data for an Outbound Secret Shielding observability event.
///
/// Carries only non-sensitive metadata — never the real secret value. The
/// `kind` field selects which logical event this represents
/// ([`shielding_event_kinds`]); fields not relevant to a given kind are empty
/// / zero (e.g. a `DEGRADED` event has an empty `secret_name` and a populated
/// `reason`; a `SHIELDED` event has an empty `reason`).
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ShieldingEventData {
    /// Session identifier (UTF-8 encoded; the proxy uses the origin host).
    pub session_id: Vec<u8>,
    /// Event kind (see [`shielding_event_kinds`]).
    pub kind: u8,
    /// Neutral placeholder / source name standing in for the secret. Safe to
    /// record. Empty for `DEGRADED`.
    pub secret_name: Vec<u8>,
    /// Number of occurrences shielded in this body (`SHIELDED` only; 0 else).
    pub occurrences: u32,
    /// Direction the shielding acted in (see [`shielding_directions`]).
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

    /// Stable lowercase wire name for the direction, for serialized events.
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
/// This captures metadata about every LLM API request/response pair,
/// regardless of whether the response contains tool calls. Combined
/// with the `ExpectedEventData` notifications for tool-bearing responses,
/// this provides complete observability of the agent's LLM interactions.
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
    /// Wall-clock timestamp when the request STARTED (ns since epoch).
    ///
    /// Session-Analytics M0 (agent-wait-time capture): a response-receipt
    /// timestamp (`received_at_ns`) alone does not let a consumer distinguish
    /// model-wait from proxy-wait. Capturing the request start (and
    /// [`latency_ms`](Self::latency_ms)) makes the in-flight window explicit so
    /// `ah_analytics::wait_time` can decompose it. `0` when the start was not
    /// captured (legacy/MITM paths without timing context).
    pub request_started_at_ns: u64,
    /// Total wall-clock the request was outstanding (start → response), ms.
    pub latency_ms: u64,
    /// Time the proxy spent rotating/refreshing credentials transparently
    /// inside this request, ms (the credential portion of proxy-wait).
    pub credential_wait_ms: u64,
    /// Time the proxy spent absorbing 429/529 capacity throttles (holding +
    /// retrying) transparently inside this request, ms (the rate-limit portion
    /// of proxy-wait).
    pub rate_limit_wait_ms: u64,
    /// Serving credentials-account name the proxy used for THIS request
    /// (Platform-Analytics PM1). UTF-8 encoded; empty when the account was not
    /// recorded. The proxy may switch credentials mid-session under throttling
    /// (see [`crate::proxy::CredentialSwitchEvent`]), so the account is stamped
    /// per-request rather than per-session — the analytics layer attributes
    /// served tokens (and the equivalent API-rate cost) to this account.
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
    /// since the Unix epoch; 0 when it saw none (`RequestTiming::first_usage_at_ns`).
    ///
    /// Not part of the SSZ layout: the recorder resolves `llm-api-proxy`
    /// apart from itself (`AH_LLM_API_PROXY_BIN`, `LLM_API_PROXY`, `PATH`),
    /// so the two can be different builds, and this layout is the one both
    /// shipped. The time reaches a reader that declared it reads it in an
    /// [`ExpectedEventRequest::LlmUsageTiming`] frame before the call
    /// ([`NOTIFICATION_USAGE_TIMING_ENV`]); every other reader decodes the
    /// call as before.
    #[ssz(skip_serializing, skip_deserializing)]
    pub first_usage_at_ns: u64,
}

/// The typed cache counts an [`LlmApiCallData`] carries, derived from a
/// normalised usage record so every capture path fills them the same way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LlmApiCallCache {
    pub read: u64,
    pub write: u64,
    pub write_5m: u64,
    pub write_1h: u64,
}

impl LlmApiCallCache {
    /// Cache counts of one typed usage record, in disjoint billing categories
    /// (`ah_llm_cost::UsageBreakdown`).
    pub fn from_usage(usage: &ah_domain_types::TokenUsage) -> Self {
        let breakdown = ah_llm_cost::UsageBreakdown::from_usage(usage);
        Self {
            read: breakdown.cache_read,
            write: breakdown.cache_write(),
            write_5m: breakdown.cache_write_5m,
            write_1h: breakdown.cache_write_1h,
        }
    }
}

/// Data for a sub-agent boundary notification.
///
/// Emitted when the proxy detects that the system prompt in an LLM request
/// differs from the "main" agent's system prompt, indicating a sub-agent
/// context switch. A `is_start = true` notification marks the beginning of
/// a sub-agent, and `is_start = false` marks the return to the main agent.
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
///
/// This structure contains all the information needed for listeners to
/// understand what tool execution is expected and whether it may modify
/// the filesystem.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
pub struct ExpectedEventData {
    /// Session identifier (UTF-8 encoded)
    pub session_id: Vec<u8>,
    /// Sequential index in the expected event timeline
    pub event_index: u32,
    /// Tool name (UTF-8 encoded, e.g., "read_file", "bash")
    pub tool_name: Vec<u8>,
    /// Tool use ID from the LLM response (UTF-8 encoded)
    ///
    /// For Anthropic: "toolu_..." prefix
    /// For OpenAI: "call_..." prefix
    pub tool_use_id: Vec<u8>,
    /// Type of signature for matching
    ///
    /// - 0: FilePath - `signature_value` contains the file path
    /// - 1: CommandPrefix - `signature_value` contains the command prefix
    /// - 2: ArgsHash - `signature_value` contains the hex hash
    pub signature_type: u8,
    /// Signature value (interpretation depends on signature_type)
    pub signature_value: Vec<u8>,
    /// Whether this tool may modify the filesystem
    ///
    /// When true, listeners should prepare for filesystem changes
    /// (e.g., take a pre-execution snapshot).
    pub may_modify_fs: bool,
    /// Source format of the LLM response
    ///
    /// - 0: OpenAI
    /// - 1: Anthropic
    pub source_format: u8,
    /// When the LLM response was received (nanoseconds since Unix epoch)
    pub received_at_ns: u64,
}

/// Response from listeners acknowledging expected event notifications.
#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum ExpectedEventResponse {
    /// Acknowledgement of a received event.
    ///
    /// The payload is the event_index that was acknowledged.
    Ack(u32),
    /// Error response indicating a problem processing the event.
    ///
    /// The payload is the error message (UTF-8 encoded).
    Error(Vec<u8>),
    /// The recorder's current `ah.turn` context, as a W3C `traceparent`
    /// value (UTF-8): what an `ah-traceparent` request header would carry
    /// (`specs/OpenTelemetry-Observability-Export.md` § "W3C Trace Context
    /// Propagation Across Process Boundaries", item 2). Stored in the
    /// server's [`crate::otel::RecorderTurn`], under which the proxy parents
    /// the `gen_ai.*` span of a request that names no `ah-traceparent`.
    /// Appended last so the SSZ union indices of the earlier variants are
    /// unchanged.
    TurnContext(Vec<u8>),
    /// Probe the provider of a held overload sequence (HD-AREQ6,
    /// `specs/Halt-Discovery.md` → "Probe before prompting"): the proxy sends
    /// one minimal request with the session's own credentials and model and
    /// answers on this connection alone with an
    /// [`ExpectedEventRequest::OverloadProbeResult`]. A proxy of an older
    /// build cannot decode it and stops reading the connection's client
    /// frames, so its recorder concludes `unanswered`. Appended last so the
    /// SSZ union indices of the earlier variants are unchanged.
    OverloadProbe(OverloadProbeData),
    /// The recorder began a new agent turn while the held sequence it names
    /// is open: it typed its resume prompt, or a human typed into the
    /// session (HD-AREQ7, `specs/Halt-Discovery.md` → "One turn's hold is
    /// capped"). The proxy restarts that sequence's turn hold
    /// ([`crate::overload_sequence::OverloadHoldSequences::turn_started`]),
    /// so the new turn is held under the whole `max_hold`, while the
    /// agent's re-sends of one turn stay capped together. Nothing answers
    /// it. Appended last so the SSZ union indices of the earlier variants
    /// are unchanged.
    OverloadTurnStarted(OverloadTurnStartedData),
}

/// Signature type constants for `ExpectedEventData::signature_type`.
pub mod signature_types {
    /// Signature is a file path (for file operations like read_file, write_file)
    pub const FILE_PATH: u8 = 0;
    /// Signature is a command prefix (for shell commands like bash)
    pub const COMMAND_PREFIX: u8 = 1;
    /// Signature is a hash of the full arguments (fallback)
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
    /// Cursor CLI native Connect/protobuf format
    pub const CURSOR: u8 = 3;
}

impl ExpectedEventData {
    /// Create a new ExpectedEventData from an ExpectedEvent.
    ///
    /// This is a convenience method for converting from the higher-level
    /// `ah_core::expected_events::ExpectedEvent` type.
    pub fn from_expected_event(
        event: &ah_core::expected_events::ExpectedEvent,
        session_id: &str,
    ) -> Self {
        use ah_core::expected_events::{ApiFormat, ToolArgsSignature};

        let (signature_type, signature_value) = match &event.signature {
            ToolArgsSignature::FilePath(path) => (
                signature_types::FILE_PATH,
                path.to_string_lossy().into_owned().into_bytes(),
            ),
            ToolArgsSignature::CommandPrefix(prefix) => {
                (signature_types::COMMAND_PREFIX, prefix.as_bytes().to_vec())
            }
            ToolArgsSignature::ArgsHash(hash) => {
                (signature_types::ARGS_HASH, hash.as_bytes().to_vec())
            }
        };

        let source_format = match event.source_format {
            ApiFormat::OpenAi => source_formats::OPENAI,
            ApiFormat::Anthropic => source_formats::ANTHROPIC,
            ApiFormat::Gemini => source_formats::GEMINI,
            ApiFormat::Cursor => source_formats::CURSOR,
        };

        Self {
            session_id: session_id.as_bytes().to_vec(),
            event_index: event.index as u32,
            tool_name: event.tool_name.as_bytes().to_vec(),
            tool_use_id: event.id.as_bytes().to_vec(),
            signature_type,
            signature_value,
            may_modify_fs: event.may_modify_fs,
            source_format,
            received_at_ns: event.received_at.timestamp_nanos_opt().unwrap_or(0) as u64,
        }
    }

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

impl LlmApiCallData {
    /// Get the session ID as a string.
    pub fn session_id_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.session_id)
    }

    /// Get the model name as a string.
    pub fn model_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.model)
    }

    /// Get the response summary as a string.
    pub fn response_summary_str(&self) -> Result<&str, std::str::Utf8Error> {
        std::str::from_utf8(&self.response_summary)
    }

    /// The proxy-attributable wait for this request, ms: the sum of the
    /// structured credential-rotation and rate-limit-absorb durations the proxy
    /// spent transparently recovering inside the request.
    pub fn proxy_wait_ms(&self) -> u64 {
        self.credential_wait_ms.saturating_add(self.rate_limit_wait_ms)
    }

    /// The model-attributable wait for this request, ms: the total latency minus
    /// the proxy-attributable portion (saturating, so a mis-measured overlap
    /// never underflows). This is the split Session-Analytics wants; it is
    /// derivable only because request start/latency + the structured proxy waits
    /// are captured, not from a response-receipt timestamp alone.
    pub fn model_wait_ms(&self) -> u64 {
        self.latency_ms.saturating_sub(self.proxy_wait_ms())
    }
}

/// Server that sends expected event notifications to connected clients.
///
/// The server listens on a Unix domain socket and broadcasts expected events
/// to all connected clients. Events are sent in length-prefixed SSZ format.
///
/// # Protocol
///
/// The wire protocol uses length-prefixed SSZ encoding:
/// - Message format: [4-byte little-endian length][raw SSZ bytes]
/// - Server sends `ExpectedEventRequest` messages
/// - Clients respond with `ExpectedEventResponse` messages
///
/// # Example
///
/// ```rust,ignore
/// use llm_api_proxy::notification_socket::NotificationSocketServer;
/// use std::path::Path;
///
/// // Create and start the server
/// let server = NotificationSocketServer::bind(Path::new("/tmp/llm-proxy-events.sock")).await?;
/// let event_tx = server.event_sender();
///
/// // Spawn the server task
/// tokio::spawn(async move {
///     server.run().await.unwrap();
/// });
///
/// // Send events from elsewhere in the application
/// let event_data = ExpectedEventData { /* ... */ };
/// event_tx.send(event_data)?;
/// ```
pub struct NotificationSocketServer {
    /// Cross-platform IPC listener for accepting client connections. `None`
    /// for a server that delivers only to a sink ([`Self::sink_only`]).
    listener: Option<ah_ipc::IpcListener>,
    /// Broadcast channel for publishing events to all connection handlers
    event_tx: broadcast::Sender<ExpectedEventRequest>,
    /// Cancelled for graceful termination. The accept loop and every
    /// client's writer wait on it in their `select!`, so an idle server has
    /// no timer to wake for (AD-AREQ9, finding R7: the 100 ms and 50 ms
    /// shutdown-flag polls it replaced woke each idle proxy 30 times a
    /// second).
    shutdown: CancellationToken,
    /// Tracks per-client handler tasks so callers can drain them after
    /// signalling shutdown. Without this, a handler that has not yet
    /// flushed a queued `LlmRequest` event to the socket is killed when
    /// the tokio runtime is dropped.
    client_tracker: TaskTracker,
    /// Sent first on every connection, before any broadcast event
    /// ([`Self::set_greeting`]).
    greeting: Option<ExpectedEventRequest>,
    /// Where a connected recorder's [`ExpectedEventResponse::TurnContext`]
    /// frames land ([`Self::set_recorder_turn`]).
    recorder_turn: crate::otel::RecorderTurn,
    /// What answers a connected recorder's
    /// [`ExpectedEventResponse::OverloadProbe`]
    /// ([`Self::set_overload_prober`]); `None` answers every probe
    /// [`overload_probe_outcomes::NO_SEQUENCE`]: this server holds no
    /// sequences.
    overload_prober: Option<crate::overload_probe::OverloadProber>,
    /// Path to the socket file (for Unix cleanup); `None` when nothing was
    /// bound.
    #[cfg(unix)]
    socket_path: Option<std::path::PathBuf>,
    /// The endpoint this server binds, for [`reader_declared`]; `None`
    /// when nothing was bound.
    endpoint: Option<std::path::PathBuf>,
    /// The values of [`NOTIFICATION_USAGE_TIMING_ENV`],
    /// [`NOTIFICATION_OVERLOAD_HOLD_ENV`] and [`NOTIFICATION_HOLD_REASON_ENV`]
    /// when the server was bound: the endpoints whose readers read
    /// [`ExpectedEventRequest::LlmUsageTiming`],
    /// [`ExpectedEventRequest::OverloadHold`] and
    /// [`ExpectedEventRequest::RateLimitAbsorbedReason`].
    readers: ReaderDeclarations,
}

impl NotificationSocketServer {
    /// Create a new notification socket server at the given path.
    ///
    /// This binds to the specified Unix socket path. If a socket already exists
    /// at the path, it will be removed before binding.
    ///
    /// # Arguments
    ///
    /// * `socket_path` - Path where the Unix socket will be created
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The parent directory doesn't exist and can't be created
    /// - The socket can't be bound (e.g., permission issues)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let server = NotificationSocketServer::bind(Path::new("/tmp/events.sock")).await?;
    /// ```
    pub async fn bind(socket_path: &Path) -> Result<Self, io::Error> {
        #[cfg(unix)]
        // Remove existing socket if present (stale from previous run)
        if socket_path.exists() {
            let _ = std::fs::remove_file(socket_path);
        }

        // Create parent directory if needed
        if let Some(parent) = socket_path.parent() {
            if !parent.exists() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let listener = ah_ipc::IpcListener::bind(socket_path)?;

        info!("Notification socket server bound to {:?}", socket_path);

        Ok(Self::with_listener(Some(listener), Some(socket_path)))
    }

    /// [`Self::bind`], or [`Self::sink_only`] where `socket_path` lies on a
    /// read-only mount (a Linux sandbox without a writable `/tmp`): the
    /// notifications are observation, so the agent starts without a listener,
    /// as it does for a recorder that never attaches.
    ///
    /// # Errors
    ///
    /// Every other error of [`Self::bind`].
    pub async fn bind_or_sink_only(socket_path: &Path) -> Result<Self, io::Error> {
        match Self::bind(socket_path).await {
            Err(error) if error.kind() == io::ErrorKind::ReadOnlyFilesystem => {
                warn!(
                    socket = %socket_path.display(),
                    %error,
                    "no notification socket on a read-only mount; delivering to the recorder's sink only"
                );
                Ok(Self::sink_only())
            }
            bound => bound,
        }
    }

    /// A server that binds no socket: it delivers its notifications only over
    /// the connections it makes itself ([`Self::attach_outbound`]).
    ///
    /// For a capture the macOS default sandbox runs: Seatbelt refuses the
    /// sandboxed process every `bind(2)` (its profile denies `network-bind`),
    /// and allowing it would let a sandboxed process put a listener where an
    /// unsandboxed client connects. Such a capture only connects out, to the
    /// recorder's sink (`specs/LLM-Request-Capture.md` § "The notification
    /// sink", LRC-AREQ6).
    pub fn sink_only() -> Self {
        info!("Notification socket server created without a listener (sink delivery only)");
        Self::with_listener(None, None)
    }

    fn with_listener(listener: Option<ah_ipc::IpcListener>, socket_path: Option<&Path>) -> Self {
        // 256 channel capacity provides good buffer for bursty tool calls
        let (event_tx, _) = broadcast::channel::<ExpectedEventRequest>(256);
        Self {
            listener,
            event_tx,
            shutdown: CancellationToken::new(),
            client_tracker: TaskTracker::new(),
            greeting: None,
            recorder_turn: crate::otel::RecorderTurn::default(),
            overload_prober: None,
            #[cfg(unix)]
            socket_path: socket_path.map(Path::to_path_buf),
            endpoint: socket_path.map(Path::to_path_buf),
            readers: ReaderDeclarations::from_env(),
        }
    }

    /// Whether this server bound a listener of its own (it did unless it
    /// was made with [`Self::sink_only`]).
    pub fn has_listener(&self) -> bool {
        self.listener.is_some()
    }

    /// Replace the declaration read from [`NOTIFICATION_USAGE_TIMING_ENV`]
    /// at bind time (tests, and an embedder that knows its reader).
    pub fn set_usage_timing_readers(&mut self, readers: Option<std::ffi::OsString>) {
        self.readers.usage_timing = readers;
    }

    /// Replace the declaration read from [`NOTIFICATION_OVERLOAD_HOLD_ENV`]
    /// at bind time (tests, and an embedder that knows its reader).
    pub fn set_overload_hold_readers(&mut self, readers: Option<std::ffi::OsString>) {
        self.readers.overload_hold = readers;
    }

    /// Replace the declaration read from [`NOTIFICATION_HOLD_REASON_ENV`]
    /// at bind time (tests, and an embedder that knows its reader).
    pub fn set_hold_reason_readers(&mut self, readers: Option<std::ffi::OsString>) {
        self.readers.hold_reason = readers;
    }

    /// Get a handle to the per-client task tracker so callers can drain
    /// in-flight connection handlers after signalling shutdown.
    ///
    /// Typical shutdown sequence:
    ///
    /// 1. Make sure every producer has finished calling `event_tx.send(...)`.
    /// 2. Call [`Self::shutdown`] to stop accepting new connections and to
    ///    instruct existing handlers to drain remaining broadcast events.
    /// 3. `tracker.close()` then `tracker.wait()` (with a timeout) here, to
    ///    block until every handler has written its queued bytes to the
    ///    client socket.
    /// 4. Abort the accept loop and let the tokio runtime drop.
    pub fn client_tracker(&self) -> TaskTracker {
        self.client_tracker.clone()
    }

    /// Send `greeting` first on every connection made from now on, accepted
    /// or outbound ([`Self::attach_outbound`]), before any broadcast event.
    ///
    /// For a fact about the whole launch that a consumer must get however
    /// late it connects, such as the launch's sources declaration
    /// (`specs/LLM-Traffic-Sources.md` § "The sources declaration"): a
    /// broadcast sent before a consumer subscribes is not delivered to it.
    pub fn set_greeting(&mut self, greeting: ExpectedEventRequest) {
        self.greeting = Some(greeting);
    }

    /// Store the `ah.turn` contexts connected recorders report
    /// ([`ExpectedEventResponse::TurnContext`]) in `turn`, the cell the
    /// process's [`crate::otel::ProxyTelemetry`] parents LLM spans under.
    /// Applies to connections made from now on.
    pub fn set_recorder_turn(&mut self, turn: crate::otel::RecorderTurn) {
        self.recorder_turn = turn;
    }

    /// The cell recorder turn contexts are stored in.
    pub fn recorder_turn(&self) -> crate::otel::RecorderTurn {
        self.recorder_turn.clone()
    }

    /// Answer the [`ExpectedEventResponse::OverloadProbe`]s connected
    /// recorders send with `prober`, which probes the provider of the held
    /// sequences of the proxy it was made for (HD-AREQ6). Applies to
    /// connections made from now on.
    pub fn set_overload_prober(&mut self, prober: crate::overload_probe::OverloadProber) {
        self.overload_prober = Some(prober);
    }

    /// Deliver this server's notifications over a connection to `sink`, a
    /// listener the consumer bound, as well as to the clients that connect to
    /// this server's own socket.
    ///
    /// This is the direction a sandboxed launch needs: the Linux local
    /// sandbox seals the directory of the recorder's notification socket
    /// read-only, so the capture inside cannot bind a listener there, but
    /// `connect(2)` through a read-only mount still reaches a listener the
    /// unsandboxed recorder bound (`specs/LLM-Request-Capture.md` § "The
    /// notification sink"). The connection carries exactly the stream an
    /// accepted client receives (length-prefixed SSZ `ExpectedEventRequest`s)
    /// and is drained on shutdown like one, through [`Self::client_tracker`].
    ///
    /// Connecting is retried until `budget` has elapsed. The subscription to
    /// the event channel is taken before this returns, so nothing published
    /// afterwards is missed.
    pub async fn attach_outbound(
        &self,
        sink: &Path,
        budget: std::time::Duration,
    ) -> Result<(), io::Error> {
        let deadline = tokio::time::Instant::now() + budget;
        let stream = loop {
            match ah_ipc::connect(sink).await {
                Ok(stream) => break stream,
                Err(error) if tokio::time::Instant::now() >= deadline => return Err(error),
                Err(error) => {
                    debug!(?sink, %error, "Notification sink not reachable yet; retrying");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        };
        let event_rx = self.event_tx.subscribe();
        let greeting = self.greeting.clone();
        let shutdown = self.shutdown.clone();
        let client = ClientFrames {
            turn: self.recorder_turn.clone(),
            prober: self.overload_prober.clone(),
        };
        let reads = self.readers.of(sink);
        self.client_tracker.spawn(async move {
            if let Err(e) =
                handle_client_connection(stream, greeting, event_rx, shutdown, client, reads).await
            {
                if is_client_disconnect(&e) {
                    debug!("The notification sink disconnected: {}", e);
                } else {
                    error!("Error delivering to the notification sink: {}", e);
                }
            }
        });
        info!("Notification socket server attached to sink {:?}", sink);
        Ok(())
    }

    /// Get a sender for publishing events to connected clients.
    ///
    /// The returned sender can be cloned and used from multiple tasks to
    /// publish events. Events are broadcast to all connected clients.
    ///
    /// # Returns
    ///
    /// A broadcast sender that can be used to publish `ExpectedEventData` events.
    pub fn event_sender(&self) -> broadcast::Sender<ExpectedEventRequest> {
        self.event_tx.clone()
    }

    /// Run the server, accepting connections and forwarding events.
    ///
    /// This method runs until the server is shut down. It accepts incoming
    /// connections and spawns handler tasks for each client.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener encounters an unrecoverable error.
    pub async fn run(mut self) -> Result<(), io::Error> {
        // A sink-only server has nothing to accept: its one connection was
        // made by `attach_outbound` and is tracked by `client_tracker`. It
        // only waits for shutdown, so callers drive both kinds the same way.
        let Some(mut listener) = self.listener.take() else {
            self.shutdown.cancelled().await;
            info!("Notification socket server (sink only) shut down");
            return Ok(());
        };
        info!("Notification socket server starting accept loop");

        loop {
            tokio::select! {
                // Shutdown wins over a connection that arrives at the same
                // moment, as the flag checked before each accept did.
                biased;
                () = self.shutdown.cancelled() => break,
                accept_result = listener.accept() => {
                    match accept_result {
                        Ok(stream) => {
                            debug!("Notification socket accepted new connection");
                            let event_rx = self.event_tx.subscribe();
                            let greeting = self.greeting.clone();
                            let shutdown = self.shutdown.clone();
                            let client = ClientFrames {
                                turn: self.recorder_turn.clone(),
                                prober: self.overload_prober.clone(),
                            };
                            let reads = self
                                .readers
                                .of(self.endpoint.as_deref().unwrap_or(Path::new("")));

                            self.client_tracker.spawn(async move {
                                if let Err(e) = handle_client_connection(stream, greeting, event_rx, shutdown, client, reads).await {
                                    if is_client_disconnect(&e) {
                                        debug!("Notification client disconnected: {}", e);
                                    } else {
                                        error!("Error handling notification client: {}", e);
                                    }
                                }
                            });
                        }
                        Err(e) => {
                            error!("Error accepting notification connection: {}", e);
                            // Continue accepting on transient errors
                        }
                    }
                }
            }
        }

        // Cleanup Unix socket file.
        #[cfg(unix)]
        if let Some(socket_path) = &self.socket_path {
            let _ = std::fs::remove_file(socket_path);
        }
        info!("Notification socket server shut down");

        Ok(())
    }

    /// Signal the server to shut down.
    ///
    /// This cancels the shutdown token: the `run` method returns at once,
    /// and each client's writer flushes what is queued and ends.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// A clone of the shutdown token, so external callers can request
    /// graceful shutdown (`cancel()`) even after `run()` has consumed
    /// `self`.
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }
}

/// Whether `error`, from writing to a notification client, means only that
/// the client went away: it closed its end (`BrokenPipe`), reset the
/// connection (`ConnectionReset`, `ConnectionAborted`), was no longer
/// connected (`NotConnected`) or ended mid-message (`UnexpectedEof`). Clients
/// connect and disconnect at will, the recorder among them, so a disconnect is
/// logged at `debug`, not as an error of the proxy's.
pub(crate) fn is_client_disconnect(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
            | io::ErrorKind::UnexpectedEof
    )
}

/// Handle a single client connection.
///
/// Receives events from the broadcast channel and forwards them to the client
/// using length-prefixed SSZ encoding. Optionally waits for acknowledgments.
///
/// On graceful shutdown (`shutdown` cancelled by a caller after every
/// producer has finished calling `event_tx.send(...)`), the handler still
/// drains any events currently queued in the broadcast buffer via
/// `try_recv` before returning. Without this drain, a `LlmRequest` event
/// that was placed in the broadcast buffer at the last moment by an
/// in-flight MITM handler would be lost when the tokio runtime is dropped.
///
/// The server's `greeting`, when it has one, is sent first.
///
/// The client's own frames are read concurrently by
/// [`read_client_responses`], which stores the recorder's turn contexts in
/// `client.turn` and starts the probes it asks for; the write loop never
/// waits on them. A probe's answer comes back to this connection's writer
/// alone, on a channel of its own, and is written between broadcast
/// notifications.
async fn handle_client_connection(
    stream: ah_ipc::BoxedIpcStream,
    greeting: Option<ExpectedEventRequest>,
    mut event_rx: broadcast::Receiver<ExpectedEventRequest>,
    shutdown: CancellationToken,
    client: ClientFrames,
    reads: ReaderFrames,
) -> io::Result<()> {
    let (read_half, write_half) = tokio::io::split(stream);
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::unbounded_channel();
    let responses = tokio::spawn(read_client_responses(read_half, client, reply_tx));
    // Abort the reader when this connection's writer ends, however it ends.
    let _responses = AbortOnDrop(responses);
    let mut writer = write_half;

    let send_request = async |stream: &mut tokio::io::WriteHalf<ah_ipc::BoxedIpcStream>,
                              request: ExpectedEventRequest|
           -> io::Result<()> {
        // A call's usage time and an episode's reason go first, in their own
        // frames, to a reader that declared it reads them, and an overload
        // notice only to a reader that declared it reads those (`frames_for`).
        for frame in frames_for(request, reads) {
            let request_bytes = frame.as_ssz_bytes();
            let request_len = request_bytes.len() as u32;
            stream.write_all(&request_len.to_le_bytes()).await?;
            stream.write_all(&request_bytes).await?;
        }
        stream.flush().await?;
        Ok(())
    };

    if let Some(greeting) = greeting {
        send_request(&mut writer, greeting).await?;
    }

    loop {
        // Wait for a request to send, or for shutdown. Shutdown is cancelled
        // after every producer has stopped, and the broadcast buffer is then
        // drained below, so checking it first loses nothing. No timer runs
        // here: an idle connection sleeps until one of the two happens.
        let request = tokio::select! {
            biased;
            () = shutdown.cancelled() => break,
            // A probe's answer, for this connection only: written as it is,
            // not through `frames_for`, since only a recorder that sent the
            // probe gets it.
            Some(reply) = reply_rx.recv() => {
                write_frame(&mut writer, &reply).await?;
                continue;
            }
            recv = event_rx.recv() => match recv {
                Ok(request) => request,
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    // Client is too slow, skip missed events
                    warn!("Notification client lagged, missed {} events", count);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    // Channel closed, server is shutting down
                    break;
                }
            },
        };

        send_request(&mut writer, request).await?;

        // Optionally read acknowledgment (non-blocking with timeout)
        // For now, we use fire-and-forget semantics for performance
        // A full implementation would wait for acks with timeout
    }

    // After shutdown, drain any events that producers placed into the
    // broadcast buffer just before we stopped looping. `try_recv` does
    // not block and returns `Empty` once the buffer is exhausted.
    loop {
        match event_rx.try_recv() {
            Ok(request) => {
                if let Err(e) = send_request(&mut writer, request).await {
                    if is_client_disconnect(&e) {
                        debug!(
                            "Notification client disconnected before the shutdown flush: {}",
                            e
                        );
                    } else {
                        warn!("Failed to flush queued notification on shutdown: {}", e);
                    }
                    break;
                }
            }
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Lagged(count)) => {
                warn!(
                    "Notification client lagged on drain, missed {} events",
                    count
                );
                continue;
            }
            Err(broadcast::error::TryRecvError::Closed) => break,
        }
    }

    Ok(())
}

/// Write one length-prefixed SSZ frame and flush it.
async fn write_frame(
    stream: &mut tokio::io::WriteHalf<ah_ipc::BoxedIpcStream>,
    request: &ExpectedEventRequest,
) -> io::Result<()> {
    let bytes = request.as_ssz_bytes();
    stream.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await
}

/// What a connection does with the frames its client sends.
#[derive(Clone)]
struct ClientFrames {
    /// Where a [`ExpectedEventResponse::TurnContext`] is stored.
    turn: crate::otel::RecorderTurn,
    /// What answers an [`ExpectedEventResponse::OverloadProbe`].
    prober: Option<crate::overload_probe::OverloadProber>,
}

/// The largest client frame read: a `TurnContext` is ~60 bytes, an
/// `OverloadProbe` names a sequence id (a UUID) and a number, and an
/// `Error` message has no business being larger.
const MAX_CLIENT_FRAME: usize = 4096;

/// Aborts a spawned task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Read the length-prefixed SSZ [`ExpectedEventResponse`] frames a client
/// sends, until it closes the connection. A [`ExpectedEventResponse::TurnContext`]
/// carrying a valid W3C `traceparent` becomes the current recorder turn; an
/// invalid one is logged and ignored (never adopted as a parent). An
/// [`ExpectedEventResponse::OverloadProbe`] starts a probe of its own, so
/// the reading goes on while it runs, and its answer goes to `replies`, the
/// connection's writer. An [`ExpectedEventResponse::OverloadTurnStarted`]
/// restarts the turn hold of the prober's sequence it names. An oversized or undecodable frame ends the reading
/// (the stream can no longer be framed) but not the connection's
/// notifications.
async fn read_client_responses(
    mut read: tokio::io::ReadHalf<ah_ipc::BoxedIpcStream>,
    client: ClientFrames,
    replies: tokio::sync::mpsc::UnboundedSender<ExpectedEventRequest>,
) {
    let ClientFrames { turn, prober } = client;
    use tokio::io::AsyncReadExt;
    loop {
        let mut len = [0u8; 4];
        if read.read_exact(&mut len).await.is_err() {
            return;
        }
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_CLIENT_FRAME {
            warn!(
                len,
                "oversized notification client frame; ignoring the client's frames"
            );
            return;
        }
        let mut frame = vec![0u8; len];
        if read.read_exact(&mut frame).await.is_err() {
            return;
        }
        match <ExpectedEventResponse as ssz::Decode>::from_ssz_bytes(&frame) {
            Ok(ExpectedEventResponse::TurnContext(value)) => {
                match std::str::from_utf8(&value).map_err(|e| e.to_string()).and_then(|value| {
                    ah_otel::TraceContext::parse(value, None).map_err(|e| e.to_string())
                }) {
                    Ok(context) => turn.set(context),
                    Err(error) => debug!(%error, "ignoring an invalid recorder turn context"),
                }
            }
            Ok(ExpectedEventResponse::OverloadProbe(probe)) => {
                let prober = prober.clone();
                let replies = replies.clone();
                tokio::spawn(async move {
                    let result = match prober {
                        Some(prober) => prober.probe(&probe).await,
                        None => crate::overload_probe::no_sequence(&probe),
                    };
                    // The connection may have closed meanwhile: nothing to
                    // answer then.
                    let _ = replies.send(ExpectedEventRequest::OverloadProbeResult(result));
                });
            }
            // In order with the connection's other frames, so a probe sent
            // after it sees the restarted turn.
            Ok(ExpectedEventResponse::OverloadTurnStarted(started)) => {
                if let Some(prober) = prober.as_ref() {
                    prober.turn_started(&started);
                }
            }
            Ok(_) => {}
            Err(error) => {
                warn!(
                    ?error,
                    "undecodable notification client frame; ignoring the client's frames"
                );
                return;
            }
        }
    }
}

/// Boxed broadcast send error for expected-event notifications.
pub type ExpectedEventSendError = Box<broadcast::error::SendError<ExpectedEventRequest>>;

/// Send an expected event through the broadcast channel.
///
/// This is a convenience function for publishing events. It handles the
/// case where there are no subscribers (which returns an error from send).
///
/// # Arguments
///
/// * `tx` - The broadcast sender from `NotificationSocketServer::event_sender()`
/// * `event` - The event data to send
///
/// # Returns
///
/// `Ok(())` if the event was sent successfully or if there are no subscribers.
/// `Err` is never returned since no-subscriber is treated as success.
pub fn send_expected_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: ExpectedEventData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::Event(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            // No subscribers is not an error condition - just means nobody is listening
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send an Outbound Secret Shielding event through the broadcast channel.
///
/// No-subscriber is treated as success (the proxy may run before any recorder
/// connects).
pub fn send_shielding_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: ShieldingEventData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::Shielding(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send an agent-question notification through the broadcast channel.
///
/// No-subscriber is treated as success (the proxy may run before any recorder
/// connects).
pub fn send_question_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: QuestionEventData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::QuestionAsked(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send an absorbed-overload (prevented-halt) notification through the
/// broadcast channel.
///
/// No-subscriber is treated as success (the proxy may run before any recorder
/// connects).
pub fn send_rate_limit_absorbed_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: RateLimitAbsorbedData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::RateLimitAbsorbed(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one login refusal ([`ExpectedEventRequest::LoginRejected`]) through
/// the broadcast channel. No subscriber is success, as for every
/// notification.
pub fn send_login_rejected_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: LoginRejectedData,
) -> Result<(), ExpectedEventSendError> {
    match tx.send(ExpectedEventRequest::LoginRejected(event)) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one held-overload-sequence notice
/// ([`ExpectedEventRequest::OverloadHold`]) through the broadcast channel.
/// No subscriber is success, as for every notification.
pub fn send_overload_hold_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: OverloadHoldData,
) -> Result<(), ExpectedEventSendError> {
    match tx.send(ExpectedEventRequest::OverloadHold(event)) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one spend signal ([`ExpectedEventRequest::SpendSignal`]) through the
/// broadcast channel. No subscriber is success, as for every notification.
pub fn send_spend_signal_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: SpendSignalData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::SpendSignal(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one LLM traffic capture notification (a body chunk or the cap
/// notice) through the broadcast channel.
///
/// No-subscriber is treated as success (the proxy may run before any recorder
/// connects).
pub fn send_llm_traffic_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: LlmTrafficData,
) -> Result<(), ExpectedEventSendError> {
    match tx.send(ExpectedEventRequest::LlmTraffic(event)) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one session-silence notification (an incident opening or closing)
/// through the broadcast channel.
///
/// No-subscriber is treated as success (the proxy may run before any recorder
/// connects).
pub fn send_proxy_silence_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: ProxySilenceData,
) -> Result<(), ExpectedEventSendError> {
    match tx.send(ExpectedEventRequest::ProxySilence(event)) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// Send one traffic-source record (`specs/LLM-Traffic-Sources.md`) through the
/// broadcast channel.
///
/// No-subscriber is treated as success (the relay may run before any recorder
/// connects, or under a recorder that offers no socket).
pub fn send_traffic_source_records(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    data: TrafficSourceRecordsData,
) -> Result<(), ExpectedEventSendError> {
    match tx.send(ExpectedEventRequest::TrafficSourceRecords(data)) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

/// The sources declaration of a launch this proxy captures locally, as a MITM
/// capture wrapper around the agent (`specs/LLM-Traffic-Sources.md` § "The
/// sources declaration"): `local-mitm`, with `bodies` when it records
/// `LlmTraffic` bodies (`--record-llm-traffic-in-ahr`). Only the wrapper knows
/// that, so it, and not the recorder, declares.
pub fn local_capture_sources_declaration(bodies: bool) -> TrafficSourceRecordsData {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_LOCAL_MITM, SourcesDeclaration, TrafficSourceEvent,
    };
    let declaration =
        TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, bodies));
    TrafficSourceRecordsData {
        // The recorder attributes it to the session it records.
        session_id: Vec::new(),
        kind: declaration.kind().as_bytes().to_vec(),
        payload: declaration.payload_json(),
        sent_at_ns: chrono::Utc::now()
            .timestamp_nanos_opt()
            .and_then(|ns| u64::try_from(ns).ok())
            .unwrap_or(0),
    }
}

/// Send a tool-result completion event through the broadcast channel.
pub fn send_tool_result_event(
    tx: &broadcast::Sender<ExpectedEventRequest>,
    event: ExpectedEventData,
) -> Result<(), ExpectedEventSendError> {
    let request = ExpectedEventRequest::ToolResult(event);
    match tx.send(request) {
        Ok(_) => Ok(()),
        Err(e) => {
            if tx.receiver_count() == 0 {
                Ok(())
            } else {
                Err(Box::new(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssz::Decode;
    use tokio::io::AsyncReadExt;

    /// Test SSZ encoding and decoding of ExpectedEventData.
    #[test]
    fn test_notification_socket_ssz_roundtrip() {
        let event_data = ExpectedEventData {
            session_id: b"test-session-123".to_vec(),
            event_index: 42,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc123xyz".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        // Encode
        let encoded = event_data.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventData::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventData");

        assert_eq!(decoded, event_data);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session-123");
        assert_eq!(decoded.tool_name_str().unwrap(), "read_file");
        assert_eq!(decoded.tool_use_id_str().unwrap(), "toolu_abc123xyz");
        assert_eq!(decoded.signature_value_str().unwrap(), "src/main.rs");
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::Event variant.
    #[test]
    fn test_expected_event_request_event_roundtrip() {
        let event_data = ExpectedEventData {
            session_id: b"session-456".to_vec(),
            event_index: 0,
            tool_name: b"bash".to_vec(),
            tool_use_id: b"call_xyz789".to_vec(),
            signature_type: signature_types::COMMAND_PREFIX,
            signature_value: b"cargo".to_vec(),
            may_modify_fs: true,
            source_format: source_formats::OPENAI,
            received_at_ns: 1_706_300_000_000_000_000,
        };

        let request = ExpectedEventRequest::Event(event_data);

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(data.tool_name_str().unwrap(), "bash");
                assert!(data.may_modify_fs);
            }
            _ => panic!("Expected Event variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::SessionEnd variant.
    #[test]
    fn test_expected_event_request_session_end_roundtrip() {
        let request = ExpectedEventRequest::SessionEnd(b"session-789".to_vec());

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::SessionEnd(session_id) => {
                assert_eq!(std::str::from_utf8(&session_id).unwrap(), "session-789");
            }
            _ => panic!("Expected SessionEnd variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventResponse::Ack variant.
    #[test]
    fn test_expected_event_response_ack_roundtrip() {
        let response = ExpectedEventResponse::Ack(42);

        // Encode
        let encoded = response.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventResponse");

        assert_eq!(decoded, response);

        match decoded {
            ExpectedEventResponse::Ack(idx) => assert_eq!(idx, 42),
            _ => panic!("Expected Ack variant"),
        }
    }

    /// Test SSZ roundtrip for ExpectedEventResponse::Error variant.
    #[test]
    fn test_expected_event_response_error_roundtrip() {
        let response = ExpectedEventResponse::Error(b"Something went wrong".to_vec());

        // Encode
        let encoded = response.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventResponse::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventResponse");

        assert_eq!(decoded, response);

        match decoded {
            ExpectedEventResponse::Error(msg) => {
                assert_eq!(std::str::from_utf8(&msg).unwrap(), "Something went wrong");
            }
            _ => panic!("Expected Error variant"),
        }
    }

    /// Test conversion from ExpectedEvent to ExpectedEventData.
    #[test]
    fn test_from_expected_event() {
        use ah_core::expected_events::{ApiFormat, ExpectedEvent};

        let event = ExpectedEvent::new(
            "toolu_test123".to_string(),
            5,
            "write_file".to_string(),
            serde_json::json!({"path": "/tmp/test.txt", "content": "hello"}),
            ApiFormat::Anthropic,
        );

        let data = ExpectedEventData::from_expected_event(&event, "my-session");

        assert_eq!(data.session_id_str().unwrap(), "my-session");
        assert_eq!(data.event_index, 5);
        assert_eq!(data.tool_name_str().unwrap(), "write_file");
        assert_eq!(data.tool_use_id_str().unwrap(), "toolu_test123");
        assert_eq!(data.signature_type, signature_types::FILE_PATH);
        assert_eq!(data.signature_value_str().unwrap(), "/tmp/test.txt");
        assert!(data.may_modify_fs);
        assert_eq!(data.source_format, source_formats::ANTHROPIC);
        assert!(data.received_at_ns > 0);
    }

    /// Test signature type constants.
    #[test]
    fn test_signature_type_constants() {
        assert_eq!(signature_types::FILE_PATH, 0);
        assert_eq!(signature_types::COMMAND_PREFIX, 1);
        assert_eq!(signature_types::ARGS_HASH, 2);
    }

    /// Test source format constants.
    #[test]
    fn test_source_format_constants() {
        assert_eq!(source_formats::OPENAI, 0);
        assert_eq!(source_formats::ANTHROPIC, 1);
        assert_eq!(source_formats::GEMINI, 2);
        assert_eq!(source_formats::CURSOR, 3);
    }

    /// Test encoding size is reasonable.
    #[test]
    fn test_encoding_size() {
        let event_data = ExpectedEventData {
            session_id: b"session-123".to_vec(),
            event_index: 0,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_abc".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"src/main.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 0,
        };

        let encoded = event_data.as_ssz_bytes();

        // SSZ encoding should be compact
        // The total data size is around 60 bytes, SSZ adds minimal overhead
        assert!(encoded.len() < 200, "Encoded size should be compact");
        assert!(encoded.len() > 50, "Encoded size should contain all data");
    }

    /// The local capture wrapper's declaration is one the recorder accepts
    /// from the wire, and says local capture with bodies only when they are
    /// recorded (`specs/LLM-Traffic-Sources.md` § "The sources declaration").
    #[test]
    fn local_capture_declaration_is_accepted_by_the_recorder() {
        use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
        for bodies in [false, true] {
            let data = local_capture_sources_declaration(bodies);
            let event =
                TrafficSourceEvent::event_from_wire(&data.kind, &data.payload, Some("s-1"), 0)
                    .expect("the recorder accepts the declaration");
            let Some(TrafficSourceEvent::Sources(declaration)) =
                TrafficSourceEvent::from_event(&event)
            else {
                panic!("a sources declaration");
            };
            assert_eq!(declaration.recording, "on");
            assert_eq!(declaration.session_events.capture, "local-mitm");
            assert_eq!(declaration.session_events.bodies, bodies);
            assert!(declaration.proxy_capture.is_none() && declaration.relay_tunnels.is_none());
            // It survives the SSZ wire unchanged.
            let request = ExpectedEventRequest::TrafficSourceRecords(data.clone());
            let decoded = ExpectedEventRequest::from_ssz_bytes(&request.as_ssz_bytes())
                .expect("decode the notification");
            assert_eq!(decoded, request);
        }
    }

    /// Test that NotificationSocketServer can bind to a socket path.
    #[tokio::test]
    async fn test_notification_socket_server_bind() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = temp_dir.path().join("test-events.sock");

        // Server should bind successfully
        let server = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind server");

        // On Unix, the domain socket appears as a file on disk.
        // On Windows, named pipes live in a virtual namespace so there is no
        // file to check. Instead verify the pipe is connectable.
        #[cfg(unix)]
        assert!(socket_path.exists(), "Socket file should exist after bind");
        #[cfg(windows)]
        {
            // Verify the named pipe was created by attempting to open it.
            let pipe_name = ah_ipc::to_pipe_name(&socket_path);
            tokio::net::windows::named_pipe::ClientOptions::new()
                .open(&pipe_name)
                .expect("Named pipe should be connectable after bind");
        }

        // Get a sender - should work
        let _sender = server.event_sender();

        // Shutdown and cleanup
        server.shutdown();
    }

    /// Test that binding to an existing socket replaces it.
    #[tokio::test]
    async fn test_notification_socket_server_replaces_existing() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = temp_dir.path().join("test-events-replace.sock");

        // Create first server
        let server1 = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind first server");
        server1.shutdown();
        // On Windows, named pipes are released when all handles are closed (on
        // drop), not when the socket file is deleted like on Unix.  Explicitly
        // drop the first server so the pipe name becomes available again.
        drop(server1);

        // Creating second server should succeed (replaces stale socket)
        let server2 = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind second server (should replace existing)");
        server2.shutdown();
    }

    /// Test server-client roundtrip communication.
    /// A client that connects after an event was broadcast to nobody still
    /// gets the server's greeting, first, and then the events sent after it
    /// subscribed (`specs/LLM-Traffic-Sources.md`: a recorder that attaches
    /// late still receives the launch's sources declaration).
    #[tokio::test]
    async fn a_late_client_gets_the_greeting_first() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("greeting.sock");
        let mut server = NotificationSocketServer::bind(&socket_path).await.expect("bind");
        let greeting =
            ExpectedEventRequest::TrafficSourceRecords(local_capture_sources_declaration(false));
        server.set_greeting(greeting.clone());
        let event_tx = server.event_sender();
        let run = tokio::spawn(server.run());
        // Sent before anyone subscribes: never delivered.
        send_traffic_source_records(&event_tx, local_capture_sources_declaration(true))
            .expect("no subscriber is not an error");

        let mut client = ah_ipc::connect(&socket_path).await.expect("connect");
        let mut read_frame = async || {
            let mut len = [0u8; 4];
            client.read_exact(&mut len).await.expect("a frame length");
            let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
            client.read_exact(&mut body).await.expect("a frame");
            ExpectedEventRequest::from_ssz_bytes(&body).expect("decode")
        };
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), read_frame())
            .await
            .expect("the greeting arrives");
        assert_eq!(
            first, greeting,
            "the greeting comes first, and the early send is lost"
        );

        // Once subscribed, broadcasts follow the greeting.
        let later = ExpectedEventRequest::TrafficSourceRecords(TrafficSourceRecordsData {
            kind: b"relay_tunnels".to_vec(),
            payload: b"{}".to_vec(),
            ..TrafficSourceRecordsData::default()
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while event_tx.receiver_count() == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        event_tx.send(later.clone()).expect("a subscriber");
        let second = tokio::time::timeout(std::time::Duration::from_secs(5), read_frame())
            .await
            .expect("the event arrives");
        assert_eq!(second, later);
        run.abort();
    }

    /// The log records of one test, captured from its own subscriber.
    #[cfg(unix)]
    #[derive(Clone, Default)]
    struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    #[cfg(unix)]
    impl io::Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
        type Writer = CapturedLog;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[cfg(unix)]
    impl CapturedLog {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
                .into_owned()
        }
    }

    /// A notification client that goes away before the server has written to
    /// it is a disconnect, not an error of the proxy's: the server's greeting
    /// write fails with `EPIPE`, and the log says so at `debug`, never at
    /// `ERROR`. A fleet session showed `ERROR ... Error handling notification
    /// client: Broken pipe (os error 32)`, printed into the agent's terminal.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_client_that_disconnects_is_logged_as_a_disconnect_not_an_error() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let log = CapturedLog::default();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::filter::LevelFilter::DEBUG)
            .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(log.clone()));
        let _default = tracing::subscriber::set_default(subscriber);

        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("disconnect.sock");
        let mut server = NotificationSocketServer::bind(&socket_path).await.expect("bind");
        server.set_greeting(ExpectedEventRequest::TrafficSourceRecords(
            local_capture_sources_declaration(false),
        ));
        let clients = server.client_tracker();
        let shutdown = server.shutdown_token();
        // The client connects and closes before the server runs at all, so
        // the server's first write, the greeting, goes to a closed peer. This
        // test's runtime has one thread: nothing below runs until it awaits.
        drop(ah_ipc::connect(&socket_path).await.expect("connect"));
        let run = tokio::spawn(server.run());

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while !log.text().contains("disconnected") && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if log.text().contains("ERROR") {
                break;
            }
        }
        shutdown.cancel();
        clients.close();
        clients.wait().await;
        let _ = run.await;

        let text = log.text();
        assert!(
            !text.lines().any(|line| line.contains("ERROR")),
            "a client disconnect must not be logged as an error:\n{text}"
        );
        assert!(
            text.lines().any(|line| line.contains("DEBUG")
                && line.contains("Notification client disconnected")
                && line.contains("Broken pipe")),
            "the disconnect is logged at debug, with its cause:\n{text}"
        );
    }

    /// Every way a write learns that the client went away is a disconnect;
    /// anything else stays an error.
    #[test]
    fn client_disconnects_are_told_from_errors() {
        for kind in [
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::NotConnected,
            io::ErrorKind::UnexpectedEof,
        ] {
            assert!(is_client_disconnect(&io::Error::from(kind)), "{kind:?}");
        }
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidData,
            io::ErrorKind::TimedOut,
            io::ErrorKind::Other,
        ] {
            assert!(!is_client_disconnect(&io::Error::from(kind)), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn test_notification_socket_roundtrip() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = temp_dir.path().join("test-roundtrip.sock");

        // Create and start server
        let server = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind server");
        let event_tx = server.event_sender();

        // Start server in background
        let server_handle = tokio::spawn(async move {
            let _ = server.run().await;
        });

        // Give server time to start accepting
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;

        // Connect a client
        let mut client = ah_ipc::connect(&socket_path).await.expect("Failed to connect client");

        // Wait for the server to accept the connection and set up the subscriber.
        // The connection handler spawns a task that subscribes to the broadcast channel.
        // We need to give it time to subscribe before sending events.
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        // Create test event
        let test_event = ExpectedEventData {
            session_id: b"test-session".to_vec(),
            event_index: 0,
            tool_name: b"read_file".to_vec(),
            tool_use_id: b"toolu_roundtrip".to_vec(),
            signature_type: signature_types::FILE_PATH,
            signature_value: b"test.rs".to_vec(),
            may_modify_fs: false,
            source_format: source_formats::ANTHROPIC,
            received_at_ns: 1_000_000_000,
        };

        // Send event - there should now be a subscriber
        let send_result = event_tx.send(ExpectedEventRequest::Event(test_event.clone()));
        assert!(
            send_result.is_ok(),
            "Failed to send event: {:?}",
            send_result.err()
        );

        // Read from client
        let mut len_buf = [0u8; 4];
        client.read_exact(&mut len_buf).await.expect("Failed to read length");
        let msg_len = u32::from_le_bytes(len_buf) as usize;

        let mut msg_buf = vec![0u8; msg_len];
        client.read_exact(&mut msg_buf).await.expect("Failed to read message");

        // Decode and verify
        let request =
            ExpectedEventRequest::from_ssz_bytes(&msg_buf).expect("Failed to decode request");

        match request {
            ExpectedEventRequest::Event(data) => {
                assert_eq!(data.session_id, test_event.session_id);
                assert_eq!(data.tool_name, test_event.tool_name);
                assert_eq!(data.tool_use_id, test_event.tool_use_id);
                assert_eq!(data.event_index, test_event.event_index);
            }
            _ => panic!("Expected Event variant"),
        }

        // Cleanup
        server_handle.abort();
    }

    /// The spend circuit-breaker signal (Spend Circuit-Breakers M3, Deliverable
    /// 4) crosses a real Unix socket: the warning sent with
    /// [`send_spend_signal_event`] reaches the recorder's client as an SSZ
    /// frame and decodes back to the same fields.
    #[tokio::test]
    async fn test_spend_signal_roundtrip_over_socket() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = temp_dir.path().join("test-spend-signal.sock");
        let server = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind server");
        let event_tx = server.event_sender();
        let server_handle = tokio::spawn(async move {
            let _ = server.run().await;
        });
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        let mut client = ah_ipc::connect(&socket_path).await.expect("Failed to connect client");
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        let sent = SpendSignalData {
            session_id: b"ses-socket".to_vec(),
            kind: 0,
            scope: b"role:implementer".to_vec(),
            window: b"per_branch".to_vec(),
            unit: b"usd".to_vec(),
            limit: 300_000,
            spent: 240_000,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
            recorded_at_ms: 1_800_000_000_123,
        };
        send_spend_signal_event(&event_tx, sent.clone()).expect("the signal is sent");

        let mut len_buf = [0u8; 4];
        client.read_exact(&mut len_buf).await.expect("Failed to read length");
        let mut msg_buf = vec![0u8; u32::from_le_bytes(len_buf) as usize];
        client.read_exact(&mut msg_buf).await.expect("Failed to read message");
        match ExpectedEventRequest::from_ssz_bytes(&msg_buf).expect("Failed to decode request") {
            ExpectedEventRequest::SpendSignal(got) => {
                assert_eq!(got.session_id, sent.session_id);
                assert_eq!(got.kind, 0, "a soft-threshold warning");
                assert_eq!(got.scope, sent.scope);
                assert_eq!(got.window, sent.window);
                assert_eq!(got.unit, sent.unit);
                assert_eq!(got.limit, sent.limit);
                assert_eq!(got.spent, sent.spent);
                assert_eq!(got.soft_warn_percent, 80);
                assert_eq!(got.hard_limit_percent, 100);
                assert_eq!(got.recorded_at_ms, sent.recorded_at_ms);
            }
            other => panic!("Expected SpendSignal variant, got {other:?}"),
        }
        server_handle.abort();
    }

    /// The breaker-armed signal (`kind == 1`, Spend Circuit-Breakers M3,
    /// Deliverable 4) crosses a real Unix socket with its scope and its
    /// tripped flag: the recorder's client reads a frame whose kind is 1 and
    /// whose scope, window, unit, limit and spent are the tripped limit's.
    #[tokio::test]
    async fn test_breaker_armed_spend_signal_roundtrip_over_socket() {
        let temp_dir = tempfile::tempdir().expect("Failed to create temp dir");
        let socket_path = temp_dir.path().join("test-breaker-signal.sock");
        let server = NotificationSocketServer::bind(&socket_path)
            .await
            .expect("Failed to bind server");
        let event_tx = server.event_sender();
        let server_handle = tokio::spawn(async move {
            let _ = server.run().await;
        });
        tokio::time::sleep(tokio::time::Duration::from_millis(50)).await;
        let mut client = ah_ipc::connect(&socket_path).await.expect("Failed to connect client");
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;

        // The turn that armed the breaker: 400,000 microdollars spent against a
        // 300,000 cap, so the signal is the trip (kind 1) and not a warning.
        let sent = SpendSignalData {
            session_id: b"ses-breaker".to_vec(),
            kind: 1,
            scope: b"role:implementer".to_vec(),
            window: b"per_branch".to_vec(),
            unit: b"usd".to_vec(),
            limit: 300_000,
            spent: 400_000,
            soft_warn_percent: 80,
            hard_limit_percent: 100,
            recorded_at_ms: 1_800_000_000_456,
        };
        send_spend_signal_event(&event_tx, sent.clone()).expect("the signal is sent");

        let mut len_buf = [0u8; 4];
        client.read_exact(&mut len_buf).await.expect("Failed to read length");
        let mut msg_buf = vec![0u8; u32::from_le_bytes(len_buf) as usize];
        client.read_exact(&mut msg_buf).await.expect("Failed to read message");
        match ExpectedEventRequest::from_ssz_bytes(&msg_buf).expect("Failed to decode request") {
            ExpectedEventRequest::SpendSignal(got) => {
                assert_eq!(got.session_id, sent.session_id);
                assert_eq!(got.kind, 1, "the breaker is armed: the tripped flag");
                assert_eq!(got.scope, b"role:implementer".to_vec());
                assert_eq!(got.window, b"per_branch".to_vec());
                assert_eq!(got.unit, b"usd".to_vec());
                assert_eq!(got.limit, 300_000);
                assert_eq!(got.spent, 400_000);
                assert_eq!(got.soft_warn_percent, 80);
                assert_eq!(got.hard_limit_percent, 100);
                assert_eq!(got.recorded_at_ms, sent.recorded_at_ms);
            }
            other => panic!("Expected SpendSignal variant, got {other:?}"),
        }
        server_handle.abort();
    }

    /// Test SSZ roundtrip for LlmApiCallData.
    #[test]
    fn test_llm_api_call_data_ssz_roundtrip() {
        let llm_call = LlmApiCallData {
            session_id: b"test-session-456".to_vec(),
            model: b"claude-sonnet-4-20250514".to_vec(),
            message_count: 7,
            has_tool_calls: false,
            input_tokens: 1500,
            output_tokens: 350,
            raw_usage_json: br#"{"input_tokens":1500,"output_tokens":350}"#.to_vec(),
            response_summary: b"I'll analyze the code structure...".to_vec(),
            received_at_ns: 1_706_300_000_000_000_000,
            request_started_at_ns: 1_706_299_998_000_000_000,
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
                // Not in the SSZ layout (`usage_timing_tests`).
                first_usage_at_ns: 0,
            }),
        };

        // Encode
        let encoded = llm_call.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded =
            LlmApiCallData::from_ssz_bytes(&encoded).expect("Failed to decode LlmApiCallData");

        assert_eq!(decoded, llm_call);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session-456");
        assert_eq!(decoded.model_str().unwrap(), "claude-sonnet-4-20250514");
        assert_eq!(decoded.message_count, 7);
        assert!(!decoded.has_tool_calls);
        assert_eq!(decoded.input_tokens, 1500);
        assert_eq!(decoded.output_tokens, 350);
        assert_eq!(
            std::str::from_utf8(&decoded.raw_usage_json).unwrap(),
            r#"{"input_tokens":1500,"output_tokens":350}"#
        );
        // Timing fields survive the SSZ round-trip and the model/proxy split is
        // derivable (Session-Analytics M0 agent-wait-time capture).
        assert_eq!(decoded.request_started_at_ns, 1_706_299_998_000_000_000);
        assert_eq!(decoded.latency_ms, 2_000);
        assert_eq!(decoded.credential_wait_ms, 300);
        assert_eq!(decoded.rate_limit_wait_ms, 500);
        assert_eq!(decoded.proxy_wait_ms(), 800);
        assert_eq!(decoded.model_wait_ms(), 1_200);
        assert_eq!(
            decoded.response_summary_str().unwrap(),
            "I'll analyze the code structure..."
        );
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::LlmApiCall variant.
    #[test]
    fn test_expected_event_request_llm_api_call_roundtrip() {
        let llm_call = LlmApiCallData {
            session_id: b"session-789".to_vec(),
            model: b"gpt-4o".to_vec(),
            message_count: 3,
            has_tool_calls: true,
            input_tokens: 500,
            output_tokens: 200,
            raw_usage_json: br#"{"prompt_tokens":500,"completion_tokens":200}"#.to_vec(),
            response_summary: b"Let me read that file.".to_vec(),
            received_at_ns: 1_706_400_000_000_000_000,
            request_started_at_ns: 1_706_399_999_000_000_000,
            latency_ms: 1_000,
            credential_wait_ms: 0,
            rate_limit_wait_ms: 0,
            serving_credential_account: b"secondary".to_vec(),
            ..Default::default()
        };

        let request = ExpectedEventRequest::LlmApiCall(llm_call.clone());

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest::LlmApiCall");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::LlmApiCall(data) => {
                assert_eq!(data.model_str().unwrap(), "gpt-4o");
                assert!(data.has_tool_calls);
                assert_eq!(data.message_count, 3);
            }
            _ => panic!("Expected LlmApiCall variant"),
        }
    }

    /// A server attached to a sink the consumer bound delivers its
    /// notifications over that connection, including one published just
    /// before shutdown (the drain), and the attachment is what a sandboxed
    /// capture uses instead of a listener of its own
    /// (`specs/LLM-Request-Capture.md` § "The notification sink").
    #[cfg(unix)]
    #[tokio::test]
    async fn attached_sink_receives_the_notifications_and_the_shutdown_drain() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink_path = dir.path().join("sink.sock");
        let mut sink = ah_ipc::IpcListener::bind(&sink_path).expect("bind the sink");
        let server = NotificationSocketServer::bind(&dir.path().join("events.sock"))
            .await
            .expect("bind the server");
        server
            .attach_outbound(&sink_path, std::time::Duration::from_secs(5))
            .await
            .expect("attach to the sink");
        let mut delivered = sink.accept().await.expect("the server connects to the sink");

        let tx = server.event_sender();
        let shutdown = server.shutdown_token();
        let tracker = server.client_tracker();
        let run = tokio::spawn(server.run());
        let call = |model: &[u8]| {
            ExpectedEventRequest::LlmApiCall(LlmApiCallData {
                session_id: b"sandboxed".to_vec(),
                model: model.to_vec(),
                ..Default::default()
            })
        };
        tx.send(call(b"first")).expect("a subscriber is attached");
        tx.send(call(b"last")).expect("a subscriber is attached");
        shutdown.cancel();
        tracker.close();
        tokio::time::timeout(std::time::Duration::from_secs(5), tracker.wait())
            .await
            .expect("the sink handler drains and ends");
        let _ = run.await;

        let mut received = Vec::new();
        loop {
            let mut len = [0u8; 4];
            match delivered.read_exact(&mut len).await {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
                Err(e) => panic!("read the sink: {e}"),
            }
            let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
            delivered.read_exact(&mut body).await.expect("read a frame");
            received.push(ExpectedEventRequest::from_ssz_bytes(&body).expect("decode a frame"));
        }
        assert_eq!(received, vec![call(b"first"), call(b"last")]);
    }

    /// A sink-only server binds nothing, delivers to the sink it attached to,
    /// and its `run` ends on shutdown like a bound server's (LRC-AREQ6:
    /// the capture the macOS default sandbox runs only connects out).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_sink_only_server_binds_nothing_and_delivers_to_its_sink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sink_path = dir.path().join("sink.sock");
        let mut sink = ah_ipc::IpcListener::bind(&sink_path).expect("bind the sink");
        let server = NotificationSocketServer::sink_only();
        assert!(!server.has_listener());
        server
            .attach_outbound(&sink_path, std::time::Duration::from_secs(5))
            .await
            .expect("attach to the sink");
        let mut delivered = sink.accept().await.expect("the server connects to the sink");
        let tx = server.event_sender();
        let shutdown = server.shutdown_token();
        let tracker = server.client_tracker();
        let run = tokio::spawn(server.run());
        let call = ExpectedEventRequest::LlmApiCall(LlmApiCallData {
            session_id: b"seatbelt".to_vec(),
            model: b"only".to_vec(),
            ..Default::default()
        });
        tx.send(call.clone()).expect("the sink is subscribed");
        shutdown.cancel();
        tracker.close();
        tokio::time::timeout(std::time::Duration::from_secs(5), tracker.wait())
            .await
            .expect("the sink handler drains and ends");
        tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("run ends on shutdown")
            .expect("run task")
            .expect("run result");
        let mut len = [0u8; 4];
        delivered.read_exact(&mut len).await.expect("a frame");
        let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
        delivered.read_exact(&mut body).await.expect("its body");
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&body).expect("decode"),
            call
        );
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from("sink.sock")],
            "nothing bound"
        );
    }

    /// Attaching to a sink nobody bound fails once the budget is spent, so the
    /// launch can fail open instead of waiting forever.
    #[cfg(unix)]
    #[tokio::test]
    async fn attaching_to_an_absent_sink_fails_within_the_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let server = NotificationSocketServer::bind(&dir.path().join("events.sock"))
            .await
            .expect("bind the server");
        let started = std::time::Instant::now();
        let result = server
            .attach_outbound(
                &dir.path().join("absent.sock"),
                std::time::Duration::from_millis(200),
            )
            .await;
        assert!(result.is_err(), "no listener, no attachment");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(server.event_sender().receiver_count(), 0);
    }

    /// Test send_expected_event helper function.
    #[test]
    fn test_send_expected_event_no_subscribers() {
        let (tx, _) = broadcast::channel::<ExpectedEventRequest>(16);

        // Drop the receiver so there are no subscribers
        let test_event = ExpectedEventData {
            session_id: b"test".to_vec(),
            event_index: 0,
            tool_name: b"test".to_vec(),
            tool_use_id: b"id".to_vec(),
            signature_type: 0,
            signature_value: b"val".to_vec(),
            may_modify_fs: false,
            source_format: 0,
            received_at_ns: 0,
        };

        // Should succeed even with no subscribers
        let result = send_expected_event(&tx, test_event);
        assert!(result.is_ok());
    }

    /// SSZ round trip of `ExpectedEventRequest::ProxySilence`, pinned to
    /// union selector 9: both enums append it after `LlmTraffic`, and the
    /// mirror test on the other side pins the same selector, so a silence
    /// incident decodes in the recorder as itself.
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

    /// SSZ round trip of `ExpectedEventRequest::LlmTraffic`, pinned to union
    /// selector 8: both enums append it after `RateLimitAbsorbed`, and the
    /// mirror test on the other side pins the same selector, so a traffic
    /// chunk decodes in the recorder as itself.
    #[test]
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

    /// SSZ round trip of `ExpectedEventRequest::OverloadHold`, pinned to
    /// union selector 14: both enums append it after `RateLimitAbsorbedReason`
    /// (selector 13), and ah-core's mirror test pins the same selector, so a
    /// hand-off notice decodes in the recorder as itself.
    #[test]
    fn test_expected_event_request_overload_hold_roundtrip() {
        let data = OverloadHoldData {
            session_id: b"sess-hold".to_vec(),
            sequence_id: b"seq-1".to_vec(),
            phase: overload_hold_phases::HANDED_OFF,
            outcome: 0,
            transport: overload_hold_transports::MITM_WEBSOCKET,
            attempts: 10,
            waited_ms: 181_000,
            retry_after_secs: 30,
            handoffs: 2,
            sequence_started_at_ns: 1_706_300_000_000_000_000,
            sent_at_ns: 1_706_300_362_500_000_000,
        };
        assert_eq!(data.held_ms(), 362_500);
        let request = ExpectedEventRequest::OverloadHold(data.clone());
        let encoded = request.as_ssz_bytes();
        assert_eq!(encoded[0], 14, "union selector of OverloadHold");
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode");
        assert_eq!(decoded, ExpectedEventRequest::OverloadHold(data));
    }

    /// The probe frames encode to the bytes ah-core's
    /// `test_overload_probe_frames_roundtrip` pins: the answer at union
    /// selector 15 (after `OverloadHold`), the request at selector 3 (after
    /// `TurnContext`), with the same field layout, so each decodes on the
    /// other side as itself.
    #[test]
    fn test_overload_probe_frames_roundtrip() {
        let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let result = ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
            sequence_id: b"seq-1".to_vec(),
            probe_id: 7,
            outcome: overload_probe_outcomes::OVERLOADED,
            status: 503,
            detail: b"busy".to_vec(),
        });
        let encoded = result.as_ssz_bytes();
        assert_eq!(encoded[0], 15, "union selector of OverloadProbeResult");
        assert_eq!(
            hex(&encoded),
            "0f13000000070000000000000001f701180000007365712d3162757379"
        );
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
        assert_eq!(hex(&encoded), "030c00000007000000000000007365712d31");
        assert_eq!(
            <ExpectedEventResponse as ssz::Decode>::from_ssz_bytes(&encoded).expect("decode"),
            probe
        );
    }

    /// `OverloadTurnStarted` encodes to the bytes ah-core's
    /// `test_overload_turn_started_frame_roundtrip` pins: union selector 4
    /// (after `OverloadProbe`), so it decodes on either side as itself.
    #[test]
    fn test_overload_turn_started_frame_roundtrip() {
        let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let started = ExpectedEventResponse::OverloadTurnStarted(OverloadTurnStartedData {
            sequence_id: b"seq-1".to_vec(),
        });
        let encoded = started.as_ssz_bytes();
        assert_eq!(encoded[0], 4, "union selector of OverloadTurnStarted");
        assert_eq!(hex(&encoded), "04040000007365712d31");
        assert_eq!(
            <ExpectedEventResponse as ssz::Decode>::from_ssz_bytes(&encoded).expect("decode"),
            started
        );
    }

    /// Write one length-prefixed client frame.
    async fn write_client_frame(stream: &mut ah_ipc::BoxedIpcStream, bytes: &[u8]) {
        stream.write_all(&(bytes.len() as u32).to_le_bytes()).await.expect("write");
        stream.write_all(bytes).await.expect("write");
        stream.flush().await.expect("flush");
    }

    /// Read one length-prefixed notification, within 5 s.
    async fn read_notification(stream: &mut ah_ipc::BoxedIpcStream) -> ExpectedEventRequest {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut len = [0u8; 4];
            stream.read_exact(&mut len).await.expect("a frame length");
            let mut body = vec![0u8; u32::from_le_bytes(len) as usize];
            stream.read_exact(&mut body).await.expect("a frame");
            ExpectedEventRequest::from_ssz_bytes(&body).expect("decode")
        })
        .await
        .expect("a notification within 5 s")
    }

    /// A client frame this build cannot decode (here an unknown union
    /// selector, as a probe is to a proxy that predates it) stops the
    /// reading of that client's frames and nothing else: the connection
    /// stays open and its notifications go on. This is the reader older
    /// proxies ship, so a recorder's probe reaches an older proxy without
    /// harm, and goes unanswered.
    #[tokio::test]
    async fn an_undecodable_client_frame_keeps_the_connection() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("unknown.sock");
        let server = NotificationSocketServer::bind(&socket_path).await.expect("bind");
        let event_tx = server.event_sender();
        let run = tokio::spawn(server.run());
        let mut client = ah_ipc::connect(&socket_path).await.expect("connect");
        write_client_frame(&mut client, &[0x2a, 1, 2, 3]).await;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while event_tx.receiver_count() == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let notice = ExpectedEventRequest::SessionEnd(b"still here".to_vec());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        event_tx.send(notice.clone()).expect("a subscriber");
        assert_eq!(read_notification(&mut client).await, notice);
        run.abort();
    }

    /// A probe is answered on the connection that sent it and on no other:
    /// a second recorder connected to the same socket never sees the answer,
    /// and a server that holds no sequences answers `no_sequence`.
    #[tokio::test]
    async fn a_probe_is_answered_to_the_asking_connection_only() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("probe.sock");
        let mut server = NotificationSocketServer::bind(&socket_path).await.expect("bind");
        server.set_overload_prober(crate::overload_probe::OverloadProber::new(
            crate::overload_sequence::OverloadHoldSequences::default(),
        ));
        let event_tx = server.event_sender();
        let run = tokio::spawn(server.run());
        let mut asking = ah_ipc::connect(&socket_path).await.expect("connect");
        let mut other = ah_ipc::connect(&socket_path).await.expect("connect");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while event_tx.receiver_count() < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let probe = ExpectedEventResponse::OverloadProbe(OverloadProbeData {
            sequence_id: b"seq-x".to_vec(),
            probe_id: 5,
        });
        write_client_frame(&mut asking, &probe.as_ssz_bytes()).await;
        assert_eq!(
            read_notification(&mut asking).await,
            ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
                sequence_id: b"seq-x".to_vec(),
                probe_id: 5,
                outcome: overload_probe_outcomes::NO_SEQUENCE,
                status: 0,
                detail: Vec::new(),
            })
        );
        // The other connection's next frame is the next broadcast, not the
        // answer.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let notice = ExpectedEventRequest::SessionEnd(b"broadcast".to_vec());
        event_tx.send(notice.clone()).expect("subscribers");
        assert_eq!(read_notification(&mut other).await, notice);
        assert_eq!(read_notification(&mut asking).await, notice);
        run.abort();
    }

    /// D6b: a recorder's `OverloadTurnStarted` restarts the turn hold of
    /// the proxy's open sequence it names. The client frames of a connection
    /// are read in order, so once the probe sent after it is answered, the
    /// new turn has been applied.
    #[tokio::test]
    async fn a_new_turn_frame_restarts_the_sequences_turn_hold() {
        use crate::overload_sequence::{Delivered, HandOff, OverloadHoldSequences};
        let sequences = OverloadHoldSequences::default();
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let notice = sequences
            .delivered(
                "s",
                &[],
                overload_hold_transports::MITM_HTTP,
                Delivered::HandOff(HandOff {
                    attempts: 1,
                    waited: std::time::Duration::from_millis(50),
                    retry_after_secs: 1,
                    hold_started_at: Some(t0),
                }),
                t0 + std::time::Duration::from_secs(1),
            )
            .expect("a hand-off");
        assert_eq!(sequences.held_since("s", &[]), Some(t0));
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let socket_path = temp_dir.path().join("turn.sock");
        let mut server = NotificationSocketServer::bind(&socket_path).await.expect("bind");
        server.set_overload_prober(crate::overload_probe::OverloadProber::new(
            sequences.clone(),
        ));
        let event_tx = server.event_sender();
        let run = tokio::spawn(server.run());
        let mut recorder = ah_ipc::connect(&socket_path).await.expect("connect");
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while event_tx.receiver_count() == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let started = ExpectedEventResponse::OverloadTurnStarted(OverloadTurnStartedData {
            sequence_id: notice.sequence_id.clone(),
        });
        write_client_frame(&mut recorder, &started.as_ssz_bytes()).await;
        let probe = ExpectedEventResponse::OverloadProbe(OverloadProbeData {
            sequence_id: notice.sequence_id.clone(),
            probe_id: 1,
        });
        write_client_frame(&mut recorder, &probe.as_ssz_bytes()).await;
        assert!(matches!(
            read_notification(&mut recorder).await,
            ExpectedEventRequest::OverloadProbeResult(_)
        ));
        assert_eq!(
            sequences.held_since("s", &[]),
            None,
            "the new turn's hold starts at its own first overload"
        );
        run.abort();
    }

    /// SSZ round trip of `ExpectedEventRequest::RateLimitAbsorbed`, pinned to
    /// union selector 7: the recorder-side enum in ah-core appends the same variant last,
    /// and ah-core's mirror test pins the same selector, so an absorbed-overload
    /// notification decodes on the recorder side as itself rather than as another variant.
    #[test]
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

    /// Test SSZ roundtrip for ShieldingEventData across all three kinds, and
    /// that no kind carries a raw secret value (only the neutral placeholder
    /// name and non-sensitive reason are present).
    #[test]
    fn test_shielding_event_data_ssz_roundtrip() {
        let cases = [
            ShieldingEventData {
                session_id: b"api.test.local".to_vec(),
                kind: shielding_event_kinds::SHIELDED,
                secret_name: b"[AH_TKN_abcdef012345]".to_vec(),
                occurrences: 3,
                direction: shielding_directions::REQUEST,
                reason: Vec::new(),
                received_at_ns: 1_706_300_000_000_000_000,
            },
            ShieldingEventData {
                session_id: b"api.test.local".to_vec(),
                kind: shielding_event_kinds::LEAK_BLOCKED,
                secret_name: b"[AH_TKN_abcdef012345]".to_vec(),
                occurrences: 0,
                direction: shielding_directions::NONE,
                reason: b"unscannable body blocked in strict mode".to_vec(),
                received_at_ns: 1_706_300_000_000_000_001,
            },
            ShieldingEventData {
                session_id: b"api.test.local".to_vec(),
                kind: shielding_event_kinds::DEGRADED,
                secret_name: Vec::new(),
                occurrences: 0,
                direction: shielding_directions::NONE,
                reason: b"on mode forwarded an unscannable body".to_vec(),
                received_at_ns: 1_706_300_000_000_000_002,
            },
        ];

        for original in cases {
            let request = ExpectedEventRequest::Shielding(original.clone());
            let encoded = request.as_ssz_bytes();
            let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
                .expect("Failed to decode ExpectedEventRequest::Shielding");
            assert_eq!(decoded, request);
            match decoded {
                ExpectedEventRequest::Shielding(data) => {
                    assert_eq!(data, original);
                    assert_eq!(data.session_id_str().unwrap(), "api.test.local");
                    // The raw secret value must never appear in the wire form.
                    let serialized = data.as_ssz_bytes();
                    assert!(!serialized.windows(b"supersecret".len()).any(|w| w == b"supersecret"));
                }
                _ => panic!("Expected Shielding variant"),
            }
        }
    }

    /// Test SSZ roundtrip for SubAgentBoundaryData.
    #[test]
    fn test_sub_agent_boundary_data_ssz_roundtrip() {
        let boundary = SubAgentBoundaryData {
            session_id: b"test-session-789".to_vec(),
            is_start: true,
            sub_agent_id: b"sub-agent-1".to_vec(),
            description: b"You are a code review assistant.".to_vec(),
            received_at_ns: 1_706_300_000_000_000_000,
        };

        // Encode
        let encoded = boundary.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = SubAgentBoundaryData::from_ssz_bytes(&encoded)
            .expect("Failed to decode SubAgentBoundaryData");

        assert_eq!(decoded, boundary);
        assert_eq!(decoded.session_id_str().unwrap(), "test-session-789");
        assert!(decoded.is_start);
        assert_eq!(decoded.sub_agent_id_str().unwrap(), "sub-agent-1");
        assert_eq!(
            decoded.description_str().unwrap(),
            "You are a code review assistant."
        );
    }

    /// Test SSZ roundtrip for SubAgentBoundaryData (end boundary).
    #[test]
    fn test_sub_agent_boundary_data_end_ssz_roundtrip() {
        let boundary = SubAgentBoundaryData {
            session_id: b"session-abc".to_vec(),
            is_start: false,
            sub_agent_id: b"sub-agent-3".to_vec(),
            description: Vec::new(),
            received_at_ns: 1_706_400_000_000_000_000,
        };

        let encoded = boundary.as_ssz_bytes();
        let decoded = SubAgentBoundaryData::from_ssz_bytes(&encoded)
            .expect("Failed to decode SubAgentBoundaryData");

        assert_eq!(decoded, boundary);
        assert!(!decoded.is_start);
        assert_eq!(decoded.description_str().unwrap(), "");
    }

    /// Test SSZ roundtrip for ExpectedEventRequest::SubAgentBoundary variant.
    #[test]
    fn test_expected_event_request_sub_agent_boundary_roundtrip() {
        let boundary = SubAgentBoundaryData {
            session_id: b"session-xyz".to_vec(),
            is_start: true,
            sub_agent_id: b"sub-agent-2".to_vec(),
            description: b"Analyze test failures".to_vec(),
            received_at_ns: 1_706_500_000_000_000_000,
        };

        let request = ExpectedEventRequest::SubAgentBoundary(boundary.clone());

        // Encode
        let encoded = request.as_ssz_bytes();
        assert!(!encoded.is_empty());

        // Decode
        let decoded = ExpectedEventRequest::from_ssz_bytes(&encoded)
            .expect("Failed to decode ExpectedEventRequest::SubAgentBoundary");

        assert_eq!(decoded, request);

        // Verify variant contents
        match decoded {
            ExpectedEventRequest::SubAgentBoundary(data) => {
                assert!(data.is_start);
                assert_eq!(data.sub_agent_id_str().unwrap(), "sub-agent-2");
                assert_eq!(data.description_str().unwrap(), "Analyze test failures");
            }
            _ => panic!("Expected SubAgentBoundary variant"),
        }
    }
}

/// The first-usage time crosses the socket only to a reader that declared it
/// reads it (`specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate"): the
/// recorder resolves `llm-api-proxy` apart from itself, so either may be the
/// older build, and a reader that predates the timing frame ends its
/// connection on it.
///
/// No mocks: a real server on a real socket, read the way a recorder reads
/// it.
#[cfg(test)]
mod usage_timing_tests {
    use super::*;
    use ssz::Decode;
    use tokio::io::AsyncReadExt;

    /// The bytes of the call of [`call`] as the base build 21210bc43 encodes
    /// it: the layout every shipped proxy and recorder agree on
    /// (`ah_core::expected_events_client`'s `SHIPPED_CALL_HEX` is the same).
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

    /// The frames a client of a server whose declaration lists `readers`
    /// (`{socket}` standing for the server's own socket) receives for one
    /// call whose usage streamed at 1 s.
    async fn frames_received(readers: Option<&[&str]>) -> Vec<Vec<u8>> {
        frames_received_with(
            |server, socket| server.set_usage_timing_readers(declaration(readers, socket)),
            vec![ExpectedEventRequest::LlmApiCall(call(1_000_000_000))],
        )
        .await
    }

    /// `readers` as a declaration's path list, `{socket}` standing for
    /// `socket`.
    fn declaration(readers: Option<&[&str]>, socket: &Path) -> Option<std::ffi::OsString> {
        readers.map(|readers| {
            std::env::join_paths(readers.iter().map(|reader| {
                std::path::PathBuf::from(reader.replace("{socket}", &socket.to_string_lossy()))
            }))
            .expect("a path list")
        })
    }

    /// The frames a client receives for `sent`, then the session's end, from
    /// a server `configure` set up.
    async fn frames_received_with(
        configure: impl FnOnce(&mut NotificationSocketServer, &Path),
        sent: Vec<ExpectedEventRequest>,
    ) -> Vec<Vec<u8>> {
        let dir = tempfile::tempdir().expect("temp dir");
        let socket = dir.path().join("notify.sock");
        let mut server = NotificationSocketServer::bind(&socket).await.expect("bind");
        configure(&mut server, &socket);
        let events = server.event_sender();
        let server = tokio::spawn(server.run());
        let mut client = ah_ipc::connect(&socket).await.expect("connect");
        // The connection's writer subscribes once the server accepted it.
        while events.receiver_count() == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        for request in sent {
            events.send(request).expect("send");
        }
        events.send(ExpectedEventRequest::SessionEnd(b"end".to_vec())).expect("send");
        let mut frames = Vec::new();
        loop {
            let mut len = [0u8; 4];
            client.read_exact(&mut len).await.expect("length");
            let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
            client.read_exact(&mut frame).await.expect("frame");
            let end = matches!(
                ExpectedEventRequest::from_ssz_bytes(&frame),
                Ok(ExpectedEventRequest::SessionEnd(_))
            );
            frames.push(frame);
            if end {
                break;
            }
        }
        server.abort();
        frames
    }

    /// An older recorder (it declares nothing, or an enclosing recorder's
    /// declaration names another endpoint) receives the call alone, in the
    /// shipped bytes, whatever the time.
    #[tokio::test]
    async fn a_reader_that_did_not_declare_it_gets_the_shipped_call_alone() {
        for readers in [None, Some(&["/elsewhere/notify.sock"][..])] {
            let frames = frames_received(readers).await;
            assert_eq!(frames.len(), 2, "{readers:?}: the call and the end");
            assert_eq!(hex(&frames[0]), SHIPPED_CALL_HEX, "{readers:?}");
        }
    }

    /// A recorder that declared this socket gets the time first, then the
    /// same shipped call.
    #[tokio::test]
    async fn a_reader_that_declared_it_gets_the_time_before_the_call() {
        let frames = frames_received(Some(&["/elsewhere/notify.sock", "{socket}"])).await;
        assert_eq!(frames.len(), 3, "the time, the call and the end");
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&frames[0]).expect("decode"),
            ExpectedEventRequest::LlmUsageTiming(LlmUsageTimingData {
                request_id: b"req_7".to_vec(),
                first_usage_at_ns: 1_000_000_000,
            })
        );
        assert_eq!(hex(&frames[1]), SHIPPED_CALL_HEX);
    }

    /// A reader that declared it reads usage timing, and nothing else.
    const TIMING: ReaderFrames = ReaderFrames {
        usage_timing: true,
        overload_hold: false,
        hold_reason: false,
        login_rejected: false,
    };

    /// HD-AREQ6: an overload notice reaches only a reader that declared it
    /// reads one on this endpoint. Any other reader (an older recorder,
    /// which ends its connection on a frame it cannot decode, or one whose
    /// declaration names another endpoint) is sent nothing for it and keeps
    /// the frames after it.
    #[tokio::test]
    async fn an_overload_notice_reaches_only_a_reader_that_declared_it() {
        let notice = OverloadHoldData {
            session_id: b"ah-session-1".to_vec(),
            sequence_id: b"seq-1".to_vec(),
            handoffs: 1,
            ..OverloadHoldData::default()
        };
        let sent = || {
            vec![
                ExpectedEventRequest::OverloadHold(notice.clone()),
                ExpectedEventRequest::LlmApiCall(call(0)),
            ]
        };
        for readers in [None, Some(&["/elsewhere/notify.sock"][..])] {
            let frames = frames_received_with(
                |server, socket| {
                    // Usage timing declared here does not declare the notice.
                    server.set_usage_timing_readers(declaration(Some(&["{socket}"]), socket));
                    server.set_overload_hold_readers(declaration(readers, socket));
                },
                sent(),
            )
            .await;
            assert_eq!(frames.len(), 2, "{readers:?}: the call and the end");
            assert_eq!(hex(&frames[0]), SHIPPED_CALL_HEX, "{readers:?}");
        }
        let frames = frames_received_with(
            |server, socket| {
                server.set_overload_hold_readers(declaration(
                    Some(&["/elsewhere/notify.sock", "{socket}"]),
                    socket,
                ));
            },
            sent(),
        )
        .await;
        assert_eq!(frames.len(), 3, "the notice, the call and the end");
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&frames[0]).expect("decode"),
            ExpectedEventRequest::OverloadHold(notice)
        );
        assert_eq!(hex(&frames[1]), SHIPPED_CALL_HEX);
    }

    /// A call whose response streamed no usage, or that has no request id to
    /// match, sends no time.
    #[test]
    fn a_call_without_a_time_or_a_request_id_sends_none() {
        assert_eq!(
            frames_for(ExpectedEventRequest::LlmApiCall(call(0)), TIMING),
            vec![ExpectedEventRequest::LlmApiCall(call(0))]
        );
        let mut anonymous = call(5);
        std::sync::Arc::make_mut(&mut anonymous.usage_facts).request_id.clear();
        assert_eq!(
            frames_for(ExpectedEventRequest::LlmApiCall(anonymous.clone()), TIMING).len(),
            1
        );
    }

    /// A reader that declared it reads usage timing (and nothing newer).
    fn usage_timing_reader() -> ReaderFrames {
        ReaderFrames {
            usage_timing: true,
            overload_hold: false,
            hold_reason: false,
            login_rejected: false,
        }
    }

    /// Session-Analytics M7 D2: an absorbed episode whose reason is known
    /// reaches a reader that declared it reads the reason as the reason
    /// frame, then the episode in its shipped layout; every other reader gets
    /// the episode alone, and an episode of unknown reason sends no reason
    /// frame. The episode's bytes do not change with the reason, which is not
    /// part of its layout.
    #[test]
    fn a_reader_that_declared_it_gets_the_hold_reason_before_the_episode() {
        let episode = |reason| RateLimitAbsorbedData {
            session_id: b"sess".to_vec(),
            upstream_request_id: b"req-9".to_vec(),
            attempts: 6,
            cumulative_wait_ms: 3150,
            received_at_ns: 7,
            reason,
        };
        let overload = ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::OVERLOAD));
        let reads = ReaderFrames {
            usage_timing: true,
            overload_hold: false,
            hold_reason: true,
            login_rejected: false,
        };
        let frames = frames_for(overload.clone(), reads);
        assert_eq!(
            frames,
            vec![
                ExpectedEventRequest::RateLimitAbsorbedReason(RateLimitAbsorbedReasonData {
                    upstream_request_id: b"req-9".to_vec(),
                    reason: hold_reasons::OVERLOAD,
                }),
                overload.clone(),
            ]
        );
        // The reason frame is the union member right after `SpendSignal`.
        let spend = ExpectedEventRequest::SpendSignal(SpendSignalData::default()).as_ssz_bytes();
        assert_eq!(frames[0].as_ssz_bytes()[0], spend[0] + 1);
        // The episode keeps its shipped bytes: the reason is not in them.
        assert_eq!(
            frames[1].as_ssz_bytes(),
            ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::UNKNOWN)).as_ssz_bytes()
        );
        assert_eq!(
            frames_for(overload.clone(), usage_timing_reader()),
            vec![overload]
        );
        let unknown = ExpectedEventRequest::RateLimitAbsorbed(episode(hold_reasons::UNKNOWN));
        assert_eq!(frames_for(unknown.clone(), reads), vec![unknown]);
        assert_eq!(
            hold_reason_code(ah_rest_api_contract::ProxyHoldReason::RateLimit),
            hold_reasons::RATE_LIMIT
        );
        assert_eq!(
            hold_reason_code(ah_rest_api_contract::ProxyHoldReason::Overload),
            hold_reasons::OVERLOAD
        );
    }
}

#[cfg(test)]
mod login_rejected_tests {
    use super::*;
    use ssz::{Decode, Encode};

    /// NI-AREQ3: the provider refusing the agent's login is a `401` the
    /// provider sent, passed on to the agent. Not counted: a detour that
    /// succeeded (the agent sees its `200`), the proxy's own `401`/`407` and
    /// the switch coordinator's `401` (local answers), the organization
    /// refusal (on a `401` as on a `403`), and any other status.
    #[test]
    fn only_a_provider_401_passed_on_is_a_login_rejection() {
        let expired = br#"{"type":"error","error":{"type":"authentication_error","message":"OAuth token has expired."}}"#;
        assert!(passes_on_login_rejection(401, false, expired));
        assert!(
            passes_on_login_rejection(401, false, b""),
            "a body the proxy did not keep"
        );
        assert!(
            !passes_on_login_rejection(200, false, b"{}"),
            "a detour that succeeded"
        );
        assert!(
            !passes_on_login_rejection(401, true, expired),
            "the proxy's own or M1' 401"
        );
        assert!(
            !passes_on_login_rejection(407, true, b""),
            "the proxy's own 407"
        );
        assert!(!passes_on_login_rejection(407, false, b""));
        let refused = br#"{"type":"error","error":{"type":"permission_error","message":"Your organization has disabled Claude subscription access for Claude Code"}}"#;
        let phrase_refused = format!(
            r#"{{"type":"error","error":{{"type":"authentication_error","message":"{}"}}}}"#,
            ah_credentials::account_health::ORGANIZATION_REFUSAL_PHRASE
        );
        assert!(
            !passes_on_login_rejection(403, false, refused),
            "the 403 organization refusal"
        );
        assert!(
            !passes_on_login_rejection(401, false, phrase_refused.as_bytes()),
            "the organization refusal's 401 form"
        );
        assert!(!passes_on_login_rejection(429, false, b""));
        assert!(!passes_on_login_rejection(403, false, b"forbidden"));
    }

    /// The frame is appended after `OverloadProbeResult` (selector 16), and
    /// reaches only a reader that declared it reads it.
    #[test]
    fn a_login_rejection_is_appended_and_reaches_only_its_readers() {
        let data = LoginRejectedData {
            session_id: b"sess-1".to_vec(),
            upstream_request_id: b"req-1".to_vec(),
            provider_host: b"api.anthropic.com".to_vec(),
            received_at_ns: 1_796_751_856_213_000_000,
        };
        let request = ExpectedEventRequest::LoginRejected(data.clone());
        let encoded = request.as_ssz_bytes();
        let probe = ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData::default())
            .as_ssz_bytes();
        assert_eq!(
            encoded[0],
            probe[0] + 1,
            "union selector after OverloadProbeResult"
        );
        assert_eq!(encoded[0], 16);
        assert_eq!(
            ExpectedEventRequest::from_ssz_bytes(&encoded).expect("decode"),
            ExpectedEventRequest::LoginRejected(data)
        );
        let reader = ReaderFrames {
            login_rejected: true,
            ..ReaderFrames::default()
        };
        assert_eq!(frames_for(request.clone(), reader), vec![request.clone()]);
        assert!(frames_for(request, ReaderFrames::default()).is_empty());

        let endpoint = Path::new("/run/ah/notify.sock");
        let declarations = ReaderDeclarations {
            login_rejected: Some(std::ffi::OsString::from("/run/ah/notify.sock")),
            ..ReaderDeclarations::default()
        };
        assert!(declarations.of(endpoint).login_rejected);
        assert!(!ReaderDeclarations::default().of(endpoint).login_rejected);
    }
}
