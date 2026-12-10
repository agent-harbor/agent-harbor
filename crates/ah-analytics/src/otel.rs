// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OpenTelemetry bridge of the session-analytics derivations
//! (OpenTelemetry-Observability-Export milestone M3).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "OpenTelemetry
//! Metrics". [`SessionMetricsBridge`] observes one session's recorded
//! [`SessionEvent`]s and resource samples as they happen and records the
//! derived metrics through the session's [`TelemetryEmitter`] (which scrubs
//! every attribute before it is aggregated):
//!
//! | Metric | Instrument | Derived from |
//! | --- | --- | --- |
//! | `ah.prevented_halts.count` | counter | [`PreventedHaltsDerivation`](crate::prevented_halts::PreventedHaltsDerivation) episodes (its dedup key) |
//! | `gen_ai.client.token.usage` | histogram | each `LlmRequest`'s tokens, split as the [`TokenAndModelDerivation`](crate::processor) splits them ([`crate::processor::llm_request_tokens`]) |
//! | `ah.llm.cost.usd` | counter | those tokens priced by the built-in `ah_llm_cost::PriceTable` |
//! | `ah.session.cpu.utilization` | gauge | the CPU time over the wall-clock time of a window of two [`ResourceSample`]s |
//! | `ah.session.io.bytes` | counter | the same window's file bytes read and written, by `ah.io.direction` |
//!
//! and stamps the cumulative `ah.anti_halting.recoveries` on the session
//! span ([`SessionMetricsBridge::stamp_session_span`]).
//!
//! The bridge reads the derivations instead of re-implementing them, so an
//! exported number is the number the Analytics screen shows: one counting
//! rule, two sinks.

use std::time::Instant;

use ah_llm_cost::{PriceTable, UsageBreakdown};
use ah_otel::{Attribute, Instrument, InstrumentKind, SpanRecord, TelemetryEmitter, ValueType};
use ah_rest_api_contract::{SessionEvent, SessionLlmRequestEvent};

use crate::prevented_halts::PreventedHaltsExporter;
use crate::processor::SessionContext;

// `gen_ai.client.token.usage` and `ah.llm.cost.usd` are declared once in
// `ah_otel::semconv`, shared with the export self-test
// (`ah_otel::self_test`), and re-exported here where they were first defined.
pub use ah_otel::semconv::{LLM_COST_USD, TOKEN_USAGE, TOKEN_USAGE_BUCKETS};

/// `ah.session.cpu.utilization`: CPU time over wall-clock time of the last
/// sampling window (1.0 = one core busy for the whole window).
pub const SESSION_CPU_UTILIZATION: Instrument = Instrument {
    name: "ah.session.cpu.utilization",
    description: "CPU time consumed per wall-clock time over the last sampling window",
    unit: "1",
    kind: InstrumentKind::Gauge,
    value_type: ValueType::Double,
};

/// `ah.session.io.bytes`: cumulative file I/O bytes, by `ah.io.direction`.
pub const SESSION_IO_BYTES: Instrument = Instrument {
    name: "ah.session.io.bytes",
    description: "File bytes read and written by the session's processes",
    unit: "By",
    kind: InstrumentKind::Counter,
    value_type: ValueType::Int,
};

/// `ah.session.io.bytes` attribute: `read` or `write`.
pub const ATTR_IO_DIRECTION: &str = "ah.io.direction";

/// One cumulative reading of the session's processes' resource use, as a
/// sampler takes it: the CPU time consumed so far and the file bytes read and
/// written so far, kept apart (Linux `/proc/<pid>/io` `read_bytes` /
/// `write_bytes`, `ah_hang_diag::progress::linux::IoSampler`; macOS
/// `proc_pid_rusage` disk reads and logical writes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceSample {
    /// When the reading was taken.
    pub at: Instant,
    /// Cumulative CPU time (user + system), microseconds.
    pub cpu_time_us: u64,
    /// Cumulative file bytes read.
    pub read_bytes: u64,
    /// Cumulative file bytes written.
    pub write_bytes: u64,
}

/// Session dimensions the metrics carry beyond [`SessionContext`] (which
/// supplies `ah.session_id` and `ah.role`). Each is omitted when unknown;
/// none is ever invented.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionMetricLabels {
    /// `ah.campaign_id`.
    pub campaign_id: Option<String>,
    /// `ah.team_id` (omitted for an org-level session).
    pub team_id: Option<String>,
    /// `ah.sandbox_type`.
    pub sandbox_type: Option<String>,
}

/// One session's analytics → OpenTelemetry metrics bridge. Interior
/// mutability only (the prevented-halts dedup set), so the recorder can share
/// it behind `&self`.
pub struct SessionMetricsBridge {
    emitter: TelemetryEmitter,
    ctx: SessionContext,
    labels: SessionMetricLabels,
    prevented: PreventedHaltsExporter,
    /// `None` when the built-in table fails to load: requests are then
    /// unpriced and no cost is exported (never a false `0.0`).
    prices: Option<PriceTable>,
}

impl std::fmt::Debug for SessionMetricsBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionMetricsBridge")
            .field("session_id", &self.ctx.session_id)
            .field("recoveries", &self.prevented.recoveries())
            .finish_non_exhaustive()
    }
}

impl SessionMetricsBridge {
    /// A bridge for the session `ctx`, exporting through `emitter`.
    pub fn new(
        emitter: TelemetryEmitter,
        ctx: SessionContext,
        labels: SessionMetricLabels,
    ) -> Self {
        let prices = match PriceTable::builtin() {
            Ok(prices) => Some(prices),
            Err(error) => {
                tracing::warn!(%error, "built-in price table unavailable; LLM cost is not exported");
                None
            }
        };
        Self {
            emitter,
            ctx,
            labels,
            prevented: PreventedHaltsExporter::new(),
            prices,
        }
    }

    /// The session context.
    pub fn context(&self) -> &SessionContext {
        &self.ctx
    }

    /// Observe one recorded event: a prevented-halt episode increments
    /// `ah.prevented_halts.count` (once per dedup key, once its leaf is
    /// final) and an `LlmRequest` records its tokens and cost. Returns the
    /// leaves of the prevented halts this event exported (each one's
    /// `ah.prevented_halts.leaf`; its `ah.recovery.source` is
    /// [`crate::prevented_halts::recovery_source`] of it): an episode whose
    /// cause a refinement may still record is exported when that refinement,
    /// or the next other event, is observed, or at [`Self::flush`]
    /// ([`crate::PreventedHaltsExporter`]).
    pub fn observe(
        &self,
        event: &SessionEvent,
    ) -> Vec<&'static crate::prevented_halts::leaf::Leaf> {
        self.observe_in(event, None)
    }

    /// Export the prevented halt still waiting for its refinement, if any:
    /// called once the session's last event has been observed. Returns its
    /// leaf.
    pub fn flush(
        &self,
        context: Option<&ah_otel::TraceContext>,
    ) -> Option<&'static crate::prevented_halts::leaf::Leaf> {
        self.prevented.flush(&self.ctx, Some(&self.emitter), context)
    }

    /// [`Self::observe`] for an event recorded inside the trace `context`
    /// (the recorder's current turn): presets that ask for exemplars
    /// (`grafana`) attach it to the token, cost and prevented-halts points,
    /// so a metric panel links to the trace.
    pub fn observe_in(
        &self,
        event: &SessionEvent,
        context: Option<&ah_otel::TraceContext>,
    ) -> Vec<&'static crate::prevented_halts::leaf::Leaf> {
        if let SessionEvent::LlmRequest(request) = event {
            self.observe_llm_request(request, context);
        }
        self.prevented.observe_in(&self.ctx, event, Some(&self.emitter), context)
    }

    fn observe_llm_request(
        &self,
        request: &SessionLlmRequestEvent,
        context: Option<&ah_otel::TraceContext>,
    ) {
        let Some(tokens) = crate::processor::llm_request_tokens(request) else {
            // No usage reported: nothing to count, and no cost to invent.
            return;
        };
        let model = String::from_utf8_lossy(&request.model).to_string();
        let system = request
            .capture
            .as_deref()
            .and_then(|capture| capture.provider_host.as_deref())
            .map(String::from_utf8_lossy)
            .and_then(|host| ah_otel::semconv::gen_ai_system_for_host(&host));
        let mut base = Vec::new();
        if let Some(system) = system {
            base.push(Attribute::new("gen_ai.system", system));
        }
        if !model.is_empty() {
            base.push(Attribute::new("gen_ai.request.model", model.as_str()));
        }
        if let Some(role) = &self.ctx.role {
            base.push(Attribute::new("ah.role", role.as_str()));
        }
        if let Some(campaign) = &self.labels.campaign_id {
            base.push(Attribute::new("ah.campaign_id", campaign.as_str()));
        }
        for (token_type, count) in token_types(&tokens) {
            let mut attributes = base.clone();
            attributes.push(Attribute::new("gen_ai.token.type", token_type));
            self.emitter.record_metric_in(&TOKEN_USAGE, count as f64, attributes, context);
        }
        // Priced on the request's own date, as the session cost report does
        // (`crate::cost::session_cost_report`); an unpriced model exports no
        // cost at all.
        // Milliseconds from current producers, seconds from older builds.
        let date = crate::activity::event_datetime(request.timestamp).map(|at| at.date_naive());
        let cost = self
            .prices
            .as_ref()
            .and_then(|prices| prices.cost(&model, &tokens, date))
            .map(|(_, cost)| cost.total());
        if let Some(cost) = cost.filter(|usd| *usd > 0.0) {
            let mut attributes = base;
            if let Some(team) = &self.labels.team_id {
                attributes.push(Attribute::new("ah.team_id", team.as_str()));
            }
            self.emitter.record_metric_in(&LLM_COST_USD, cost, attributes, context);
        }
    }

    /// Observe one resource-sampling window of the session's processes (two
    /// cumulative [`ResourceSample`]s, `previous` taken before `current`):
    /// sets `ah.session.cpu.utilization` to the window's CPU time over its
    /// wall-clock time (`1.0` is one core busy throughout) and adds the
    /// window's bytes read and written to `ah.session.io.bytes`, under
    /// `ah.io.direction` `read` and `write`. A window of zero length sets no
    /// utilization; a counter that went backwards (a sampled process exited)
    /// adds nothing for that window.
    pub fn observe_resource_window(&self, previous: &ResourceSample, current: &ResourceSample) {
        let elapsed_us = current.at.saturating_duration_since(previous.at).as_micros();
        let session = Attribute::new("ah.session_id", self.ctx.session_id.as_str());
        if elapsed_us > 0 {
            let mut gauge = vec![session.clone()];
            if let Some(role) = &self.ctx.role {
                gauge.push(Attribute::new("ah.role", role.as_str()));
            }
            if let Some(sandbox) = &self.labels.sandbox_type {
                gauge.push(Attribute::new("ah.sandbox_type", sandbox.as_str()));
            }
            let cpu_us = current.cpu_time_us.saturating_sub(previous.cpu_time_us);
            self.emitter.record_metric(
                &SESSION_CPU_UTILIZATION,
                cpu_us as f64 / elapsed_us as f64,
                gauge,
            );
        }
        for (direction, bytes) in [
            (
                "read",
                current.read_bytes.saturating_sub(previous.read_bytes),
            ),
            (
                "write",
                current.write_bytes.saturating_sub(previous.write_bytes),
            ),
        ] {
            self.emitter.record_metric(
                &SESSION_IO_BYTES,
                bytes as f64,
                vec![
                    session.clone(),
                    Attribute::new(ATTR_IO_DIRECTION, direction),
                ],
            );
        }
    }

    /// The session's cumulative prevented-halts count.
    pub fn recoveries(&self) -> u64 {
        self.prevented.recoveries()
    }

    /// Stamp the cumulative `ah.anti_halting.recoveries` on the session's
    /// `ah.session` span.
    pub fn stamp_session_span(&self, span: &mut SpanRecord) {
        self.prevented.stamp_session_span(span);
    }
}

/// The token types of one request, in the spec's `gen_ai.token.type`
/// vocabulary. The input categories are disjoint (their sum is the request's
/// input); `input` and `output` are always reported, cache categories only
/// when the request used them.
fn token_types(tokens: &UsageBreakdown) -> Vec<(&'static str, u64)> {
    let mut types = vec![("input", tokens.uncached_input), ("output", tokens.output)];
    for (name, count) in [
        ("cache_read", tokens.cache_read),
        ("cache_write_5m", tokens.cache_write_5m),
        ("cache_write_1h", tokens.cache_write_1h),
        ("cache_write_default", tokens.cache_write_default),
    ] {
        if count > 0 {
            types.push((name, count));
        }
    }
    types
}
