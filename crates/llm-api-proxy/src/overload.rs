// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider overload absorption for OpenAI Responses traffic.
//!
//! Implements `specs/Halt-Discovery.md` § "Provider overload absorption"
//! (HD-AREQ1). Codex ends its turn with "Selected model is at capacity" on
//! either of two signals, and retries neither unless the provider supplied a
//! retry delay:
//!
//! - an HTTP `503` whose body names `server_is_overloaded`, and
//! - a `response.failed` event inside a `200` stream whose
//!   `response.error.code` is `server_is_overloaded`.
//!
//! (`codex-rs/codex-api/src/api_bridge.rs` and
//! `codex-rs/codex-api/src/sse/responses_error.rs` in the Codex sources.)
//!
//! This module holds the decisions both proxy paths share — the
//! request-rewriting path in [`crate::proxy`] and the TLS MITM path in
//! [`crate::mitm`] — so the two behave the same:
//!
//! - [`OverloadRetry`] is the exponential backoff, bounded by the
//!   [`OverloadPolicy`] budget, and the `Retry-After` handed to the agent when
//!   the budget runs out.
//! - [`StreamHoldBack`] withholds the start of a Responses stream until the
//!   first event carrying model output (or a byte budget), so an overload
//!   `response.failed` that arrives before any output can be retried
//!   transparently.
//! - [`OverloadFailedRewriter`] rewrites an overload `response.failed` that
//!   arrives after output was forwarded into a retryable server error whose
//!   `error.headers` carry a retry delay, so Codex's own turn loop re-sends
//!   the request ([`make_overload_event_retryable`]). [`FrameHoldBack`] does
//!   the same for the Responses-over-WebSocket transport, frame by frame.
//!
//! Only the overload signal is ever retried. Every other failure — the
//! non-transient classes the spec lists (`context_length_exceeded`, the
//! quota codes, `usage_not_included`, `usage_limit_reached`, the policy codes,
//! `invalid_request`) among them — is recognised by nothing here and passes
//! through unchanged.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The OpenAI error code of a provider capacity overload.
pub const SERVER_IS_OVERLOADED: &str = "server_is_overloaded";

/// Default cumulative wait one request may be held across overload retries.
/// The same five minutes as the request-rewriting path's existing overload
/// hold (`proxy::OVERLOAD_RETRY_BUDGET`): long enough for a typical capacity
/// episode, short of an agent's request timeout.
pub const DEFAULT_BUDGET_MS: u64 = 300_000;
/// Default first backoff; each further retry doubles it.
pub const DEFAULT_INITIAL_BACKOFF_MS: u64 = 1_000;
/// Default ceiling on a single backoff.
pub const DEFAULT_MAX_BACKOFF_MS: u64 = 30_000;
/// Default cap on retries within the budget (defense in depth against a
/// policy whose backoff is tiny).
pub const DEFAULT_MAX_ATTEMPTS: u32 = 10;
/// Default byte budget of the stream hold-back: past it, the held bytes are
/// released even if no output event arrived (a stream that only carries
/// lifecycle events this long is not stalled on an overload).
pub const DEFAULT_HOLD_BACK_BYTES: usize = 256 * 1024;
/// Default length of the agent's stream-idle timer: how long the agent waits
/// for the next event of a stream it is reading before it abandons the
/// request. Codex's `stream_idle_timeout_ms`, measured at 300 s on Codex
/// 0.154.0 and 0.167.1 (`specs/Halt-Discovery.md` § "The proxy gives up
/// before the agent does").
pub const DEFAULT_AGENT_STREAM_IDLE_MS: u64 = 300_000;
/// Default margin the overload hold keeps below the agent's stream-idle
/// timer. It covers what the proxy does not control: the provider's answer to
/// the last re-send (an overload answers within seconds) and the delivery of
/// the hand-off. The same 30 s the rate-limit wait-out keeps below a measured
/// client timeout (`rate_limit_wait::CLIENT_HOLD_SAFETY_MARGIN`).
pub const DEFAULT_AGENT_DEADLINE_MARGIN_MS: u64 = 30_000;
/// Default cap on the total overload hold of one agent turn, across the
/// agent's re-sends: none. A recorder that resumes a stopped session
/// declares the configured cap (`[anti_halting.overload_resume] max_hold`,
/// HD-AREQ7) through [`ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV`];
/// without such a recorder nothing would resume a turn the cap ended, so
/// the proxy holds as it did before the cap existed.
pub const DEFAULT_MAX_TURN_HOLD_MS: u64 = 0;

/// The cap on one turn's total overload hold that the recorder of the
/// session declared in `declared`, the value of
/// [`ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV`] (whole
/// milliseconds, positive). `None` when nothing was declared; a value that
/// does not read as a positive count of milliseconds is reported and
/// ignored, so the turn is held as it would be without a cap rather than
/// handed back at once.
pub fn declared_max_turn_hold_ms(declared: Option<&std::ffi::OsStr>) -> Option<u64> {
    let declared = declared?;
    match declared.to_str().map(str::trim).and_then(|text| text.parse::<u64>().ok()) {
        Some(ms) if ms > 0 => Some(ms),
        _ => {
            tracing::warn!(
                value = ?declared,
                "ignoring {}: not a positive count of milliseconds; no cap on a turn's overload \
                 hold",
                ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV
            );
            None
        }
    }
}

/// How the proxy absorbs provider overloads. One policy is shared by both
/// proxy paths; tests shrink the budget to exercise the hand-off quickly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverloadPolicy {
    /// Cumulative wait one request may spend in overload retries, ms.
    pub budget_ms: u64,
    /// The first backoff, ms; doubled on every further retry.
    pub initial_backoff_ms: u64,
    /// Ceiling on one backoff, ms.
    pub max_backoff_ms: u64,
    /// Ceiling on the number of retries.
    pub max_attempts: u32,
    /// Bytes of a Responses stream held back while waiting for output.
    pub hold_back_bytes: usize,
    /// The agent's stream-idle timer, ms: a hold during which the agent's
    /// timer runs (the Responses WebSocket after `response.create`) ends
    /// [`Self::agent_deadline_margin_ms`] before it, whatever the budget and
    /// the attempt cap allow. `0` means the agent runs no such timer.
    pub agent_stream_idle_ms: u64,
    /// How far before the agent's stream-idle timer such a hold ends, ms.
    pub agent_deadline_margin_ms: u64,
    /// The longest one agent turn may be held in total, ms: from the first
    /// overload of the turn's held sequence (`crate::overload_sequence`),
    /// across every request the agent re-sends, to the hand-off. Past it
    /// each overload of the turn is handed back at once, so the recorder's
    /// resume schedule takes over (HD-AREQ7). `0` means no cap.
    pub max_turn_hold_ms: u64,
}

impl Default for OverloadPolicy {
    fn default() -> Self {
        Self {
            budget_ms: DEFAULT_BUDGET_MS,
            initial_backoff_ms: DEFAULT_INITIAL_BACKOFF_MS,
            max_backoff_ms: DEFAULT_MAX_BACKOFF_MS,
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            hold_back_bytes: DEFAULT_HOLD_BACK_BYTES,
            agent_stream_idle_ms: DEFAULT_AGENT_STREAM_IDLE_MS,
            agent_deadline_margin_ms: DEFAULT_AGENT_DEADLINE_MARGIN_MS,
            max_turn_hold_ms: DEFAULT_MAX_TURN_HOLD_MS,
        }
    }
}

impl OverloadPolicy {
    /// The policy with the budget and first backoff a command line set,
    /// keeping the defaults for whatever it left out.
    pub fn with_overrides(budget_ms: Option<u64>, initial_backoff_ms: Option<u64>) -> Self {
        let mut policy = Self::default();
        if let Some(budget_ms) = budget_ms {
            policy.budget_ms = budget_ms;
        }
        if let Some(initial_backoff_ms) = initial_backoff_ms {
            policy.initial_backoff_ms = initial_backoff_ms.max(1);
        }
        policy
    }

    /// The policy with the agent's stream-idle timer and the deadline margin
    /// a command line set, keeping the current values for whatever it left
    /// out.
    pub fn with_agent_timer_overrides(
        mut self,
        agent_stream_idle_ms: Option<u64>,
        agent_deadline_margin_ms: Option<u64>,
    ) -> Self {
        if let Some(idle_ms) = agent_stream_idle_ms {
            self.agent_stream_idle_ms = idle_ms;
        }
        if let Some(margin_ms) = agent_deadline_margin_ms {
            self.agent_deadline_margin_ms = margin_ms;
        }
        self
    }

    /// The policy with the cap on one turn's total hold a command line (or
    /// the recorder's declaration) set, keeping the current value when it
    /// set none.
    pub fn with_max_turn_hold(mut self, max_turn_hold_ms: Option<u64>) -> Self {
        if let Some(max_turn_hold_ms) = max_turn_hold_ms {
            self.max_turn_hold_ms = max_turn_hold_ms;
        }
        self
    }

    /// The cap on one turn's total hold, or `None` when there is none.
    pub fn max_turn_hold(&self) -> Option<Duration> {
        (self.max_turn_hold_ms > 0).then(|| Duration::from_millis(self.max_turn_hold_ms))
    }

    /// How long after the agent's stream-idle timer started an overload hold
    /// must have ended: the timer minus the margin (zero when the margin is
    /// not smaller than the timer, so the first overload is handed over at
    /// once). `None` when the agent runs no stream-idle timer.
    pub fn agent_deadline(&self) -> Option<Duration> {
        (self.agent_stream_idle_ms > 0).then(|| {
            Duration::from_millis(
                self.agent_stream_idle_ms.saturating_sub(self.agent_deadline_margin_ms),
            )
        })
    }

    /// The policy for one connection of the session whose agent overload
    /// timing the launcher resolved from the agent capability record
    /// (`timing`, [`ah_domain_types::overload_timing`]), the connection's
    /// `User-Agent` being `user_agent`: the agent's stream-idle timer is the
    /// record's when the version that header names is inside the record's
    /// verified range. Otherwise — no record for the session, no version in
    /// the header, or one the record did not measure — the policy is kept
    /// as configured (`--overload-agent-stream-idle-ms`, Codex's measured
    /// 300 s by default): the conservative deadline, said in the log when a
    /// record was there and did not apply (`specs/Halt-Discovery.md` →
    /// "The deadline").
    pub fn for_agent(
        self,
        timing: Option<&ah_domain_types::overload_timing::AgentOverloadTimingSpec>,
        user_agent: Option<&str>,
    ) -> Self {
        let Some(timing) = timing else {
            return self;
        };
        match timing.stream_idle_ms_for(user_agent) {
            Ok(stream_idle_ms) => Self {
                agent_stream_idle_ms: stream_idle_ms,
                ..self
            },
            Err(reason) => {
                tracing::info!(
                    agent = %timing.agent,
                    verified_first = %timing.verified_first,
                    verified_last = %timing.verified_last,
                    %reason,
                    "the agent overload timing record does not apply to this connection; the \
                     overload hold keeps the configured deadline"
                );
                self
            }
        }
    }

    /// The backoff before retry number `attempt` (0-based).
    fn backoff(&self, attempt: u32) -> Duration {
        let factor = 1u64.checked_shl(attempt.min(32)).unwrap_or(u64::MAX);
        let ms = self.initial_backoff_ms.saturating_mul(factor).min(self.max_backoff_ms.max(1));
        Duration::from_millis(ms.max(1))
    }
}

/// The retry state of one request under an [`OverloadPolicy`].
#[derive(Debug, Clone)]
pub struct OverloadRetry {
    policy: OverloadPolicy,
    attempts: u32,
    waited: Duration,
    /// When the agent's stream-idle timer for this request started, on a
    /// transport where one runs during the hold (see [`Self::with_agent_timer`]).
    agent_timer_started: Option<Instant>,
    /// When the request's first overload arrived (its hold began), on the
    /// wall clock: the start of a held sequence if the request is handed
    /// back (`crate::overload_sequence`).
    hold_started_at: Option<std::time::SystemTime>,
    /// How long the agent turn this request belongs to had been held at an
    /// instant: `(at, held)`. Set from the turn's open held sequence
    /// ([`Self::in_turn_held_since`]), else at this request's first
    /// overload, held zero. [`OverloadPolicy::max_turn_hold`] counts the
    /// turn's hold from it.
    turn_held: Option<(Instant, Duration)>,
}

impl OverloadRetry {
    /// A request that has not retried yet, held where the agent runs no
    /// timer (an HTTP request before its response header: Codex waits for
    /// that without a timeout), so only the budget and the attempt cap bound
    /// the hold.
    pub fn new(policy: OverloadPolicy) -> Self {
        Self {
            policy,
            attempts: 0,
            waited: Duration::ZERO,
            agent_timer_started: None,
            hold_started_at: None,
            turn_held: None,
        }
    }

    /// The request belongs to an agent turn that has been held since
    /// `since` (the start of its open held sequence,
    /// `crate::overload_sequence::OverloadHoldSequences::held_since`), so
    /// the cap on the turn's total hold counts from then rather than from
    /// this request's first overload. `None` leaves it counting from the
    /// request's first overload: the turn's hold begins there.
    pub fn in_turn_held_since(mut self, since: Option<std::time::SystemTime>) -> Self {
        if let Some(since) = since {
            // A start in the future (a clock step) counts as held zero.
            let held = std::time::SystemTime::now().duration_since(since).unwrap_or_default();
            self.turn_held = Some((Instant::now(), held));
        }
        self
    }

    /// A request held while the agent's stream-idle timer runs, the timer
    /// having started at `started`: the Responses WebSocket, where Codex
    /// times the wait for the next event from the moment it sent
    /// `response.create`. Besides the budget and the attempt cap, the hold
    /// then ends by [`OverloadPolicy::agent_deadline`] after `started`
    /// (`specs/Halt-Discovery.md` § "The proxy gives up before the agent
    /// does").
    pub fn with_agent_timer(policy: OverloadPolicy, started: Instant) -> Self {
        Self {
            agent_timer_started: Some(started),
            ..Self::new(policy)
        }
    }

    /// The wait before the next retry, which is then counted, or `None` when
    /// another retry would exceed the attempt cap, the wall-clock budget or
    /// the agent's deadline: the overload must then be handed to the agent
    /// ([`Self::handoff_retry_after_secs`]).
    pub fn next_wait(&mut self) -> Option<Duration> {
        self.next_wait_at(Instant::now())
    }

    /// [`Self::next_wait`], decided at `now`.
    pub fn next_wait_at(&mut self, now: Instant) -> Option<Duration> {
        // Every overload of the request is decided here, the first one
        // included, so its arrival is when the hold began.
        self.hold_started_at.get_or_insert_with(std::time::SystemTime::now);
        // With no held sequence of its turn open, the turn's hold begins
        // with this, the request's first overload.
        self.turn_held.get_or_insert((now, Duration::ZERO));
        let wait = self.policy.backoff(self.attempts);
        let total = self.waited.saturating_add(wait);
        if self.attempts >= self.policy.max_attempts
            || total > Duration::from_millis(self.policy.budget_ms)
            || self.wait_crosses_agent_deadline(now, wait)
            || self.wait_crosses_turn_cap(now, wait)
        {
            return None;
        }
        self.attempts += 1;
        self.waited = total;
        Some(wait)
    }

    /// The instant by which the hold must have ended: the agent's timer start
    /// plus [`OverloadPolicy::agent_deadline`]. `None` where no agent timer
    /// runs. Besides refusing a backoff that would end past it
    /// ([`Self::next_wait_at`]), the caller bounds a re-sent request still
    /// awaiting the provider's answer by it, so a slow answer cannot carry
    /// the hold past the agent's timer.
    pub fn agent_deadline_at(&self) -> Option<Instant> {
        let deadline = self.policy.agent_deadline()?;
        // A deadline past what an `Instant` can represent is none.
        self.agent_timer_started.and_then(|started| started.checked_add(deadline))
    }

    /// Whether a wait of `wait` starting at `now` would end past the agent's
    /// deadline. The deadline counts the wall time since the agent's timer
    /// started, so the time spent waiting for the provider's answers counts
    /// as well as the backoff. Never, where no agent timer runs.
    fn wait_crosses_agent_deadline(&self, now: Instant, wait: Duration) -> bool {
        self.agent_deadline_at()
            .is_some_and(|deadline| now.checked_add(wait).is_none_or(|end| end > deadline))
    }

    /// Whether a wait of `wait` starting at `now` would carry the agent
    /// turn's total hold past [`OverloadPolicy::max_turn_hold`] (HD-AREQ7).
    /// The turn's hold counts wall time from its first overload, across the
    /// agent's re-sends, so the time spent waiting for the provider's
    /// answers counts as well as the backoff. Never, without a cap.
    fn wait_crosses_turn_cap(&self, now: Instant, wait: Duration) -> bool {
        let (Some(cap), Some((at, held))) = (self.policy.max_turn_hold(), self.turn_held) else {
            return false;
        };
        held.saturating_add(now.saturating_duration_since(at)).saturating_add(wait) > cap
    }

    /// The `Retry-After` (whole seconds, at least one) the proxy hands the
    /// agent with an overload it stops absorbing: the backoff it would have
    /// waited next. Codex's turn loop honours a server-supplied delay, so the
    /// agent's own bounded retries still apply before its turn ends.
    pub fn handoff_retry_after_secs(&self) -> u64 {
        self.policy.backoff(self.attempts).as_secs_f64().ceil().max(1.0) as u64
    }

    /// Charge `wait`, spent by another overload hold of the same request (the
    /// request-rewriting path's 429/529 capacity hold), to this request's
    /// budget, so one request has one overload budget however its overloads
    /// arrive (`specs/Halt-Discovery.md` § "Provider overload absorption":
    /// "within the existing overload-hold budget"). Returns `false`, charging
    /// nothing, when the wait would exceed the budget. It does not count as
    /// one of this tracker's retries: the attempt caps of the two holds stay
    /// their own.
    pub fn charge_hold(&mut self, wait: Duration) -> bool {
        self.hold_started_at.get_or_insert_with(std::time::SystemTime::now);
        let total = self.waited.saturating_add(wait);
        if total > Duration::from_millis(self.policy.budget_ms) {
            return false;
        }
        self.waited = total;
        true
    }

    /// Retries made so far.
    pub fn attempts(&self) -> u32 {
        self.attempts
    }

    /// Cumulative wait spent in retries so far.
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// When the request's hold began: the wall-clock time of its first
    /// overload (or of the first capacity hold charged to it). `None` before
    /// any.
    pub fn hold_started_at(&self) -> Option<std::time::SystemTime> {
        self.hold_started_at
    }
}

/// The error object's machine-readable code: `error.code`, else
/// `error.type`, of an OpenAI-style error document.
fn error_code(error: &serde_json::Value) -> Option<&str> {
    error
        .get("code")
        .and_then(serde_json::Value::as_str)
        .or_else(|| error.get("type").and_then(serde_json::Value::as_str))
}

/// What a held throttle answer was, for the absorbed episode it opens
/// (Session-Analytics M7 D2; `specs/Prevented-Halts-Metric.md` § "Leaf
/// counters and their names"): an **overload** for a capacity answer — a
/// `529` or `503`, a body that names an overload (Anthropic's
/// `overloaded_error`, the "Server is temporarily limiting requests"
/// capacity throttle: the markers `ah_credentials` classifies faults by), or
/// OpenAI's `server_is_overloaded` — and a **rate limit** for any other
/// answer: a `429` that names no overload.
pub fn hold_reason(status: u16, body: &str) -> ah_rest_api_contract::ProxyHoldReason {
    if matches!(status, 503 | 529)
        || ah_credentials::limit_reset::body_names_overload(body)
        || is_overload_error_response(status, body.as_bytes())
    {
        ah_rest_api_contract::ProxyHoldReason::Overload
    } else {
        ah_rest_api_contract::ProxyHoldReason::RateLimit
    }
}

/// Whether an HTTP error answer is the overload signal: status `503` with a
/// body naming `server_is_overloaded`, with or without `Retry-After`.
pub fn is_overload_error_response(status: u16, body: &[u8]) -> bool {
    status == 503
        && serde_json::from_slice::<serde_json::Value>(body)
            .ok()
            .as_ref()
            .and_then(|document| document.get("error"))
            .and_then(error_code)
            == Some(SERVER_IS_OVERLOADED)
}

/// How one Responses stream event bears on overload absorption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponsesEventKind {
    /// The event carries model output: a text, reasoning or refusal delta, a
    /// completed content part or output item, or a tool call. Once one has
    /// been forwarded, a retry is no longer transparent.
    Output,
    /// A `response.failed` whose error code is `server_is_overloaded`.
    OverloadFailed,
    /// The turn ended in any way other than an overload: `response.completed`,
    /// `[DONE]`, `response.incomplete`, any other `response.failed` or `error`.
    Terminal,
    /// Anything else (lifecycle events, item bookkeeping, comments).
    Other,
}

/// The JSON payload of one SSE event (its `data:` lines joined), or `None`
/// for an event without data or with non-JSON data.
fn event_data(event: &str) -> Option<String> {
    let mut data: Option<String> = None;
    for line in event.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("data:") {
            let rest = rest.strip_prefix(' ').unwrap_or(rest);
            match &mut data {
                Some(existing) => {
                    existing.push('\n');
                    existing.push_str(rest);
                }
                None => data = Some(rest.to_string()),
            }
        }
    }
    data
}

/// Item types of a Responses output item that are a tool call (output for
/// the hold-back's purposes), as opposed to a message or reasoning shell
/// whose content arrives in later delta events.
fn item_is_tool_call(item: &serde_json::Value) -> bool {
    item.get("type")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|kind| !matches!(kind, "message" | "reasoning"))
}

/// Classify one SSE event of an OpenAI Responses stream
/// (<https://platform.openai.com/docs/api-reference/responses-streaming>).
pub fn classify_responses_event(event: &str) -> ResponsesEventKind {
    let Some(data) = event_data(event) else {
        return ResponsesEventKind::Other;
    };
    if data.trim() == "[DONE]" {
        return ResponsesEventKind::Terminal;
    }
    let kind = match serde_json::from_str::<serde_json::Value>(&data) {
        Ok(value) => classify_responses_event_value(&value),
        Err(_) => return ResponsesEventKind::Other,
    };
    // `Value` keeps the last of duplicate top-level `"type"` members, while
    // the streaming rewriter decides on the first one it sees and Codex's
    // typed parse rejects the event outright. Such an event is no event of
    // any kind, so it is forwarded unchanged whatever its chunking. The
    // extra scan runs only when the classification would matter.
    if kind != ResponsesEventKind::Other && top_level_type(&data) == TopLevelType::Duplicate {
        return ResponsesEventKind::Other;
    }
    kind
}

/// Whether a wrapped Responses-over-WebSocket error event
/// (`{"type": "error", "status": 503, "error": {"code": …}}`, which Codex
/// maps to the HTTP status it names) is the overload signal.
fn is_wrapped_overload_error(value: &serde_json::Value) -> bool {
    let status = value
        .get("status")
        .or_else(|| value.get("status_code"))
        .and_then(serde_json::Value::as_u64);
    status == Some(503) && value.get("error").and_then(error_code) == Some(SERVER_IS_OVERLOADED)
}

/// Classify one Responses event (the JSON of an SSE event's data, or of a
/// Responses-over-WebSocket text frame).
pub fn classify_responses_event_value(value: &serde_json::Value) -> ResponsesEventKind {
    let kind = value.get("type").and_then(serde_json::Value::as_str).unwrap_or_default();
    match kind {
        "response.output_text.delta"
        | "response.output_text.done"
        | "response.content_part.done"
        | "response.refusal.delta"
        | "response.reasoning_text.delta"
        | "response.reasoning_summary_text.delta"
        | "response.function_call_arguments.delta"
        | "response.custom_tool_call_input.delta" => ResponsesEventKind::Output,
        // A finished item is output whatever its type: a message or
        // reasoning item completed without deltas still carries its text.
        "response.output_item.done" => ResponsesEventKind::Output,
        "response.output_item.added" => {
            if value.get("item").is_some_and(item_is_tool_call) {
                ResponsesEventKind::Output
            } else {
                ResponsesEventKind::Other
            }
        }
        "response.failed" => {
            let code = value
                .get("response")
                .and_then(|response| response.get("error"))
                .and_then(error_code);
            if code == Some(SERVER_IS_OVERLOADED) {
                ResponsesEventKind::OverloadFailed
            } else {
                ResponsesEventKind::Terminal
            }
        }
        "error" if is_wrapped_overload_error(value) => ResponsesEventKind::OverloadFailed,
        // Every other way a turn ends: nothing more will follow it, so a
        // hold-back must release here (a WebSocket turn has no end of
        // stream to release at).
        "response.completed" | "response.done" | "response.incomplete" | "error" => {
            ResponsesEventKind::Terminal
        }
        _ => ResponsesEventKind::Other,
    }
}

/// The error code a handed-over overload carries instead of
/// `server_is_overloaded`: OpenAI's generic server-error code, which Codex
/// treats as retryable at its turn level, unlike `server_is_overloaded`.
pub const RETRYABLE_HANDOFF_CODE: &str = "server_error";

/// Rewrite an error object of an overload into the failure the proxy hands
/// Codex when it cannot absorb the overload itself: a retryable server error
/// ([`RETRYABLE_HANDOFF_CODE`]) whose `headers` carry `retry-after: <secs>`
/// (a delay the provider already supplied is kept).
///
/// Measured on the real Codex CLI (`tests/codex_overload_absorption.rs`):
/// Codex `0.154.0` ends its turn on `server_is_overloaded` even when a retry
/// delay accompanies it, and `0.162.1` re-sends only when one does. Both
/// re-send a retryable server error, and `0.162.1` waits out its delay. The
/// provider's message is kept, so the agent still reports the capacity
/// problem while it retries.
fn make_overload_error_retryable(
    error: &mut serde_json::Map<String, serde_json::Value>,
    retry_after_secs: u64,
) {
    error.insert(
        "code".to_string(),
        serde_json::json!(RETRYABLE_HANDOFF_CODE),
    );
    if error.get("type").and_then(serde_json::Value::as_str) == Some(SERVER_IS_OVERLOADED) {
        error.insert(
            "type".to_string(),
            serde_json::json!(RETRYABLE_HANDOFF_CODE),
        );
    }
    let headers = error.entry("headers").or_insert_with(|| serde_json::json!({}));
    if let Some(headers) = headers.as_object_mut() {
        let has_delay = headers.keys().any(|name| name.eq_ignore_ascii_case("retry-after"));
        if !has_delay {
            headers.insert(
                "retry-after".to_string(),
                serde_json::json!(retry_after_secs.max(1).to_string()),
            );
        }
    }
}

/// Rewrite an overload event (a `response.failed`, or a wrapped WebSocket
/// `error`) into a retryable one carrying a retry delay (see
/// [`make_overload_error_retryable`]). Returns whether `value` was an
/// overload event; any other event is left untouched. Codex reads the delay
/// from `response.error.headers` or the wrapped `error.headers`
/// (`codex-rs/codex-api/src/sse/responses_error.rs`,
/// `codex-rs/codex-api/src/endpoint/responses_websocket.rs`).
pub fn make_overload_event_retryable(value: &mut serde_json::Value, retry_after_secs: u64) -> bool {
    if classify_responses_event_value(value) != ResponsesEventKind::OverloadFailed {
        return false;
    }
    let error = if value.get("type").and_then(serde_json::Value::as_str) == Some("error") {
        value.get_mut("error")
    } else {
        value.get_mut("response").and_then(|response| response.get_mut("error"))
    };
    let Some(error) = error.and_then(serde_json::Value::as_object_mut) else {
        return false;
    };
    make_overload_error_retryable(error, retry_after_secs);
    true
}

/// The body of an overload `503` (see [`is_overload_error_response`])
/// rewritten into the retryable hand-off (see
/// [`make_overload_error_retryable`]); `None` for any other body. The caller
/// sends it with a `Retry-After` header of the same delay.
pub fn retryable_overload_error_body(body: &[u8], retry_after_secs: u64) -> Option<Vec<u8>> {
    if !is_overload_error_response(503, body) {
        return None;
    }
    let mut document: serde_json::Value = serde_json::from_slice(body).ok()?;
    let error = document.get_mut("error")?.as_object_mut()?;
    make_overload_error_retryable(error, retry_after_secs);
    serde_json::to_vec(&document).ok()
}

/// The length of the first complete SSE event in `bytes` (through its blank
/// line separator), or `None` when no event is complete yet. Both the `\n\n`
/// and `\r\n\r\n` separators are recognised.
pub(crate) fn complete_event_len(bytes: &[u8]) -> Option<usize> {
    let lf = bytes.windows(2).position(|window| window == b"\n\n").map(|at| at + 2);
    let crlf = bytes.windows(4).position(|window| window == b"\r\n\r\n").map(|at| at + 4);
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// What the hold-back has decided about the stream so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldBackVerdict {
    /// Keep holding: no output, no overload, under the byte budget.
    Holding,
    /// Release the held bytes and forward the rest of the stream: output
    /// arrived, the stream ended, or the byte budget was reached.
    Release,
    /// An overload `response.failed` arrived before any output: nothing the
    /// agent could see has been sent, so the request may be retried.
    OverloadBeforeOutput,
}

/// Withholds the start of a Responses stream until the first event that
/// carries model output, or `byte_budget` bytes, whichever comes first.
#[derive(Debug)]
pub struct StreamHoldBack {
    held: Vec<u8>,
    scanned: usize,
    byte_budget: usize,
    verdict: HoldBackVerdict,
}

impl StreamHoldBack {
    /// A hold-back with nothing held.
    pub fn new(byte_budget: usize) -> Self {
        Self {
            held: Vec::new(),
            scanned: 0,
            byte_budget,
            verdict: HoldBackVerdict::Holding,
        }
    }

    /// Hold `chunk` and return the verdict. Once the verdict is no longer
    /// [`HoldBackVerdict::Holding`] it does not change, and further chunks
    /// are still appended (the caller normally stops pushing).
    pub fn push(&mut self, chunk: &[u8]) -> HoldBackVerdict {
        self.held.extend_from_slice(chunk);
        while self.verdict == HoldBackVerdict::Holding {
            let Some(len) = complete_event_len(&self.held[self.scanned..]) else {
                break;
            };
            let event = String::from_utf8_lossy(&self.held[self.scanned..self.scanned + len]);
            self.scanned += len;
            self.verdict = match classify_responses_event(&event) {
                ResponsesEventKind::Output | ResponsesEventKind::Terminal => {
                    HoldBackVerdict::Release
                }
                ResponsesEventKind::OverloadFailed => HoldBackVerdict::OverloadBeforeOutput,
                ResponsesEventKind::Other => HoldBackVerdict::Holding,
            };
        }
        if self.verdict == HoldBackVerdict::Holding && self.held.len() >= self.byte_budget {
            self.verdict = HoldBackVerdict::Release;
        }
        self.verdict
    }

    /// The verdict for a stream that ended: a stream that ended while still
    /// held is released whole.
    pub fn finish(&mut self) -> HoldBackVerdict {
        if self.verdict == HoldBackVerdict::Holding {
            // A last event without a trailing blank line still counts.
            if self.scanned < self.held.len() {
                let rest = String::from_utf8_lossy(&self.held[self.scanned..]).into_owned();
                self.scanned = self.held.len();
                if classify_responses_event(&rest) == ResponsesEventKind::OverloadFailed {
                    self.verdict = HoldBackVerdict::OverloadBeforeOutput;
                    return self.verdict;
                }
            }
            self.verdict = HoldBackVerdict::Release;
        }
        self.verdict
    }

    /// The bytes held so far.
    pub fn into_held(self) -> Vec<u8> {
        self.held
    }
}

/// Rewrite one SSE event if it is an overload `response.failed` into the
/// retryable hand-off ([`make_overload_event_retryable`]). Returns `None`
/// for every other event, which the caller forwards byte for byte.
pub fn rewrite_overload_failed_event(event: &str, retry_after_secs: u64) -> Option<String> {
    if classify_responses_event(event) != ResponsesEventKind::OverloadFailed {
        return None;
    }
    let mut value: serde_json::Value = serde_json::from_str(&event_data(event)?).ok()?;
    if !make_overload_event_retryable(&mut value, retry_after_secs) {
        return None;
    }
    let separator = if event.ends_with("\r\n\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut rewritten = String::new();
    for line in event.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("event:") || line.starts_with("id:") {
            rewritten.push_str(line);
            rewritten.push_str(separator);
        }
    }
    rewritten.push_str(&format!("data: {value}{separator}{separator}"));
    Some(rewritten)
}

/// Rewrites overload `response.failed` events in a stream that is being
/// forwarded (see [`rewrite_overload_failed_event`]); every other byte passes
/// through unchanged and without delay. Only an event that may still turn out
/// to be a failure is held until its separator arrives: one whose type is not
/// yet known. An event whose data names another top-level type streams
/// through as its bytes arrive, so a client that acts on a partial event
/// (Codex dispatches a tool once its call is announced) sees it when it
/// would have without the proxy.
#[derive(Debug)]
pub struct OverloadFailedRewriter {
    pending: Vec<u8>,
    /// The current event is known not to be a failure and is being passed
    /// through as it arrives; `pending` then holds only the tail needed to
    /// find its separator.
    streaming_current: bool,
    /// How much of `pending` (a held, incomplete event) is known to contain
    /// no separator, so each chunk is searched only where a separator can
    /// newly complete, not from the start of the held event again.
    separator_free: usize,
    /// The length `pending` had when [`partial_event_is_not_a_failure`] last
    /// examined it (0 for an event not examined yet); see
    /// [`Self::should_examine`].
    examined_len: usize,
    /// How many times a held partial event was examined (tests bound it).
    #[cfg(test)]
    examinations: usize,
    retry_after_secs: u64,
    rewritten: u32,
}

/// A held event at most this long is re-examined on every chunk; past it,
/// only each time it has doubled (see [`OverloadFailedRewriter::should_examine`]).
const EAGER_EXAMINE_BYTES: usize = 4096;

/// Whether the start of an SSE event already shows that it is neither a
/// `response.failed` nor an `error` event: the top-level `"type"` of its
/// data names another event, and its `event:` line (if any) does not name a
/// failure.
///
/// Only a positive answer lets the event stream through before its end, so
/// every doubt answers `false` and the event is held until it is complete,
/// where [`classify_responses_event`] parses it in full. The decision rests
/// on what that full parse, and Codex, act on: the data's top-level
/// `"type"` ([`top_level_type`]). A `"type"` nested in an output item, a
/// content part or an error object says nothing about the event, and the
/// `event:` line is not read by Codex at all, so trusting either would let
/// an overload failure slip through unrewritten (or hold a normal event
/// back). An `event:` line naming a failure still holds the event: it costs
/// only a delay.
fn partial_event_is_not_a_failure(partial: &[u8]) -> bool {
    let text = String::from_utf8_lossy(partial);
    let named = |kind: &str| !matches!(kind, "response.failed" | "error");
    if let Some((first_line, _)) = text.split_once('\n') {
        if let Some(name) = first_line.trim_end_matches('\r').strip_prefix("event:") {
            if !named(name.trim()) {
                return false;
            }
        }
    }
    let Some(data) = event_data(&text) else {
        return false;
    };
    // Cheap prefilter: parse only once a `"type"` key can be present at all
    // (an escaped spelling of the key is caught by the full parse instead).
    if !data.contains("\"type\"") {
        return false;
    }
    matches!(top_level_type(&data), TopLevelType::Kind(kind) if named(&kind))
}

/// What the members of a JSON object read so far say about its top-level
/// `"type"` (see [`top_level_type`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum TopLevelType {
    /// No top-level `"type"` member has been read in full (or the text is
    /// not the start of a JSON object).
    Unknown,
    /// Exactly one top-level `"type"` member, with this string value.
    Kind(String),
    /// Exactly one top-level `"type"` member, whose value is not a string.
    NotAString,
    /// More than one top-level `"type"` member. `serde_json::Value` keeps the
    /// last, while a typed parse such as Codex's `ResponsesStreamEvent`
    /// rejects the event (`duplicate field`), so such an event has no one
    /// type: the proxy treats it as none (see [`classify_responses_event`]).
    Duplicate,
}

/// The top-level `"type"` of a JSON object of which only a prefix may have
/// arrived yet, from the members read in full; see [`TopLevelType`]. A
/// complete object gives the final answer, a prefix the answer so far.
///
/// The text is parsed with `serde_json`, members other than `"type"` skipped
/// unread ([`serde::de::IgnoredAny`]), so nested objects, strings that
/// contain `"type"`, and escapes (also in the key itself) are all handled
/// as JSON defines them. Every member that has arrived is read, so a
/// duplicate `"type"` already in the prefix is seen. Never panics: any text
/// that is not (the start of) an object just ends the parse.
fn top_level_type(json: &str) -> TopLevelType {
    use serde::Deserializer as _;
    use serde::de::{Error as _, IgnoredAny, MapAccess, Visitor};

    /// Records the top-level `"type"` members in its slot; on a duplicate it
    /// aborts the parse with an error, the only way a `serde_json` map
    /// visit can end before the closing brace.
    struct FindType<'slot>(&'slot mut TopLevelType);

    impl<'de> Visitor<'de> for FindType<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                if key != "type" {
                    map.next_value::<IgnoredAny>()?;
                    continue;
                }
                if *self.0 != TopLevelType::Unknown {
                    *self.0 = TopLevelType::Duplicate;
                    return Err(A::Error::custom("duplicate top-level type"));
                }
                // A value cut off by the end of the prefix fails here and
                // leaves the slot `Unknown`.
                *self.0 = match map.next_value::<serde_json::Value>()? {
                    serde_json::Value::String(kind) => TopLevelType::Kind(kind),
                    _ => TopLevelType::NotAString,
                };
            }
            Ok(())
        }
    }

    let mut found = TopLevelType::Unknown;
    // A prefix always fails to parse (cut off, stopped at a duplicate, or
    // not an object); the slot holds the answer either way.
    let _ = serde_json::Deserializer::from_str(json).deserialize_map(FindType(&mut found));
    found
}

impl OverloadFailedRewriter {
    /// A rewriter that hands the agent `retry_after_secs`.
    pub fn new(retry_after_secs: u64) -> Self {
        Self {
            pending: Vec::new(),
            streaming_current: false,
            separator_free: 0,
            examined_len: 0,
            #[cfg(test)]
            examinations: 0,
            retry_after_secs: retry_after_secs.max(1),
            rewritten: 0,
        }
    }

    /// Feed `chunk`; returns the bytes to forward now.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(chunk.len());
        if self.streaming_current {
            // Forward the chunk, keeping only enough of the event's tail to
            // recognise a separator split across chunks.
            let mut joined = std::mem::take(&mut self.pending);
            let already_sent = joined.len();
            joined.extend_from_slice(chunk);
            match complete_event_len(&joined) {
                Some(len) => {
                    out.extend_from_slice(&joined[already_sent..len]);
                    self.streaming_current = false;
                    self.pending = joined[len..].to_vec();
                    self.separator_free = 0;
                    self.examined_len = 0;
                }
                None => {
                    out.extend_from_slice(&joined[already_sent..]);
                    let keep = joined.len().min(3);
                    self.pending = joined[joined.len() - keep..].to_vec();
                    return out;
                }
            }
        } else {
            self.pending.extend_from_slice(chunk);
        }
        // Forward every complete event. A separator can only newly complete
        // within its length (4 bytes at most) of what was already searched.
        let mut start = 0;
        let mut search_from = self.separator_free.saturating_sub(3);
        while let Some(len) = complete_event_len(&self.pending[search_from..]) {
            let end = search_from + len;
            let event = self.pending[start..end].to_vec();
            self.forward(event, &mut out);
            start = end;
            search_from = end;
            self.examined_len = 0;
        }
        if start > 0 {
            self.pending.drain(..start);
        }
        self.separator_free = self.pending.len();
        if !self.pending.is_empty()
            && self.should_examine()
            && partial_event_is_not_a_failure(&self.pending)
        {
            out.extend_from_slice(&self.pending);
            let keep = self.pending.len().min(3);
            self.pending = self.pending[self.pending.len() - keep..].to_vec();
            self.streaming_current = true;
            self.separator_free = 0;
            self.examined_len = 0;
        }
        out
    }

    /// Whether the held partial event should be examined again now, which
    /// records the examination.
    ///
    /// Examining parses the whole held event, so doing it on every chunk
    /// would cost quadratic time in the size of an event whose type stays
    /// unknown (a long data-only event whose top-level `"type"` comes last).
    /// A small event is examined on every chunk; a larger one each time it
    /// has doubled since its last examination, which keeps the total linear
    /// and delays streaming it by at most its own length. Holding is always
    /// safe: the event is classified in full once complete.
    fn should_examine(&mut self) -> bool {
        let len = self.pending.len();
        if len <= EAGER_EXAMINE_BYTES || len >= self.examined_len.saturating_mul(2) {
            self.examined_len = len;
            #[cfg(test)]
            {
                self.examinations += 1;
            }
            true
        } else {
            false
        }
    }

    /// Flush whatever partial event remains at the end of the stream.
    pub fn finish(&mut self) -> Vec<u8> {
        let rest = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        if !rest.is_empty() && !self.streaming_current {
            self.forward(rest, &mut out);
        }
        self.streaming_current = false;
        self.separator_free = 0;
        self.examined_len = 0;
        out
    }

    fn forward(&mut self, event: Vec<u8>, out: &mut Vec<u8>) {
        match std::str::from_utf8(&event)
            .ok()
            .and_then(|text| rewrite_overload_failed_event(text, self.retry_after_secs))
        {
            Some(rewritten) => {
                self.rewritten += 1;
                out.extend_from_slice(rewritten.as_bytes());
            }
            None => out.extend_from_slice(&event),
        }
    }

    /// How many overload failures were rewritten.
    pub fn rewritten(&self) -> u32 {
        self.rewritten
    }
}

/// What a [`FrameHoldBack`] does with one frame.
#[derive(Debug, PartialEq, Eq)]
pub enum FrameDecision<F> {
    /// Keep holding (the frame was held).
    Hold,
    /// Forward these frames, in order.
    Forward(Vec<F>),
    /// The frame is an overload failure before any output: nothing of this
    /// turn reached the agent. The caller retries ([`FrameHoldBack::discard`])
    /// or, out of budget, hands it over ([`FrameHoldBack::release`]).
    OverloadBeforeOutput(F),
}

/// The stream hold-back for a Responses-over-WebSocket turn, which arrives as
/// one event per text frame rather than as an SSE byte stream. Same rule as
/// [`StreamHoldBack`]: frames are held until the first one carrying model
/// output (or a terminal one), or `byte_budget` bytes.
#[derive(Debug)]
pub struct FrameHoldBack<F> {
    held: Vec<F>,
    held_bytes: usize,
    byte_budget: usize,
    holding: bool,
}

impl<F> FrameHoldBack<F> {
    /// A hold-back that is not holding (between turns).
    pub fn idle(byte_budget: usize) -> Self {
        Self {
            held: Vec::new(),
            held_bytes: 0,
            byte_budget,
            holding: false,
        }
    }

    /// Start holding a new turn (its `response.create` was just sent).
    pub fn start_turn(&mut self) {
        self.held.clear();
        self.held_bytes = 0;
        self.holding = true;
    }

    /// Whether frames are being held.
    pub fn is_holding(&self) -> bool {
        self.holding
    }

    /// Decide about one frame of `len` bytes whose event is `kind`.
    pub fn push(&mut self, frame: F, len: usize, kind: ResponsesEventKind) -> FrameDecision<F> {
        if !self.holding {
            return FrameDecision::Forward(vec![frame]);
        }
        match kind {
            ResponsesEventKind::OverloadFailed => FrameDecision::OverloadBeforeOutput(frame),
            ResponsesEventKind::Output | ResponsesEventKind::Terminal => {
                FrameDecision::Forward(self.release(frame))
            }
            ResponsesEventKind::Other => {
                self.held.push(frame);
                self.held_bytes = self.held_bytes.saturating_add(len);
                if self.held_bytes >= self.byte_budget {
                    self.holding = false;
                    FrameDecision::Forward(std::mem::take(&mut self.held))
                } else {
                    FrameDecision::Hold
                }
            }
        }
    }

    /// Stop holding: the held frames followed by `last`.
    pub fn release(&mut self, last: F) -> Vec<F> {
        self.holding = false;
        self.held_bytes = 0;
        let mut frames = std::mem::take(&mut self.held);
        frames.push(last);
        frames
    }

    /// Drop the held frames of an attempt that is being retried, and keep
    /// holding for the retry's answer.
    pub fn discard(&mut self) {
        self.held.clear();
        self.held_bytes = 0;
        self.holding = true;
    }
}

/// The outcome of inspecting a whole, buffered Responses stream (the
/// request-rewriting path buffers the provider's answer before relaying it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferedStreamVerdict {
    /// Retry: an overload failure came before any output.
    RetryBeforeOutput,
    /// Relay this stream (rewritten when it carried an overload failure, in
    /// which case `rewritten` is non-zero).
    Relay { sse: String, rewritten: u32 },
}

/// Apply the hold-back and the rewrite to a buffered Responses stream, so the
/// request-rewriting path makes the same decisions the MITM path makes while
/// streaming. `retry_allowed` is false once the retry budget is spent: a
/// pre-output overload is then relayed with a retry delay instead.
pub fn inspect_buffered_stream(
    sse: &str,
    hold_back_bytes: usize,
    retry_after_secs: u64,
    retry_allowed: bool,
) -> BufferedStreamVerdict {
    let mut hold_back = StreamHoldBack::new(hold_back_bytes);
    let mut verdict = hold_back.push(sse.as_bytes());
    if verdict == HoldBackVerdict::Holding {
        verdict = hold_back.finish();
    }
    if verdict == HoldBackVerdict::OverloadBeforeOutput && retry_allowed {
        return BufferedStreamVerdict::RetryBeforeOutput;
    }
    let mut rewriter = OverloadFailedRewriter::new(retry_after_secs);
    let mut out = rewriter.push(sse.as_bytes());
    out.extend(rewriter.finish());
    BufferedStreamVerdict::Relay {
        sse: String::from_utf8(out).unwrap_or_else(|_| sse.to_string()),
        rewritten: rewriter.rewritten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, extra: serde_json::Value) -> String {
        let mut value = serde_json::json!({"type": kind});
        if let (Some(target), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            for (key, field) in extra {
                target.insert(key.clone(), field.clone());
            }
        }
        format!("event: {kind}\ndata: {value}\n\n")
    }

    fn overload_failed() -> String {
        event(
            "response.failed",
            serde_json::json!({"response": {"id": "r", "status": "failed",
                "error": {"code": SERVER_IS_OVERLOADED, "message": "busy"}}}),
        )
    }

    fn created() -> String {
        event(
            "response.created",
            serde_json::json!({"response": {"id": "r"}}),
        )
    }

    fn text_delta() -> String {
        event(
            "response.output_text.delta",
            serde_json::json!({"delta": "hi"}),
        )
    }

    /// The 503 overload is recognised by its body, with or without
    /// `Retry-After`; other 503s and the non-transient classes are not.
    #[test]
    fn recognises_only_the_overload_error_response() {
        let overload = br#"{"error":{"code":"server_is_overloaded","message":"busy"}}"#;
        assert!(is_overload_error_response(503, overload));
        assert!(!is_overload_error_response(500, overload));
        assert!(!is_overload_error_response(
            503,
            br#"{"error":{"message":"down"}}"#
        ));
        for code in [
            "context_length_exceeded",
            "insufficient_quota",
            "credit_balance_exhausted",
            "organization_spend_limit_exceeded",
            "project_spend_limit_exceeded",
            "usage_not_included",
            "usage_limit_reached",
            "cyber_policy",
            "invalid_request",
        ] {
            let body = format!(r#"{{"error":{{"code":"{code}"}}}}"#);
            for status in [400, 403, 429, 503] {
                assert!(
                    !is_overload_error_response(status, body.as_bytes()),
                    "{status} {code}"
                );
            }
        }
    }

    /// Backoff doubles from the first wait, and the budget ends the retries
    /// with a hand-off delay equal to the wait that would have come next.
    #[test]
    fn retry_backs_off_exponentially_within_the_budget() {
        let policy = OverloadPolicy {
            budget_ms: 7_000,
            initial_backoff_ms: 1_000,
            ..OverloadPolicy::default()
        };
        let mut retry = OverloadRetry::new(policy);
        assert_eq!(retry.next_wait(), Some(Duration::from_secs(1)));
        assert_eq!(retry.next_wait(), Some(Duration::from_secs(2)));
        assert_eq!(retry.next_wait(), Some(Duration::from_secs(4)));
        assert_eq!(
            retry.next_wait(),
            None,
            "8s more would exceed the 7s budget"
        );
        assert_eq!(retry.attempts(), 3);
        assert_eq!(retry.waited(), Duration::from_secs(7));
        assert_eq!(retry.handoff_retry_after_secs(), 8);
    }

    /// The attempt cap ends retries even when the budget would allow more.
    #[test]
    fn retry_honours_the_attempt_cap() {
        let policy = OverloadPolicy {
            budget_ms: u64::MAX,
            initial_backoff_ms: 1,
            max_backoff_ms: 1,
            max_attempts: 2,
            ..OverloadPolicy::default()
        };
        let mut retry = OverloadRetry::new(policy);
        assert!(retry.next_wait().is_some());
        assert!(retry.next_wait().is_some());
        assert!(retry.next_wait().is_none());
        assert_eq!(
            retry.handoff_retry_after_secs(),
            1,
            "never hands off a zero delay"
        );
    }

    /// The agent deadline is the agent's stream-idle timer minus the margin:
    /// 270 s at the defaults (Codex's measured 300 s, 30 s margin), zero when
    /// the margin is not smaller than the timer, and none when the agent runs
    /// no such timer.
    #[test]
    fn agent_deadline_is_the_agent_timer_minus_the_margin() {
        assert_eq!(
            OverloadPolicy::default().agent_deadline(),
            Some(Duration::from_secs(270))
        );
        let scaled = OverloadPolicy::default().with_agent_timer_overrides(Some(1_500), Some(500));
        assert_eq!(scaled.agent_deadline(), Some(Duration::from_millis(1_000)));
        let kept = scaled.with_agent_timer_overrides(None, None);
        assert_eq!(kept, scaled, "an omitted override keeps the value");
        assert_eq!(
            OverloadPolicy::default()
                .with_agent_timer_overrides(Some(20_000), Some(30_000))
                .agent_deadline(),
            Some(Duration::ZERO)
        );
        assert_eq!(
            OverloadPolicy::default()
                .with_agent_timer_overrides(Some(0), None)
                .agent_deadline(),
            None
        );
    }

    /// A policy whose budget and attempt cap would hold for 31 s of
    /// backoff (1, 2, 4, 8, 16 s), against an agent timer of 20 s with a 5 s
    /// margin.
    fn long_hold_against_a_20s_agent_timer() -> OverloadPolicy {
        OverloadPolicy {
            budget_ms: 60_000,
            initial_backoff_ms: 1_000,
            max_backoff_ms: 60_000,
            max_attempts: 10,
            ..OverloadPolicy::default()
        }
        .with_agent_timer_overrides(Some(20_000), Some(5_000))
    }

    /// Where the agent's timer runs, the hold ends by the deadline (15 s
    /// after the timer started) whatever the budget allows: a wait that
    /// would end past it is refused, and the overload is handed over with
    /// the backoff that wait would have been.
    #[test]
    fn agent_deadline_ends_the_hold_before_the_budget() {
        let started = Instant::now();
        let mut retry =
            OverloadRetry::with_agent_timer(long_hold_against_a_20s_agent_timer(), started);
        let mut now = started;
        let mut waits = Vec::new();
        while let Some(wait) = retry.next_wait_at(now) {
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(
            waits,
            vec![1, 2, 4, 8],
            "1+2+4+8 = 15 s; 16 s more would cross the deadline"
        );
        assert_eq!(retry.handoff_retry_after_secs(), 16);
    }

    /// The deadline counts wall-clock time since the timer started, not only
    /// the backoff: time spent waiting for the provider's answers counts too.
    #[test]
    fn agent_deadline_counts_time_outside_the_backoff() {
        let started = Instant::now();
        let mut retry =
            OverloadRetry::with_agent_timer(long_hold_against_a_20s_agent_timer(), started);
        assert_eq!(retry.next_wait_at(started), Some(Duration::from_secs(1)));
        // The re-sent request took 12 s to be answered: 13 s have passed, and
        // the 2 s wait would end at 15 s, exactly at the deadline.
        assert_eq!(
            retry.next_wait_at(started + Duration::from_secs(13)),
            Some(Duration::from_secs(2))
        );
        // At 15.001 s the 4 s wait would end past it.
        assert_eq!(
            retry.next_wait_at(started + Duration::from_millis(15_001)),
            None
        );
    }

    /// The deadline that bounds a re-send in flight is the agent's timer start
    /// plus the agent deadline; none where no agent timer runs or the policy
    /// disables it.
    #[test]
    fn agent_deadline_at_is_the_timer_start_plus_the_deadline() {
        let started = Instant::now();
        let policy = long_hold_against_a_20s_agent_timer();
        assert_eq!(
            OverloadRetry::with_agent_timer(policy, started).agent_deadline_at(),
            Some(started + Duration::from_secs(15))
        );
        assert_eq!(OverloadRetry::new(policy).agent_deadline_at(), None);
        assert_eq!(
            OverloadRetry::with_agent_timer(
                policy.with_agent_timer_overrides(Some(0), None),
                started
            )
            .agent_deadline_at(),
            None
        );
    }

    /// Where the agent runs no timer (an HTTP request before its response
    /// header), the configured budget stands: the same policy holds past the
    /// agent deadline.
    #[test]
    fn no_agent_timer_keeps_the_budget() {
        let mut retry = OverloadRetry::new(long_hold_against_a_20s_agent_timer());
        let mut now = Instant::now();
        let mut waits = Vec::new();
        while let Some(wait) = retry.next_wait_at(now) {
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(
            waits,
            vec![1, 2, 4, 8, 16],
            "31 s of backoff, within the 60 s budget"
        );
    }

    /// The session's agent overload timing record, as the launcher hands it
    /// over: Codex 0.154.0 with a stream-idle timer of 120 s (not the
    /// measured 300 s, so following the record is visible).
    fn codex_record(
        stream_idle_ms: u64,
    ) -> ah_domain_types::overload_timing::AgentOverloadTimingSpec {
        ah_domain_types::overload_timing::AgentOverloadTimingSpec {
            agent: "codex".to_string(),
            agent_version: "0.154.0".to_string(),
            verified_first: "0.154.0".to_string(),
            verified_last: "0.154.0".to_string(),
            user_agent_products: vec!["codex_exec".to_string(), "codex-tui".to_string()],
            stream_idle_ms,
        }
    }

    /// The deadline follows the record's stream-idle timer for a version the
    /// record measured: 120 s − 30 s margin.
    #[test]
    fn agent_deadline_follows_the_capability_record() {
        let record = codex_record(120_000);
        let policy = OverloadPolicy::default().for_agent(
            Some(&record),
            Some("codex_exec/0.154.0 (NixOS 26.5.0; x86_64)"),
        );
        assert_eq!(policy.agent_stream_idle_ms, 120_000);
        assert_eq!(policy.agent_deadline(), Some(Duration::from_secs(90)));
        let tui = OverloadPolicy::default().for_agent(
            Some(&record),
            Some("codex-tui/0.154.0 (NixOS) (codex-tui; 0.154.0)"),
        );
        assert_eq!(tui.agent_deadline(), Some(Duration::from_secs(90)));
        // A record of an agent that runs no such timer drops the deadline.
        let untimed =
            OverloadPolicy::default().for_agent(Some(&codex_record(0)), Some("codex_exec/0.154.0"));
        assert_eq!(untimed.agent_deadline(), None);
    }

    /// A version outside the record's range, a connection naming no
    /// version, and a session without a record keep the configured deadline
    /// (fail closed: 270 s at the defaults, or what the command line set).
    #[test]
    fn agent_deadline_outside_the_record_keeps_the_configured_one() {
        let record = codex_record(120_000);
        for user_agent in [
            Some("codex_exec/0.167.1 (NixOS 26.5.0; x86_64)"),
            Some("codex_exec/0.155.0"),
            Some("curl/8.0"),
            None,
        ] {
            assert_eq!(
                OverloadPolicy::default().for_agent(Some(&record), user_agent),
                OverloadPolicy::default(),
                "{user_agent:?}"
            );
        }
        assert_eq!(
            OverloadPolicy::default().for_agent(None, Some("codex_exec/0.154.0")),
            OverloadPolicy::default()
        );
        let scaled = OverloadPolicy::default().with_agent_timer_overrides(Some(1_500), Some(500));
        assert_eq!(
            scaled.for_agent(Some(&record), Some("codex_exec/0.167.1")).agent_deadline(),
            Some(Duration::from_millis(1_000)),
            "the configured timer stands outside the range"
        );
    }

    /// The recorder's declaration of the cap is a positive count of
    /// milliseconds; anything else is no cap.
    #[test]
    fn declared_max_turn_hold_reads_positive_milliseconds_only() {
        use std::ffi::OsStr;
        assert_eq!(
            declared_max_turn_hold_ms(Some(OsStr::new("3600000"))),
            Some(3_600_000)
        );
        assert_eq!(
            declared_max_turn_hold_ms(Some(OsStr::new(" 2500 "))),
            Some(2_500)
        );
        for refused in ["", "0", "-5", "60m", "1.5"] {
            assert_eq!(
                declared_max_turn_hold_ms(Some(OsStr::new(refused))),
                None,
                "{refused:?}"
            );
        }
        assert_eq!(declared_max_turn_hold_ms(None), None);
    }

    /// The cap on one turn's total hold (HD-AREQ7): none by default, set by
    /// [`OverloadPolicy::with_max_turn_hold`], an omitted value keeping it.
    #[test]
    fn max_turn_hold_is_off_by_default_and_set_by_override() {
        assert_eq!(OverloadPolicy::default().max_turn_hold(), None);
        let capped = OverloadPolicy::default().with_max_turn_hold(Some(3_600_000));
        assert_eq!(capped.max_turn_hold(), Some(Duration::from_secs(3_600)));
        assert_eq!(capped.with_max_turn_hold(None), capped);
        assert_eq!(capped.with_max_turn_hold(Some(0)).max_turn_hold(), None);
    }

    /// With no held sequence open, the turn's hold begins with the
    /// request's own first overload, and the cap ends it before the budget
    /// would: 1+2+4 = 7 s, and 8 s more would pass the 10 s cap.
    #[test]
    fn max_turn_hold_ends_the_first_request_before_the_budget() {
        let mut retry = OverloadRetry::new(
            long_hold_against_a_20s_agent_timer().with_max_turn_hold(Some(10_000)),
        );
        let mut now = Instant::now();
        let mut waits = Vec::new();
        while let Some(wait) = retry.next_wait_at(now) {
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(
            waits,
            vec![1, 2, 4],
            "the same policy uncapped waits 1, 2, 4, 8, 16"
        );
        assert_eq!(retry.handoff_retry_after_secs(), 8);
    }

    /// A request the agent re-sent in a turn already held 9.5 s counts the
    /// cap from the turn's start: its first wait (1 s) would end past the
    /// 10 s cap, so its first overload is handed back at once; the cap
    /// counts wall time, so time spent outside the backoff counts too.
    #[test]
    fn max_turn_hold_counts_from_the_held_sequence() {
        let policy = long_hold_against_a_20s_agent_timer().with_max_turn_hold(Some(10_000));
        let since = std::time::SystemTime::now() - Duration::from_millis(9_500);
        let mut resent = OverloadRetry::new(policy).in_turn_held_since(Some(since));
        assert_eq!(resent.next_wait_at(Instant::now()), None);
        assert_eq!(resent.attempts(), 0, "handed back at its first overload");
        assert_eq!(resent.handoff_retry_after_secs(), 1);

        let earlier = std::time::SystemTime::now() - Duration::from_secs(5);
        let mut retry = OverloadRetry::new(policy).in_turn_held_since(Some(earlier));
        let started = Instant::now();
        assert_eq!(
            retry.next_wait_at(started),
            Some(Duration::from_secs(1)),
            "held 5 s: a 1 s wait stays inside the cap"
        );
        assert_eq!(
            retry.next_wait_at(started + Duration::from_millis(3_500)),
            None,
            "held 8.5 s once the answer came: a 2 s wait would pass the cap"
        );
        // A turn held only since its own request, as above: no sequence.
        let mut own = OverloadRetry::new(policy).in_turn_held_since(None);
        assert_eq!(
            own.next_wait_at(Instant::now()),
            Some(Duration::from_secs(1))
        );
    }

    /// Without a cap, a re-sent request of a long-held turn gets its fresh
    /// budget, as each re-send did before the cap existed.
    #[test]
    fn no_max_turn_hold_keeps_the_fresh_budget_of_a_resend() {
        let since = std::time::SystemTime::now() - Duration::from_secs(3_600);
        let mut retry = OverloadRetry::new(long_hold_against_a_20s_agent_timer())
            .in_turn_held_since(Some(since));
        let mut now = Instant::now();
        let mut waits = Vec::new();
        while let Some(wait) = retry.next_wait_at(now) {
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(waits, vec![1, 2, 4, 8, 16]);
    }

    /// Output events end the hold-back; lifecycle events do not.
    #[test]
    fn classify_events() {
        assert_eq!(
            classify_responses_event(&created()),
            ResponsesEventKind::Other
        );
        assert_eq!(
            classify_responses_event(&text_delta()),
            ResponsesEventKind::Output
        );
        assert_eq!(
            classify_responses_event(&overload_failed()),
            ResponsesEventKind::OverloadFailed
        );
        let message_added = event(
            "response.output_item.added",
            serde_json::json!({"item": {"type": "message"}}),
        );
        assert_eq!(
            classify_responses_event(&message_added),
            ResponsesEventKind::Other
        );
        let message_done = event(
            "response.output_item.done",
            serde_json::json!({"item": {"type": "message", "content": [{"text": "hi"}]}}),
        );
        assert_eq!(
            classify_responses_event(&message_done),
            ResponsesEventKind::Output,
            "a message completed without deltas still carries its text"
        );
        let tool_added = event(
            "response.output_item.added",
            serde_json::json!({"item": {"type": "function_call"}}),
        );
        assert_eq!(
            classify_responses_event(&tool_added),
            ResponsesEventKind::Output
        );
        let quota = event(
            "response.failed",
            serde_json::json!({"response": {"error": {"code": "insufficient_quota"}}}),
        );
        assert_eq!(
            classify_responses_event(&quota),
            ResponsesEventKind::Terminal
        );
        assert_eq!(
            classify_responses_event("data: [DONE]\n\n"),
            ResponsesEventKind::Terminal
        );
    }

    /// An overload before output is caught even when it arrives split across
    /// chunks; output before it releases the stream instead.
    #[test]
    fn hold_back_catches_pre_output_overload_across_chunks() {
        let stream = format!("{}{}", created(), overload_failed());
        let mut hold_back = StreamHoldBack::new(DEFAULT_HOLD_BACK_BYTES);
        let (first, second) = stream.as_bytes().split_at(stream.len() / 2 + 3);
        assert_eq!(hold_back.push(first), HoldBackVerdict::Holding);
        assert_eq!(
            hold_back.push(second),
            HoldBackVerdict::OverloadBeforeOutput
        );

        let mut hold_back = StreamHoldBack::new(DEFAULT_HOLD_BACK_BYTES);
        let stream = format!("{}{}{}", created(), text_delta(), overload_failed());
        assert_eq!(hold_back.push(stream.as_bytes()), HoldBackVerdict::Release);
    }

    /// The byte budget releases a stream that never shows output.
    #[test]
    fn hold_back_releases_at_the_byte_budget() {
        let mut hold_back = StreamHoldBack::new(16);
        assert_eq!(
            hold_back.push(created().as_bytes()),
            HoldBackVerdict::Release
        );
        let mut hold_back = StreamHoldBack::new(DEFAULT_HOLD_BACK_BYTES);
        assert_eq!(
            hold_back.push(created().as_bytes()),
            HoldBackVerdict::Holding
        );
        assert_eq!(hold_back.finish(), HoldBackVerdict::Release);
    }

    /// The rewrite adds a retry delay to the overload failure only, keeps a
    /// delay the provider supplied, and passes other bytes through verbatim.
    #[test]
    fn rewriter_adds_retry_after_to_overload_failures_only() {
        let stream = format!("{}{}{}", created(), text_delta(), overload_failed());
        let mut rewriter = OverloadFailedRewriter::new(3);
        let mut out = Vec::new();
        for chunk in stream.as_bytes().chunks(7) {
            out.extend(rewriter.push(chunk));
        }
        out.extend(rewriter.finish());
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with(&format!("{}{}", created(), text_delta())));
        assert_eq!(rewriter.rewritten(), 1);
        let failed = out.split("\n\n").find(|e| e.contains("response.failed")).unwrap();
        let data: serde_json::Value =
            serde_json::from_str(failed.lines().find_map(|l| l.strip_prefix("data: ")).unwrap())
                .unwrap();
        assert_eq!(data["response"]["error"]["headers"]["retry-after"], "3");
        assert_eq!(data["response"]["error"]["code"], RETRYABLE_HANDOFF_CODE);
        assert_eq!(
            data["response"]["error"]["message"], "busy",
            "the provider message is kept"
        );

        let provided = event(
            "response.failed",
            serde_json::json!({"response": {"error": {"code": SERVER_IS_OVERLOADED,
                "headers": {"Retry-After": "9"}}}}),
        );
        let rewritten = rewrite_overload_failed_event(&provided, 3).unwrap();
        assert!(rewritten.contains(r#""Retry-After":"9""#), "{rewritten}");
        assert!(!rewritten.contains(r#""retry-after":"3""#), "{rewritten}");

        let quota = event(
            "response.failed",
            serde_json::json!({"response": {"error": {"code": "insufficient_quota"}}}),
        );
        assert_eq!(rewrite_overload_failed_event(&quota, 3), None);
    }

    /// The WebSocket hold-back holds lifecycle frames, releases them with the
    /// first output frame, and reports a pre-output overload for retry.
    #[test]
    fn frame_hold_back_matches_the_stream_rules() {
        let mut hold_back = FrameHoldBack::idle(DEFAULT_HOLD_BACK_BYTES);
        assert_eq!(
            hold_back.push("idle", 4, ResponsesEventKind::Other),
            FrameDecision::Forward(vec!["idle"])
        );
        hold_back.start_turn();
        assert_eq!(
            hold_back.push("created", 7, ResponsesEventKind::Other),
            FrameDecision::Hold
        );
        assert_eq!(
            hold_back.push("failed", 6, ResponsesEventKind::OverloadFailed),
            FrameDecision::OverloadBeforeOutput("failed")
        );
        hold_back.discard();
        assert!(hold_back.is_holding());
        assert_eq!(
            hold_back.push("created2", 8, ResponsesEventKind::Other),
            FrameDecision::Hold
        );
        assert_eq!(
            hold_back.push("delta", 5, ResponsesEventKind::Output),
            FrameDecision::Forward(vec!["created2", "delta"])
        );
        assert!(!hold_back.is_holding());
        assert_eq!(
            hold_back.push("late-failure", 12, ResponsesEventKind::OverloadFailed),
            FrameDecision::Forward(vec!["late-failure"]),
            "after output the caller rewrites instead of retrying"
        );

        let mut small = FrameHoldBack::idle(4);
        small.start_turn();
        assert_eq!(
            small.push("created", 7, ResponsesEventKind::Other),
            FrameDecision::Forward(vec!["created"])
        );
    }

    /// A wrapped WebSocket overload error is recognised and given a delay in
    /// the place Codex reads it; other wrapped errors are left alone.
    #[test]
    fn wrapped_websocket_overload_error() {
        let mut overload = serde_json::json!({"type": "error", "status": 503,
            "error": {"type": "server_error", "code": SERVER_IS_OVERLOADED, "message": "busy"}});
        assert_eq!(
            classify_responses_event_value(&overload),
            ResponsesEventKind::OverloadFailed
        );
        assert!(make_overload_event_retryable(&mut overload, 4));
        assert_eq!(overload["error"]["headers"]["retry-after"], "4");
        assert_eq!(overload["error"]["code"], RETRYABLE_HANDOFF_CODE);
        assert_eq!(
            overload["status"], 503,
            "the status Codex maps it to is kept"
        );
        let mut quota = serde_json::json!({"type": "error", "status": 429,
            "error": {"code": "insufficient_quota"}});
        assert_eq!(
            classify_responses_event_value(&quota),
            ResponsesEventKind::Terminal
        );
        assert!(!make_overload_event_retryable(&mut quota, 4));
        assert!(quota["error"].get("headers").is_none());
    }

    /// The `503` hand-off body: the overload becomes a retryable server error
    /// with a delay and the provider's message; other bodies are not touched.
    #[test]
    fn retryable_overload_error_body_rewrites_only_the_overload() {
        let body =
            br#"{"error":{"code":"server_is_overloaded","type":"server_error","message":"busy"}}"#;
        let rewritten: serde_json::Value =
            serde_json::from_slice(&retryable_overload_error_body(body, 2).unwrap()).unwrap();
        assert_eq!(rewritten["error"]["code"], RETRYABLE_HANDOFF_CODE);
        assert_eq!(rewritten["error"]["message"], "busy");
        assert_eq!(rewritten["error"]["headers"]["retry-after"], "2");
        assert!(!is_overload_error_response(
            503,
            &serde_json::to_vec(&rewritten).unwrap()
        ));
        assert_eq!(
            retryable_overload_error_body(br#"{"error":{"code":"insufficient_quota"}}"#, 2),
            None
        );
    }

    /// An event whose data names a type other than a failure is forwarded as
    /// its bytes arrive, separators split across chunks included; an event
    /// whose type is not known yet, or that is a failure, waits for its end.
    #[test]
    fn rewriter_streams_partial_events_that_cannot_be_failures() {
        let mut rewriter = OverloadFailedRewriter::new(1);
        let announced = "event: response.output_item.added\n";
        assert!(
            rewriter.push(announced.as_bytes()).is_empty(),
            "the event line alone does not decide: Codex reads the data's type"
        );
        let data = concat!(
            "data: {\"type\":\"response.output_item.added\",",
            "\"item\":{\"type\":\"function_call\"}}"
        );
        assert_eq!(
            rewriter.push(data.as_bytes()),
            [announced, data].concat().as_bytes(),
            "forwarded once the data's type is known"
        );
        assert_eq!(rewriter.push(b"\n"), b"\n");
        let failure = overload_failed();
        let mut out = rewriter.push(b"\n");
        assert_eq!(out, b"\n", "the separator ends the streamed event");
        let (head, tail) = failure.split_at(10);
        assert!(
            rewriter.push(head.as_bytes()).is_empty(),
            "an unknown event waits"
        );
        out = rewriter.push(tail.as_bytes());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(RETRYABLE_HANDOFF_CODE), "{out}");
        assert_eq!(rewriter.rewritten(), 1);

        let data_only = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x";
        let mut rewriter = OverloadFailedRewriter::new(1);
        assert_eq!(rewriter.push(data_only.as_bytes()), data_only.as_bytes());
        assert_eq!(rewriter.push(b"\"}\n\n"), b"\"}\n\n");
        assert!(rewriter.finish().is_empty());
    }

    /// A data-only overload `response.failed` (no `event:` line) whose JSON
    /// carries nested `"type"` keys before its top-level one is held until
    /// its end and rewritten: a nested `"type"` naming something else (an
    /// output item, the error object) must not let it stream through
    /// unrewritten.
    #[test]
    fn rewriter_holds_data_only_failure_with_nested_types_first() {
        let failure = concat!(
            "data: {\"response\":{\"id\":\"r\",\"status\":\"failed\",",
            "\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\"}]}],",
            "\"error\":{\"type\":\"server_error\",\"code\":\"server_is_overloaded\",",
            "\"message\":\"busy\"}},\"type\":\"response.failed\"}\n\n"
        );
        let split = failure.find(",\"type\":\"response.failed\"").expect("top-level type");
        for at in [split, split + 3, split + 12, failure.len() - 3] {
            let (head, tail) = failure.split_at(at);
            let mut rewriter = OverloadFailedRewriter::new(2);
            assert!(
                rewriter.push(head.as_bytes()).is_empty(),
                "a data-only event whose top-level type is not known yet waits (split at {at})"
            );
            let out = String::from_utf8(rewriter.push(tail.as_bytes())).unwrap();
            assert!(out.contains(RETRYABLE_HANDOFF_CODE), "split at {at}: {out}");
            assert!(out.contains(r#""retry-after":"2""#), "split at {at}: {out}");
            assert!(!out.contains(SERVER_IS_OVERLOADED), "split at {at}: {out}");
            assert_eq!(rewriter.rewritten(), 1, "split at {at}");
        }
    }

    /// The converse: a data-only normal event whose nested `"type"` names a
    /// failure (`"error"`) before its top-level `"type"` streams through as
    /// soon as the top-level type is known, and is not rewritten.
    #[test]
    fn rewriter_streams_data_only_output_with_nested_failure_type() {
        let head = concat!(
            "data: {\"item\":{\"type\":\"error\",\"payload\":{\"type\":\"response.failed\"}},",
            "\"type\":\"response.output_item.added\",\"output_index\":0"
        );
        let mut rewriter = OverloadFailedRewriter::new(1);
        assert_eq!(
            rewriter.push(head.as_bytes()),
            head.as_bytes(),
            "forwarded once its top-level type is known"
        );
        assert_eq!(rewriter.push(b"}\n\n"), b"}\n\n");
        assert!(rewriter.finish().is_empty());
        assert_eq!(rewriter.rewritten(), 0);
    }

    /// Malformed or non-JSON data-only events are never streamed early on a
    /// guess and pass through unchanged once complete.
    #[test]
    fn rewriter_passes_malformed_data_only_events_through_unchanged() {
        for event in [
            "data: {\"type\" \"response.output_text.delta\", oops}\n\n",
            "data: {\"type\":}\n\n",
            "data: not json \"type\":\"x\"\n\n",
            "data: [\"type\",\"response.failed\"]\n\n",
        ] {
            let (head, tail) = event.split_at(event.len() - 2);
            let mut rewriter = OverloadFailedRewriter::new(1);
            let mut out = rewriter.push(head.as_bytes());
            out.extend(rewriter.push(tail.as_bytes()));
            out.extend(rewriter.finish());
            assert_eq!(String::from_utf8(out).unwrap(), event);
            assert_eq!(rewriter.rewritten(), 0, "{event}");
        }
    }

    /// The top-level type of a possibly truncated JSON object.
    #[test]
    fn top_level_type_of_partial_json() {
        let kind = |text: &str| TopLevelType::Kind(text.to_string());
        assert_eq!(top_level_type(r#"{"type":"a""#), kind("a"));
        assert_eq!(
            top_level_type(r#"{"x":{"type":"n"},"type":"top","#),
            kind("top")
        );
        assert_eq!(
            top_level_type(r#"{"x":"\"type\":\"s\"","type":"t"}"#),
            kind("t"),
            "a \"type\" inside a string value is not a key"
        );
        assert_eq!(
            top_level_type(r#"{"type":"response.failed"}"#),
            kind("response.failed")
        );
        assert_eq!(
            top_level_type(r#"{"type":"escaped"}"#),
            kind("escaped"),
            "an escaped key is the key JSON defines"
        );
        assert_eq!(
            top_level_type(r#"{"type":"a","x":{"type":"c"}"#),
            kind("a"),
            "a nested type is no duplicate"
        );
        assert_eq!(
            top_level_type(r#"{"x":{"type":"n"},"ty"#),
            TopLevelType::Unknown
        );
        assert_eq!(top_level_type(r#"{"type":"partial"#), TopLevelType::Unknown);
        assert_eq!(top_level_type(r#"{"type":3}"#), TopLevelType::NotAString);
        assert_eq!(top_level_type("[1,2]"), TopLevelType::Unknown);
        assert_eq!(top_level_type(""), TopLevelType::Unknown);
        assert_eq!(top_level_type("\u{0}{\"type"), TopLevelType::Unknown);
        assert_eq!(
            top_level_type(r#"{"type":"a","x":1,"type":"b"}"#),
            TopLevelType::Duplicate
        );
        assert_eq!(
            top_level_type(r#"{"type":"a","x":{"type":"c"},"type":"b"#),
            TopLevelType::Duplicate,
            "a duplicate key is one before its value arrives"
        );
        assert_eq!(
            top_level_type(r#"{"type":3,"type":"response.failed"}"#),
            TopLevelType::Duplicate
        );
    }

    /// Feed `event` to a fresh rewriter in two chunks split at `at` (or
    /// whole when `at` is `None`); the bytes forwarded overall, and how many
    /// failures were rewritten.
    fn rewrite_split(event: &str, at: Option<usize>) -> (Vec<u8>, u32) {
        let mut rewriter = OverloadFailedRewriter::new(2);
        let mut out = match at {
            Some(at) => {
                let (head, tail) = event.as_bytes().split_at(at);
                let mut out = rewriter.push(head);
                out.extend(rewriter.push(tail));
                out
            }
            None => rewriter.push(event.as_bytes()),
        };
        out.extend(rewriter.finish());
        (out, rewriter.rewritten())
    }

    /// Whatever the chunking, an event is forwarded as it is when it arrives
    /// whole: the early streaming decision never contradicts the decision on
    /// the complete event. Covers every split point of the events whose
    /// partial and complete readings could differ.
    #[test]
    fn rewriter_output_does_not_depend_on_chunking() {
        let overload = concat!(
            "\"response\":{\"id\":\"r\",\"status\":\"failed\",",
            "\"error\":{\"code\":\"server_is_overloaded\",\"message\":\"busy\"}}"
        );
        let events = [
            // Nested types before the top-level one, both ways round.
            format!(
                "data: {{\"output\":[{{\"type\":\"message\"}}],{overload},\"type\":\"response.failed\"}}\n\n"
            ),
            concat!(
                "data: {\"item\":{\"type\":\"error\"},",
                "\"type\":\"response.output_item.added\"}\n\n"
            )
            .to_string(),
            // An `event:` line contradicting the data's type, both ways round.
            format!(
                "event: response.output_text.delta\ndata: {{\"type\":\"response.failed\",{overload}}}\n\n"
            ),
            "event: error\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\n"
                .to_string(),
            // Duplicate top-level types, a failure first or last.
            format!(
                "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"x\",{overload},\"type\":\"response.failed\"}}\n\n"
            ),
            format!(
                "data: {{\"type\":\"response.failed\",{overload},\"type\":\"response.output_text.delta\"}}\n\n"
            ),
            format!("data: {{\"type\":\"response.failed\",{overload}}}\r\n\r\n"),
        ];
        for event in &events {
            let whole = rewrite_split(event, None);
            for at in 1..event.len() {
                assert_eq!(
                    rewrite_split(event, Some(at)),
                    whole,
                    "split at {at} of {event:?}"
                );
            }
        }
    }

    /// An `event:` line is not what Codex reads, so it cannot release an
    /// event whose data is an overload failure: the failure is rewritten.
    #[test]
    fn rewriter_rewrites_failure_under_a_misleading_event_line() {
        let failure = concat!(
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.failed\",\"response\":{\"id\":\"r\",",
            "\"status\":\"failed\",\"error\":{\"code\":\"server_is_overloaded\",",
            "\"message\":\"busy\"}}}\n\n"
        );
        let mut rewriter = OverloadFailedRewriter::new(2);
        let (head, tail) = failure.split_at(failure.find("data:").expect("data line"));
        assert!(
            rewriter.push(head.as_bytes()).is_empty(),
            "an event line alone does not release the event"
        );
        let out = String::from_utf8(rewriter.push(tail.as_bytes())).unwrap();
        assert!(out.contains(RETRYABLE_HANDOFF_CODE), "{out}");
        assert!(!out.contains(SERVER_IS_OVERLOADED), "{out}");
        assert_eq!(rewriter.rewritten(), 1);
    }

    /// Duplicate top-level `"type"` members: `Value` keeps the last, the
    /// streaming check sees the first, and a typed parse like Codex's
    /// rejects the event. Such an event is classified as nothing and
    /// forwarded unchanged however it is chunked, so neither reading can
    /// make the proxy forward a failure it would otherwise rewrite.
    #[test]
    fn duplicate_top_level_type_is_no_event_kind() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Typed {
            #[serde(rename = "type")]
            kind: String,
        }
        let event = concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\",",
            "\"response\":{\"error\":{\"code\":\"server_is_overloaded\"}},",
            "\"type\":\"response.failed\"}\n\n"
        );
        let data = event_data(event).expect("data");
        assert!(
            serde_json::from_str::<Typed>(&data).is_err(),
            "a typed parse rejects the duplicate"
        );
        assert_eq!(
            classify_responses_event_value(&serde_json::from_str(&data).unwrap()),
            ResponsesEventKind::OverloadFailed,
            "Value alone would read the last type"
        );
        assert_eq!(classify_responses_event(event), ResponsesEventKind::Other);
        assert_eq!(rewrite_overload_failed_event(event, 1), None);
        for at in [None, Some(30), Some(event.len() - 3)] {
            assert_eq!(rewrite_split(event, at), (event.as_bytes().to_vec(), 0));
        }
    }

    /// A long held event is not re-parsed on every chunk: past a small size
    /// it is examined only each time it doubles, and the separator search
    /// resumes where it stopped, so a megabyte arriving in tiny chunks costs
    /// linear time. The event is still rewritten once complete.
    #[test]
    fn rewriter_examines_a_long_held_event_a_bounded_number_of_times() {
        let padding = "x".repeat(1 << 20);
        let event = format!(
            "data: {{\"pad\":\"{padding}\",\"response\":{{\"error\":{{\"code\":\"server_is_overloaded\"}}}},\"type\":\"response.failed\"}}\n\n"
        );
        let chunk = 64;
        let mut rewriter = OverloadFailedRewriter::new(2);
        let mut out = Vec::new();
        for piece in event.as_bytes().chunks(chunk) {
            out.extend(rewriter.push(piece));
        }
        out.extend(rewriter.finish());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains(RETRYABLE_HANDOFF_CODE));
        assert_eq!(rewriter.rewritten(), 1);
        // Every chunk up to the eager size, then once per doubling.
        let eager = EAGER_EXAMINE_BYTES / chunk + 1;
        let doublings = (event.len() / EAGER_EXAMINE_BYTES).ilog2() as usize + 2;
        assert!(
            rewriter.examinations <= eager + doublings,
            "{} examinations of a {}-byte event",
            rewriter.examinations,
            event.len()
        );
    }

    /// The buffered inspection makes the same three decisions as streaming.
    #[test]
    fn buffered_inspection_matches_streaming_decisions() {
        let before = format!("{}{}", created(), overload_failed());
        assert_eq!(
            inspect_buffered_stream(&before, DEFAULT_HOLD_BACK_BYTES, 2, true),
            BufferedStreamVerdict::RetryBeforeOutput
        );
        match inspect_buffered_stream(&before, DEFAULT_HOLD_BACK_BYTES, 2, false) {
            BufferedStreamVerdict::Relay { sse, rewritten } => {
                assert_eq!(rewritten, 1);
                assert!(sse.contains(r#""retry-after":"2""#));
            }
            other => panic!("expected a relay, got {other:?}"),
        }
        let after = format!("{}{}{}", created(), text_delta(), overload_failed());
        match inspect_buffered_stream(&after, DEFAULT_HOLD_BACK_BYTES, 2, true) {
            BufferedStreamVerdict::Relay { rewritten, .. } => assert_eq!(rewritten, 1),
            other => panic!("expected a relay, got {other:?}"),
        }
        let clean = format!("{}{}", created(), text_delta());
        assert_eq!(
            inspect_buffered_stream(&clean, DEFAULT_HOLD_BACK_BYTES, 2, true),
            BufferedStreamVerdict::Relay {
                sse: clean.clone(),
                rewritten: 0
            }
        );
    }
}
