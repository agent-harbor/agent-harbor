// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's usage summary and the coalescing of its stream
//! (`specs/REST-Service/API.md` § "Session Usage Summary" and "The
//! usage-summary stream"; `specs/LLM-Request-Capture.md` LRC-AREQ2 and
//! LRC-AREQ3; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! [`UsageSummaryState`] folds the usage records a caller may read into one
//! [`UsageLedger`] (each request id once) and builds the wire
//! [`SessionUsageSummary`] from it with `ah_llm_cost`: [`SessionCost`] for the
//! cost and the spending rate, `occupancy` for `N% ctx`. A subscription
//! request's real cost is the plan cost of its account's estimate, from the
//! organization's plan-worth listing ([`UsageSummaryState::set_plan_estimates`],
//! converted by `ah_llm_usage::plan_estimates` as the TUI converts it). It
//! holds no price, ledger or occupancy rule of its own, so the figures equal
//! the TUI's for the same records and the same listing.
//!
//! The frames of the watch streams (`crate::watch`) decide when a figure is
//! sent. A summary is derived at the moment it is sent and is never published
//! on the session's event broadcaster, passed to the `AhrEventWriterRegistry`
//! or kept in any store. This module is free of HTTP.

use std::time::Duration;

use ah_llm_cost::PriceTable;
use ah_llm_cost::live_usage::UsageLedger;
use ah_llm_cost::occupancy::{self, WindowBasis};
use ah_llm_cost::session_cost::{CostChoice, CostPair, PlanEstimates, RealCostBasis, SessionCost};
use ah_llm_usage::LedgerExt as _;
use ah_rest_api_contract::{
    SessionEvent, SessionListCost, SessionUsageCompaction, SessionUsageContext,
    SessionUsageContextWindow, SessionUsageCost, SessionUsageCostByBasis, SessionUsageCostByKind,
    SessionUsageCostRow, SessionUsageRate, SessionUsageRateHistory, SessionUsageSummary,
    USAGE_SUMMARY_RATE_WINDOW_MINUTES,
};

/// At most one `summary` frame per this interval per stream, and the
/// recomputation period while a rate is not zero (API.md § The usage-summary
/// stream). Fixed by the contract, not a setting.
pub const SUMMARY_INTERVAL: Duration = Duration::from_secs(2);

/// The default keep-alive period of the stream, milliseconds
/// ([`crate::config::ServerConfig::usage_summary_keep_alive_millis`]).
pub const DEFAULT_KEEP_ALIVE_MILLIS: u32 = 15_000;

/// Millionths of a dollar of `usd`, rounded; a figure that is not finite or
/// is negative reads as 0.
pub fn micro_usd(usd: f64) -> u64 {
    let micro = (usd * 1_000_000.0).round();
    if micro.is_finite() && micro > 0.0 {
        // `as` saturates at `u64::MAX`.
        micro as u64
    } else {
        0
    }
}

fn row(key: &str, pair: &CostPair) -> SessionUsageCostRow {
    SessionUsageCostRow {
        key: key.to_string(),
        api_equivalent_micro_usd: micro_usd(pair.api_equivalent),
        real_micro_usd: micro_usd(pair.real),
        requests: pair.requests as u64,
    }
}

fn window_source(basis: WindowBasis) -> &'static str {
    match basis {
        WindowBasis::Record => "record",
        WindowBasis::Catalog => "catalog",
        WindowBasis::OneMillionVariant => "one-million-variant",
        WindowBasis::Default => "default",
    }
}

/// The usage records a caller may read, folded once each, and whether the
/// session's usage source was announced or its status is terminal.
#[derive(Debug, Clone, Default)]
pub struct UsageSummaryState {
    ledger: UsageLedger,
    /// A remote proxy announced the session (its usage records are bound to
    /// the caller) although it may have posted no record yet.
    announced: bool,
    ended: bool,
    /// The plan-cost estimates subscription requests are priced with.
    plans: PlanEstimates,
}

impl UsageSummaryState {
    /// An empty state: no records, no source, not ended.
    pub fn new() -> Self {
        Self::default()
    }

    /// Declare that a usage source is attached though no record has arrived
    /// (a remote proxy announced the session).
    pub fn announce(&mut self) {
        self.announced = true;
    }

    /// Price subscription requests with `plans` (the organization's
    /// plan-worth listing); without them a subscription request has no real
    /// cost.
    pub fn set_plan_estimates(&mut self, plans: PlanEstimates) {
        self.plans = plans;
    }

    /// Whether some request folded so far was served on a subscription plan,
    /// the only kind whose real cost needs the plan-cost estimates
    /// ([`RealCostBasis::of`]).
    pub fn has_subscription_requests(&self) -> bool {
        self.ledger
            .records()
            .iter()
            .any(|record| RealCostBasis::of(record) == RealCostBasis::PlanWithoutEstimate)
    }

    /// Whether the session reached a terminal status.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Count `event` if it is a usage record, or note a terminal status.
    /// Returns whether it changed what a summary shows or when the stream
    /// ends (a request counted for the first time, a better record of one
    /// counted, a gap marker, a terminal status); a replayed record changes
    /// nothing.
    pub fn fold(&mut self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::LlmUsage(record) => self.ledger.ingest_event(record).changed(),
            SessionEvent::Status(status) if status.status.is_terminal() => {
                let changed = !self.ended;
                self.ended = true;
                changed
            }
            _ => false,
        }
    }

    /// Whether a usage source is attached: the session has usage records (or
    /// a gap marker in their place) or a remote proxy announced it.
    pub fn usage_source(&self) -> bool {
        self.announced || !self.ledger.is_empty() || self.ledger.gaps() > 0
    }

    /// The summary at `now_ms`, with `table`'s prices.
    pub fn summary(
        &self,
        session_id: &str,
        now_ms: u64,
        table: &PriceTable,
    ) -> SessionUsageSummary {
        let cost = SessionCost::from_ledger_with_plans(&self.ledger, table, &self.plans);
        let totals = cost.totals();
        let by_kind = cost.by_kind();
        let basis = |wanted: RealCostBasis| {
            cost.by_basis().get(&wanted).copied().unwrap_or_default() as u64
        };
        let window = USAGE_SUMMARY_RATE_WINDOW_MINUTES;
        let rate_of = |choice| micro_usd(cost.rate_per_hour(choice, now_ms, window, None));
        let history_of = |choice| -> Vec<u64> {
            cost.rate_history(choice, now_ms, None).into_iter().map(micro_usd).collect()
        };
        let compactions = occupancy::compactions(&self.ledger, table);
        let context = occupancy::context_occupancy(&self.ledger, table).map(|occupied| {
            let breakdown = occupied.breakdown;
            SessionUsageContext {
                request_id: occupied.request_id,
                model: occupied.model,
                percent: occupied.percent,
                tokens: occupied.tokens,
                window: SessionUsageContextWindow {
                    tokens: occupied.window.tokens,
                    source: window_source(occupied.window.basis).to_string(),
                },
                estimated: occupied.estimated,
                uncached_input_tokens: breakdown.uncached_input,
                cache_read_tokens: breakdown.cache_read,
                cache_write5m_tokens: breakdown.cache_write_5m,
                cache_write1h_tokens: breakdown.cache_write_1h,
                cache_write_default_tokens: breakdown.cache_write_default,
                output_tokens: breakdown.output,
                // The TUI's shares: each part over the occupied tokens (its `share`).
                cache_read_percent: occupancy::occupancy_percent(
                    breakdown.cache_read,
                    occupied.tokens,
                ),
                cache_write_percent: occupancy::occupancy_percent(
                    breakdown.cache_write(),
                    occupied.tokens,
                ),
                uncached_input_percent: occupancy::occupancy_percent(
                    breakdown.uncached_input,
                    occupied.tokens,
                ),
                output_percent: occupancy::occupancy_percent(breakdown.output, occupied.tokens),
                compactions: compactions
                    .iter()
                    .map(|compaction| SessionUsageCompaction {
                        request_id: compaction.request_id.clone(),
                        completed_at_ms: compaction.completed_at_ms,
                        before_percent: compaction.before.as_ref().map(|c| c.percent),
                        after_percent: compaction.after.as_ref().map(|c| c.percent),
                    })
                    .collect(),
            }
        });
        SessionUsageSummary {
            session_id: session_id.to_string(),
            as_of_ms: now_ms,
            usage_source: self.usage_source(),
            requests: self.ledger.len() as u64,
            partial: cost.partial(),
            estimated: cost.estimated(),
            unpriced_requests: cost.unpriced() as u64,
            price_table_version: table.version.clone(),
            cost: SessionUsageCost {
                api_equivalent_micro_usd: micro_usd(totals.api_equivalent),
                real_micro_usd: micro_usd(totals.real),
                real_approximate: cost.total(CostChoice::Real).approximate,
                requests_without_real: totals.without_real as u64,
                provider_reported_micro_usd: micro_usd(cost.provider_reported()),
                // The server holds no cost of the sessions a conversation
                // continues, so no lineage is stated.
                lineage: None,
                by_model: cost.by_model().iter().map(|(key, pair)| row(key, pair)).collect(),
                by_role: cost.by_role().iter().map(|(key, pair)| row(key, pair)).collect(),
                by_account: cost.by_account().iter().map(|(key, pair)| row(key, pair)).collect(),
                by_kind: SessionUsageCostByKind {
                    uncached_input: micro_usd(by_kind.uncached_input),
                    cache_read: micro_usd(by_kind.cache_read),
                    cache_write5m: micro_usd(by_kind.cache_write_5m),
                    cache_write1h: micro_usd(by_kind.cache_write_1h),
                    cache_write_default: micro_usd(by_kind.cache_write_default),
                    output: micro_usd(by_kind.output),
                    web_search: micro_usd(by_kind.web_search),
                },
                by_basis: SessionUsageCostByBasis {
                    api_key: basis(RealCostBasis::ApiKey),
                    plan_without_estimate: basis(RealCostBasis::PlanWithoutEstimate),
                    unknown: basis(RealCostBasis::Unknown),
                    plan_estimate: basis(RealCostBasis::PlanEstimate),
                },
            },
            rate: SessionUsageRate {
                window_minutes: window,
                api_equivalent_micro_usd_per_hour: rate_of(CostChoice::ApiEquivalent),
                real_micro_usd_per_hour: rate_of(CostChoice::Real),
                history: SessionUsageRateHistory {
                    api_equivalent_micro_usd_per_hour: history_of(CostChoice::ApiEquivalent),
                    real_micro_usd_per_hour: history_of(CostChoice::Real),
                },
            },
            context,
        }
    }
}

/// The compact cost figure of `summary`: the `cost` of a list item and of a
/// card (`SessionListCost`, `specs/REST-Service/API.md` § list sessions). Absent
/// when no usage source is attached, so a client shows no chip. The three
/// figures are the summary's own, never a second calculation.
pub fn list_cost(summary: &SessionUsageSummary) -> Option<SessionListCost> {
    // The figures are plain copies, so building them eagerly costs nothing.
    summary.usage_source.then_some(SessionListCost {
        api_equivalent_micro_usd: summary.cost.api_equivalent_micro_usd,
        real_micro_usd: summary.cost.real_micro_usd,
        real_approximate: summary.cost.real_approximate,
    })
}

/// Whether a rate is not zero in `summary`, the condition under which the
/// stream recomputes every [`SUMMARY_INTERVAL`].
pub fn rate_is_running(summary: &SessionUsageSummary) -> bool {
    summary.rate.api_equivalent_micro_usd_per_hour != 0 || summary.rate.real_micro_usd_per_hour != 0
}

/// `history` without its trailing empty buckets: a new minute's empty bucket
/// is not a change (API.md § The usage-summary stream).
fn without_trailing_empty(history: &[u64]) -> &[u64] {
    let end = history.iter().rposition(|value| *value != 0).map_or(0, |last| last + 1);
    &history[..end]
}

/// Whether two summaries carry the same figures: every field but `asOfMs`
/// equal, a history's trailing empty buckets not counting. A frame whose
/// figures equal the last one sent is not sent.
pub fn same_figures(left: &SessionUsageSummary, right: &SessionUsageSummary) -> bool {
    normalized_figures(left) == normalized_figures(right)
}

/// `summary` with `asOfMs` zeroed and each rate history's trailing empty
/// buckets dropped: the form in which two summaries are compared
/// ([`same_figures`]), and the form a watch stream's detail frame diffs.
pub fn normalized_figures(summary: &SessionUsageSummary) -> SessionUsageSummary {
    let mut copy = summary.clone();
    copy.as_of_ms = 0;
    let history = &mut copy.rate.history;
    history.api_equivalent_micro_usd_per_hour =
        without_trailing_empty(&history.api_equivalent_micro_usd_per_hour).to_vec();
    history.real_micro_usd_per_hour =
        without_trailing_empty(&history.real_micro_usd_per_hour).to_vec();
    copy
}

/// The wall clock in Unix milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    //! The pieces that need no server: the rounding and the change rule.

    use super::*;

    #[test]
    fn micro_usd_rounds_and_clamps() {
        assert_eq!(micro_usd(4.21), 4_210_000);
        assert_eq!(micro_usd(0.000_000_4), 0);
        assert_eq!(micro_usd(0.000_000_6), 1);
        assert_eq!(micro_usd(-1.0), 0);
        assert_eq!(micro_usd(f64::NAN), 0);
        assert_eq!(micro_usd(f64::INFINITY), 0);
    }

    /// A usage record that carries its own context window is measured against
    /// it, and the summary says so (`window.source` `record`); one that does
    /// not falls back to the price table's.
    #[test]
    fn the_window_of_a_record_that_carries_one_is_the_records() {
        use ah_rest_api_contract::{SessionLlmUsageEvent, TokenUsage};
        let table = PriceTable::builtin().expect("table");
        let event = |id: &str, window: Option<u64>| {
            SessionEvent::LlmUsage(SessionLlmUsageEvent {
                request_id: id.as_bytes().to_vec(),
                role: b"main".to_vec(),
                model: b"claude-opus-5-5".to_vec(),
                usage: Some(std::sync::Arc::new(TokenUsage {
                    input_tokens: Some(1_000),
                    output_tokens: Some(10),
                    ..TokenUsage::default()
                })),
                context_window_tokens: window,
                completed_at_ms: 1,
                ..Default::default()
            })
        };
        let window_of = |window: Option<u64>| {
            let mut state = UsageSummaryState::new();
            state.fold(&event("req_w", window));
            let context = state.summary("s", 2, &table).context.expect("context");
            (context.window.tokens, context.window.source)
        };
        assert_eq!(window_of(Some(200_000)), (200_000, "record".to_string()));
        let (tokens, source) = window_of(None);
        assert_ne!(source, "record");
        assert!(tokens > 0);
    }

    /// A subscription request on a priced plan is counted in the
    /// `planEstimate` bucket and has a real cost; without the estimates it is
    /// `planWithoutEstimate` and the real figure is `~`.
    #[test]
    fn a_priced_plan_request_is_in_the_plan_estimate_bucket() {
        use ah_llm_cost::session_cost::{EstimateState, PlanEstimate, PlanSeries};
        use ah_rest_api_contract::{SessionLlmUsageEvent, TokenUsage};
        let table = PriceTable::builtin().expect("table");
        let event = SessionEvent::LlmUsage(SessionLlmUsageEvent {
            request_id: b"req_plan".to_vec(),
            role: b"main".to_vec(),
            model: b"claude-opus-5-5".to_vec(),
            usage: Some(std::sync::Arc::new(TokenUsage {
                input_tokens: Some(0),
                output_tokens: Some(1_000_000),
                ..TokenUsage::default()
            })),
            source: b"remote-proxy".to_vec(),
            account: Some(b"claude:work".to_vec()),
            window_headers: Some(
                br#"{"anthropic-ratelimit-unified-7d-utilization":"0.2"}"#.to_vec(),
            ),
            completed_at_ms: 1,
            ..Default::default()
        });
        let mut state = UsageSummaryState::new();
        assert!(!state.has_subscription_requests(), "nothing folded yet");
        state.fold(&event);
        assert!(
            state.has_subscription_requests(),
            "a record with the plan's window headers was served on a plan"
        );
        let before = state.summary("s", 2, &table).cost;
        assert_eq!(
            (
                before.by_basis.plan_without_estimate,
                before.by_basis.plan_estimate
            ),
            (1, 0)
        );
        assert!(before.real_approximate);
        assert_eq!(before.real_micro_usd, 20_000_000);

        let mut plans = PlanEstimates::default();
        plans.insert(
            PlanSeries {
                account: "claude:work".into(),
                class: "opus".into(),
                mode: "standard".into(),
            },
            PlanEstimate {
                plan: "claude-max".into(),
                window: "weekly".into(),
                k_usd: 800.0,
                k_interval_90_usd: (500.0, 1_300.0),
                price_per_window_usd: 25.0,
                state: EstimateState::Prior,
                unrescaled: true,
                assumed_tier: false,
            },
        );
        state.set_plan_estimates(plans);
        let after = state.summary("s", 2, &table).cost;
        assert_eq!(
            (
                after.by_basis.plan_without_estimate,
                after.by_basis.plan_estimate
            ),
            (0, 1)
        );
        assert!(!after.real_approximate);
        assert_eq!(after.requests_without_real, 0);
        // $20 of API-equivalent over K = 800, times $25 a window.
        assert_eq!(after.real_micro_usd, 625_000);
        assert_eq!(after.api_equivalent_micro_usd, 20_000_000);
    }

    #[test]
    fn a_new_empty_history_bucket_alone_is_not_a_change() {
        let table = PriceTable::builtin().expect("table");
        let state = UsageSummaryState::new();
        let mut earlier = state.summary("s", 1, &table);
        earlier.rate.history.real_micro_usd_per_hour = vec![0, 5];
        let mut later = earlier.clone();
        later.as_of_ms = 60_001;
        later.rate.history.real_micro_usd_per_hour = vec![0, 5, 0];
        assert!(same_figures(&earlier, &later));
        later.rate.history.real_micro_usd_per_hour = vec![0, 5, 1];
        assert!(!same_figures(&earlier, &later));
    }
}
