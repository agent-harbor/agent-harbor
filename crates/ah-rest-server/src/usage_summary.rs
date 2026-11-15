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
//! cost and the spending rate, `occupancy` for `N% ctx`. It holds no price,
//! ledger or occupancy rule of its own, so the figures equal the TUI's for
//! the same records.
//!
//! [`SummaryStreamer`] decides *when* a stream sends a frame (the coalescing
//! rules of the spec). It reads a stream of the session's events, never
//! writes one: a summary is derived at the moment it is sent and is never
//! published on the session's event broadcaster, passed to the
//! `AhrEventWriterRegistry` or kept in any store. Both types are free of
//! HTTP, so a library consumer can drive them directly.

use std::time::Duration;

use ah_llm_cost::PriceTable;
use ah_llm_cost::live_usage::UsageLedger;
use ah_llm_cost::occupancy::{self, WindowBasis};
use ah_llm_cost::session_cost::{CostChoice, CostPair, RealCostBasis, SessionCost};
use ah_llm_usage::LedgerExt as _;
use ah_rest_api_contract::{
    SessionEvent, SessionUsageCompaction, SessionUsageContext, SessionUsageContextWindow,
    SessionUsageCost, SessionUsageCostByBasis, SessionUsageCostByKind, SessionUsageCostRow,
    SessionUsageRate, SessionUsageRateHistory, SessionUsageSummary,
    USAGE_SUMMARY_RATE_WINDOW_MINUTES,
};
use futures::StreamExt as _;
use futures::stream::BoxStream;
use tokio::time::Instant;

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
        let cost = SessionCost::from_ledger(&self.ledger, table);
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
    let normalized = |summary: &SessionUsageSummary| {
        let mut copy = summary.clone();
        copy.as_of_ms = 0;
        let history = &mut copy.rate.history;
        history.api_equivalent_micro_usd_per_hour =
            without_trailing_empty(&history.api_equivalent_micro_usd_per_hour).to_vec();
        history.real_micro_usd_per_hour =
            without_trailing_empty(&history.real_micro_usd_per_hour).to_vec();
        copy
    };
    normalized(left) == normalized(right)
}

/// The wall clock in Unix milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What a [`SummaryStreamer`] hands its transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsageSummaryFrame {
    /// A complete summary: the client's whole state.
    Summary(Box<SessionUsageSummary>),
    /// The final frame of a finished session; the response closes after it.
    End,
}

enum Phase {
    First,
    Running,
    /// The final `summary` was sent; `end` is next.
    Ending,
    Done,
}

/// The frames of one usage-summary stream, under the coalescing rules of
/// API.md § The usage-summary stream:
///
/// - the first frame is a `summary`, at once;
/// - a change is a difference from the last frame sent in any field but
///   `asOfMs`; the summary is recomputed when a record is counted and, while
///   either rate is not zero, every [`SUMMARY_INTERVAL`]; once both rates are
///   zero nothing is recomputed until the next record;
/// - at most one `summary` per [`SUMMARY_INTERVAL`]: a change found inside it
///   is sent when it ends with the figures of that moment, so the latest wins
///   and none is queued;
/// - a session in a terminal status gets `end` after its final `summary`.
pub struct SummaryStreamer {
    session_id: String,
    state: UsageSummaryState,
    /// The session's events as they happen, read-only: the stream is never
    /// a writer of them.
    sources: Option<BoxStream<'static, SessionEvent>>,
    sources_done: bool,
    price_table: &'static PriceTable,
    phase: Phase,
    last_sent: Option<SessionUsageSummary>,
    last_sent_at: Instant,
    last_check: Instant,
    /// A record was counted since the last computation.
    dirty: bool,
    /// The last computation found a rate that is not zero.
    ticking: bool,
}

impl SummaryStreamer {
    /// A stream of `session_id` starting from `state` (the records the caller
    /// may read now) and following `sources` (`None`: nothing will be
    /// followed). `price_table` prices the records.
    pub fn new(
        session_id: impl Into<String>,
        state: UsageSummaryState,
        sources: Option<BoxStream<'static, SessionEvent>>,
        price_table: &'static PriceTable,
    ) -> Self {
        let now = Instant::now();
        Self {
            session_id: session_id.into(),
            state,
            sources,
            sources_done: false,
            price_table,
            phase: Phase::First,
            last_sent: None,
            last_sent_at: now,
            last_check: now,
            dirty: false,
            ticking: false,
        }
    }

    fn compute(&mut self) -> SessionUsageSummary {
        let summary = self.state.summary(&self.session_id, now_ms(), self.price_table);
        self.last_check = Instant::now();
        self.ticking = rate_is_running(&summary);
        self.dirty = false;
        summary
    }

    fn sent(&mut self, summary: &SessionUsageSummary) -> UsageSummaryFrame {
        self.last_sent = Some(summary.clone());
        self.last_sent_at = Instant::now();
        self.phase = if self.state.ended() {
            Phase::Ending
        } else {
            Phase::Running
        };
        UsageSummaryFrame::Summary(Box::new(summary.clone()))
    }

    /// When the next computation is due, if one is.
    fn due(&self) -> Option<Instant> {
        let not_before = self.last_sent_at + SUMMARY_INTERVAL;
        if self.dirty {
            Some(not_before)
        } else if self.ticking {
            Some((self.last_check + SUMMARY_INTERVAL).max(not_before))
        } else {
            None
        }
    }

    /// The next frame; `None` when the response is to close (after `end`, or
    /// when everything the stream followed ended without the session ending,
    /// as when a remote proxy's binding was removed: the client reconnects
    /// and is admitted afresh, or refused).
    pub async fn next_frame(&mut self) -> Option<UsageSummaryFrame> {
        match self.phase {
            Phase::First => {
                let summary = self.compute();
                return Some(self.sent(&summary));
            }
            Phase::Ending => {
                self.phase = Phase::Done;
                return Some(UsageSummaryFrame::End);
            }
            Phase::Done => return None,
            Phase::Running => {}
        }
        loop {
            let due = self.due();
            let following = self.sources.is_some() && !self.sources_done;
            if !following && due.is_none() {
                // Nothing can change the summary any more. A stream that
                // followed something which has ended closes; one that never
                // had a source stays open (its keep-alive tells it is alive).
                if self.sources.is_some() {
                    self.phase = Phase::Done;
                    return None;
                }
                futures::future::pending::<()>().await;
            }
            tokio::select! {
                event = async {
                    match self.sources.as_mut() {
                        Some(sources) => sources.next().await,
                        None => futures::future::pending().await,
                    }
                }, if following => match event {
                    Some(event) => {
                        if self.state.fold(&event) {
                            self.dirty = true;
                        }
                    }
                    None => self.sources_done = true,
                },
                () = async {
                    match due {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => futures::future::pending().await,
                    }
                }, if due.is_some() => {
                    let summary = self.compute();
                    let changed = self
                        .last_sent
                        .as_ref()
                        .is_none_or(|sent| !same_figures(sent, &summary));
                    if changed {
                        return Some(self.sent(&summary));
                    }
                    if self.state.ended() {
                        self.phase = Phase::Done;
                        return Some(UsageSummaryFrame::End);
                    }
                }
            }
        }
    }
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
