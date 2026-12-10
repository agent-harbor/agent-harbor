// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Generic event-stream metric processor.
//!
//! Implements the M0 FOUNDATION (processor) deliverable of
//! `milestones/Session-Analytics.milestones.org`: a generic processor that
//! derives counters/series from recorded [`ah_rest_api_contract::SessionEvent`]s.
//! It is deliberately *not* a bespoke pipeline per metric — it is a registry of
//! [`Derivation`]s, each of which inspects one event and emits store writes.
//!
//! The **prevented-halts metric (M1)** is one such derivation, NOT a special
//! case: M1 will register a `PreventedHaltsDerivation` that selects the
//! qualifying objective events (proxy rotation, rate-limit absorb, dispatcher
//! restart, `SessionResumed{deliverer=Manager}`, anti-halting resume-confirmed),
//! deduplicates per its per-source key, and writes `Metric::PreventedHalt`
//! counters. The M0 processor already carries a `SessionResumed`-driven
//! derivation seam so M1 only adds selection + dedup logic, not plumbing. To
//! keep M0 scoped, M0 ships only the *generic* derivations (tokens, models,
//! context occupancy, LLM request counts); the prevented-halts derivation is
//! left for M1.

use crate::store::{AnalyticsStore, Metric, SamplePoint, Scope};
use ah_rest_api_contract::SessionEvent;

/// Static context a derivation needs to attribute a session's events: the
/// session id, its (now persisted) agent `role`, and its (now indexed) project
/// id. `role` and `project` are the axes the context heatmap buckets by.
#[derive(Debug, Clone)]
pub struct SessionContext {
    pub session_id: String,
    /// The persisted loop-driver role (e.g. `implementation`, `research`), if
    /// known. Absent for ad-hoc sessions with no role tag.
    pub role: Option<String>,
    /// The (now indexed) project id the session belongs to, if known.
    pub project_id: Option<String>,
    /// The context-window size in tokens, used to compute occupancy percent.
    /// `None` disables occupancy percent (absolute tokens are still recorded).
    pub context_window_tokens: Option<u64>,
}

impl SessionContext {
    /// Convenience constructor for a bare session with no role/project/window.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            role: None,
            project_id: None,
            context_window_tokens: None,
        }
    }
}

/// A single metric derivation over the event stream. Implementors are pure:
/// given an event and the session context, they write zero or more records to
/// the store. New metrics (including M1's prevented-halts) are added by
/// implementing this trait and registering it — no change to the processor.
pub trait Derivation: Send + Sync {
    /// Human-readable name (for diagnostics / test assertions).
    fn name(&self) -> &'static str;

    /// Inspect one event and write any derived records to `store`.
    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore);
}

/// The generic processor: a registry of derivations replayed over a recorded
/// event stream into an [`AnalyticsStore`] at the session tier.
pub struct MetricProcessor {
    derivations: Vec<Box<dyn Derivation>>,
}

impl Default for MetricProcessor {
    fn default() -> Self {
        Self::with_default_generic_derivations()
    }
}

impl MetricProcessor {
    /// An empty processor (no derivations). Use [`Self::register`] to add them.
    pub fn empty() -> Self {
        Self {
            derivations: Vec::new(),
        }
    }

    /// A processor pre-loaded with the M0 generic derivations (tokens, models,
    /// LLM request counts, context occupancy). M1 adds prevented-halts on top.
    pub fn with_default_generic_derivations() -> Self {
        let mut p = Self::empty();
        p.register(Box::new(TokenAndModelDerivation));
        p.register(Box::new(ContextOccupancyDerivation));
        p
    }

    /// Register an additional derivation.
    pub fn register(&mut self, derivation: Box<dyn Derivation>) {
        self.derivations.push(derivation);
    }

    /// Names of the registered derivations (diagnostics/tests).
    pub fn derivation_names(&self) -> Vec<&'static str> {
        self.derivations.iter().map(|d| d.name()).collect()
    }

    /// Replay a session's recorded events through every derivation, writing the
    /// derived per-session records into `store`.
    pub fn process(
        &self,
        ctx: &SessionContext,
        events: &[SessionEvent],
        store: &mut AnalyticsStore,
    ) {
        for event in events {
            for d in &self.derivations {
                d.observe(ctx, event, store);
            }
        }
    }
}

/// The tokens of one captured LLM request in disjoint billing categories
/// (`ah_llm_cost::UsageBreakdown`, dialect-independent), or `None` when the
/// request reported no usage. The cache categories `TokenAndModelDerivation`
/// stores and the OpenTelemetry bridge's `gen_ai.client.token.usage`
/// (`crate::otel`) both come from here, so they cannot disagree.
pub fn llm_request_tokens(
    request: &ah_rest_api_contract::SessionLlmRequestEvent,
) -> Option<ah_llm_cost::UsageBreakdown> {
    let usage = request.usage.as_ref()?;
    Some(ah_llm_cost::UsageBreakdown::from_usage(
        &ah_domain_types::TokenUsage::from(usage.as_ref()),
    ))
}

/// Derives token totals (by direction) and per-model request counts from
/// `LlmRequest` and `TurnComplete` events. Tokens and models-used are the
/// "Ready" metrics in the feasibility table.
struct TokenAndModelDerivation;

impl Derivation for TokenAndModelDerivation {
    fn name(&self) -> &'static str {
        "tokens_and_models"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        let scope = Scope::Session(ctx.session_id.clone());
        match event {
            SessionEvent::TurnComplete(e) => {
                if e.input_tokens > 0 {
                    store.add_counter(scope.clone(), Metric::Tokens, "input", e.input_tokens);
                }
                if e.output_tokens > 0 {
                    store.add_counter(scope, Metric::Tokens, "output", e.output_tokens);
                }
            }
            SessionEvent::LlmRequest(e) => {
                let model = String::from_utf8_lossy(&e.model).to_string();
                store.add_counter(
                    scope.clone(),
                    Metric::ModelRequests,
                    format!("model={model}"),
                    1,
                );
                if let Some(usage) = &e.usage {
                    if let Some(t) = usage.input_tokens {
                        store.add_counter(scope.clone(), Metric::Tokens, "input", t);
                    }
                    if let Some(t) = usage.output_tokens {
                        store.add_counter(scope.clone(), Metric::Tokens, "output", t);
                    }
                    if let Some(t) = usage.input_cached_tokens {
                        store.add_counter(scope.clone(), Metric::Tokens, "cached", t);
                    }
                    // EP14: cache reads and writes by lifetime tier, in every
                    // provider's convention. `cached` above stays as it was (the
                    // OpenAI-style read count) for existing readers; these are
                    // the dialect-independent billing categories.
                    let breakdown = llm_request_tokens(e).unwrap_or_default();
                    for (bucket, tokens) in [
                        ("cache_read", breakdown.cache_read),
                        ("cache_write_5m", breakdown.cache_write_5m),
                        ("cache_write_1h", breakdown.cache_write_1h),
                        ("cache_write_default", breakdown.cache_write_default),
                    ] {
                        if tokens > 0 {
                            store.add_counter(scope.clone(), Metric::Tokens, bucket, tokens);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Historizes context-window occupancy from `TurnComplete` (live-only today),
/// tagged by the persisted role and project. Occupancy percent needs the window
/// size; absolute tokens are always recorded.
struct ContextOccupancyDerivation;

impl Derivation for ContextOccupancyDerivation {
    fn name(&self) -> &'static str {
        "context_occupancy"
    }

    fn observe(&self, ctx: &SessionContext, event: &SessionEvent, store: &mut AnalyticsStore) {
        if let SessionEvent::TurnComplete(e) = event {
            // Occupancy at end of a turn: input tokens are the resident context.
            let resident = e.input_tokens;
            let occupancy = match ctx.context_window_tokens {
                Some(window) if window > 0 => resident as f64 / window as f64,
                _ => resident as f64, // absolute tokens when window unknown
            };
            let role = ctx.role.clone().unwrap_or_else(|| "unknown".to_string());
            let bucket = match &ctx.project_id {
                Some(p) => format!("role={role};project={p}"),
                None => format!("role={role}"),
            };
            store.add_sample(SamplePoint {
                scope: Scope::Session(ctx.session_id.clone()),
                metric: Metric::ContextOccupancy,
                bucket,
                // `SamplePoint` times are Unix seconds; the event may carry
                // milliseconds (current producers) or seconds (old builds).
                timestamp: crate::activity::event_timestamp_ms(e.timestamp) / 1_000,
                value: occupancy,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionEvent, TokenUsage, TokenUsageSource};

    fn usage(input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            source: TokenUsageSource::ProviderReported,
            input_tokens: Some(input),
            output_tokens: Some(output),
            total_tokens: Some(input + output),
            ..TokenUsage::default()
        }
    }

    fn turn_complete(input: u64, output: u64, ts: u64) -> SessionEvent {
        SessionEvent::TurnComplete(ah_rest_api_contract::SessionTurnCompleteEvent {
            stop_reason: b"end_turn".to_vec(),
            input_tokens: input,
            output_tokens: output,
            timestamp: ts,
        })
    }

    fn llm_request(model: &str, input: u64, output: u64, ts: u64) -> SessionEvent {
        SessionEvent::LlmRequest(ah_rest_api_contract::SessionLlmRequestEvent {
            model: model.as_bytes().to_vec(),
            message_count: 3,
            response_summary: b"...".to_vec(),
            has_tool_calls: false,
            usage: Some(usage(input, output).into()),
            serving_credential_account: None,
            is_session_tied: true,
            timestamp: ts,
            capture: None,
        })
    }

    #[test]
    fn tokens_and_models_derived() {
        let processor = MetricProcessor::with_default_generic_derivations();
        let ctx = SessionContext::new("s1");
        let events = vec![
            llm_request("claude-opus", 100, 20, 1),
            llm_request("claude-opus", 200, 40, 2),
            turn_complete(300, 60, 3),
        ];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        let scope = Scope::Session("s1".into());
        // 100+200 (from llm) + 300 (from turn) = 600 input
        assert_eq!(store.counter(&scope, &Metric::Tokens, "input"), 600);
        assert_eq!(store.counter(&scope, &Metric::Tokens, "output"), 120);
        assert_eq!(
            store.counter(&scope, &Metric::ModelRequests, "model=claude-opus"),
            2
        );
    }

    #[test]
    fn context_occupancy_bucketed_by_role_and_project() {
        let processor = MetricProcessor::with_default_generic_derivations();
        let ctx = SessionContext {
            session_id: "s1".into(),
            role: Some("implementation".into()),
            project_id: Some("proj-a".into()),
            context_window_tokens: Some(1000),
        };
        let events = vec![turn_complete(500, 10, 7)];
        let mut store = AnalyticsStore::new();
        processor.process(&ctx, &events, &mut store);
        let sample = store.samples().next().expect("one occupancy sample");
        assert_eq!(sample.metric, Metric::ContextOccupancy);
        assert_eq!(sample.bucket, "role=implementation;project=proj-a");
        assert_eq!(sample.value, 0.5);
        assert_eq!(sample.timestamp, 7);
    }

    #[test]
    fn context_occupancy_sample_time_is_seconds_for_millisecond_events() {
        // A turn stamped in milliseconds (current producers) is sampled at the
        // same Unix second as one stamped in seconds (older builds), so the
        // heatmap's time buckets do not scatter it a thousand times later.
        let processor = MetricProcessor::with_default_generic_derivations();
        let ctx = SessionContext::new("s1");
        let mut store = AnalyticsStore::new();
        processor.process(
            &ctx,
            &[
                turn_complete(5, 1, 1_700_000_000_250),
                turn_complete(5, 1, 1_700_000_000),
            ],
            &mut store,
        );
        let times: Vec<u64> = store
            .samples()
            .filter(|s| s.metric == Metric::ContextOccupancy)
            .map(|s| s.timestamp)
            .collect();
        assert_eq!(times, vec![1_700_000_000, 1_700_000_000]);
    }

    #[test]
    fn extra_derivation_registers_without_touching_processor() {
        // Proves the M1 plug-in seam: a new derivation is added by registration.
        struct Counting;
        impl Derivation for Counting {
            fn name(&self) -> &'static str {
                "test_counting"
            }
            fn observe(&self, ctx: &SessionContext, _e: &SessionEvent, store: &mut AnalyticsStore) {
                store.add_counter(
                    Scope::Session(ctx.session_id.clone()),
                    Metric::PreventedHalt,
                    "kind=test",
                    1,
                );
            }
        }
        let mut processor = MetricProcessor::empty();
        processor.register(Box::new(Counting));
        assert_eq!(processor.derivation_names(), vec!["test_counting"]);
    }
}
