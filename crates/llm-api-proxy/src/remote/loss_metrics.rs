// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unspent Limits Loss on the proxy's exporter (milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`, requirement
//! [LOSS-AREQ1](../../../../specs/Loss-Metrics.md#loss-areq1)).
//!
//! Two counter families:
//!
//! - `ah_llm_proxy_account_unspent_limit_loss_ratio_total{agent,account,window,cause}`:
//!   the share of a limit window left at its reset, in fractions of one
//!   window; `cause` is `expired` (a loss) or `claimed` (a banked-reset claim
//!   ended the window).
//! - `ah_llm_proxy_account_windows_ended_total{agent,account,window,outcome}`:
//!   windows ended, by `loss`, `spent`, `limited`, `unknown` or `unreachable`.
//!
//! Two gauge families (milestone LSM3, [LOSS-AREQ2](../../../../specs/Loss-Metrics.md#loss-areq2))
//! make the share at risk visible while a window still runs, see
//! [`render_at_risk`]:
//!
//! - `ah_llm_proxy_account_unspent_ratio{agent,account,window}`
//! - `ah_llm_proxy_account_hours_to_reset{agent,account,window}`
//!
//! The labels are closed sets and account names (LOSS-INV3): no session id,
//! prompt, model or path can reach them, because [`render_loss`] builds every
//! label from [`ah_credentials::unspent_loss::LossTotals`], which holds none.
//!
//! **Where the numbers come from.** The proxy keeps no limit history of its
//! own: [`LossFeed`] reads the hub's stored history (AL18) through a
//! [`LimitHistorySource`] and runs the detector of
//! `ah_credentials::unspent_loss` over it, so a proxy restart recomputes the
//! same totals (LOSS-INV2). The read is cached for [`REFRESH_INTERVAL_MS`]
//! because a scrape must not become one request per account and window. A
//! history that cannot be read is skipped and logged, and the process
//! [`LossLedger`] keeps every counter from falling because of it.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use ah_credentials::account_health::AccountHealthRecord;
use ah_credentials::unspent_loss::{
    FixedClock, LimitHistorySource, LossLedger, LossTotals, NoStandingSource, StandingSource,
    WindowClass, WindowHistory, detect_windows, fault_spans,
};
use futures::StreamExt as _;

use super::observability::AccountStatus;
use crate::admin::{MetricKind, PrometheusText};

/// How long a computed set of totals is reused before the hub's history is
/// read again.
pub const REFRESH_INTERVAL_MS: i64 = 5 * 60 * 1000;

/// How many history reads run at once.
const READ_CONCURRENCY: usize = 8;

/// The ULL counters at one scrape.
#[derive(Debug, Clone, Default)]
pub struct LossStatus {
    /// What the exporter serves.
    pub totals: LossTotals,
}

/// Everything [`LossFeed::collect`] reads besides the hub's history.
pub struct LossInputs<'a> {
    /// The accounts the proxy knows and the windows it has observed of them.
    pub accounts: &'a [AccountStatus],
    /// The health records, whose episodes are the observed account faults.
    pub health: &'a [AccountHealthRecord],
    /// Now, Unix ms.
    pub now_ms: i64,
}

/// The ULL state of one proxy: where its history comes from, its standing
/// source, the cache of the last computation and the ledger that keeps
/// counters from decreasing.
#[derive(Default)]
pub struct LossFeed {
    source: OnceLock<Arc<dyn LimitHistorySource>>,
    standing: OnceLock<Arc<dyn StandingSource>>,
    ledger: LossLedger,
    cache: tokio::sync::Mutex<Option<(i64, LossTotals)>>,
}

impl std::fmt::Debug for LossFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LossFeed")
            .field("source", &self.source.get().is_some())
            .field("standing", &self.standing.get().is_some())
            .finish()
    }
}

impl LossFeed {
    /// Read the hub's limit history from `source`. Set once; a second call is
    /// ignored and returns `false`.
    pub fn set_history_source(&self, source: Arc<dyn LimitHistorySource>) -> bool {
        self.source.set(source).is_ok()
    }

    /// Take the account standing from `standing` (the Model-Access plan's
    /// account-standing work, MRP16, once it exists). Set once; a second call
    /// is ignored and returns `false`.
    pub fn set_standing_source(&self, standing: Arc<dyn StandingSource>) -> bool {
        self.standing.set(standing).is_ok()
    }

    /// The totals to export at `inputs.now_ms`. Without a history source there
    /// is nothing to count and the families are served empty.
    pub async fn collect(&self, inputs: &LossInputs<'_>) -> LossStatus {
        let Some(source) = self.source.get() else {
            return LossStatus::default();
        };
        let mut cache = self.cache.lock().await;
        if let Some((at, totals)) = cache.as_ref() {
            if inputs.now_ms - *at < REFRESH_INTERVAL_MS {
                return LossStatus {
                    totals: totals.clone(),
                };
            }
        }
        let recomputed = self.recompute(source.as_ref(), inputs).await;
        let totals = self.ledger.absorb(&recomputed);
        *cache = Some((inputs.now_ms, totals.clone()));
        LossStatus { totals }
    }

    async fn recompute(
        &self,
        source: &dyn LimitHistorySource,
        inputs: &LossInputs<'_>,
    ) -> LossTotals {
        let standing: &dyn StandingSource = match self.standing.get() {
            Some(standing) => standing.as_ref(),
            None => &NoStandingSource,
        };
        let faults: BTreeMap<&str, Vec<_>> = inputs
            .health
            .iter()
            .map(|record| {
                (
                    record.account_id.as_str(),
                    fault_spans(record, inputs.now_ms),
                )
            })
            .collect();
        // One read per account-wide window kind the proxy has observed.
        let reads: Vec<(String, String)> = inputs
            .accounts
            .iter()
            .flat_map(|account| {
                // `<agent>:<name>`, the hub's account id (`ah_account_limits::account_id`).
                let id = format!("{}:{}", account.agent, account.account);
                account
                    .windows
                    .iter()
                    .filter(|window| window.scope.is_empty())
                    .map(move |window| (id.clone(), window.window_kind.clone()))
            })
            .collect();
        let clock = FixedClock::new(inputs.now_ms);
        let mut totals = LossTotals::default();
        let mut failed = 0_usize;
        let mut results = futures::stream::iter(reads)
            .map(|(id, kind)| async move {
                let history = source.history(&id, &kind).await;
                (id, kind, history)
            })
            .buffer_unordered(READ_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        // The reads finish in any order; counting in key order keeps the
        // float sums of the loss counter identical from scrape to scrape.
        results.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        for (id, kind, history) in results {
            let history = match history.map_err(|error| format!("{error:#}")).and_then(|history| {
                WindowHistory::from_hub_history(&history).map_err(|error| error.to_string())
            }) {
                Ok(history) => history,
                Err(error) => {
                    failed += 1;
                    tracing::debug!(account = %id, window = %kind, %error, "loss metrics: history not read");
                    continue;
                }
            };
            let mut history = history;
            if let Some(spans) = faults.get(id.as_str()) {
                history.faults.clone_from(spans);
            }
            match detect_windows(&history, standing, &clock) {
                Ok(ended) => ended.iter().for_each(|window| totals.record(window)),
                Err(error) => {
                    failed += 1;
                    tracing::warn!(account = %id, window = %kind, %error, "loss metrics: history rejected");
                }
            }
        }
        if failed > 0 {
            tracing::warn!(
                failed,
                "loss metrics: some limit histories could not be read; their windows are not \
                 counted until the next refresh"
            );
        }
        totals
    }
}

/// Write the two ULL families into `text`.
pub fn render_loss(text: &mut PrometheusText, loss: &LossStatus) {
    text.family(
        "account_unspent_limit_loss_ratio_total",
        MetricKind::Counter,
        "Share of a limit window left unspent when it reset, in fractions of one window, summed \
         over windows that ended with more than 5% unspent and were never limited (cause \
         expired) or that a banked-reset claim ended early (cause claimed). Windows of an \
         account whose standing was not good are not counted (outcome unreachable).",
        loss.totals.ratio_series().map(|(agent, account, window, cause, value)| {
            (
                vec![
                    ("agent", agent.to_string()),
                    ("account", account.to_string()),
                    ("window", window.to_string()),
                    ("cause", cause.to_string()),
                ],
                value,
            )
        }),
    );
    text.family(
        "account_windows_ended_total",
        MetricKind::Counter,
        "Limit windows that ended, by outcome: loss, spent, limited, unknown (no reading in the \
         last six hours) or unreachable (the account's standing was not good at the rollover).",
        loss.totals.ended_series().map(|(agent, account, window, outcome, count)| {
            (
                vec![
                    ("agent", agent.to_string()),
                    ("account", account.to_string()),
                    ("window", window.to_string()),
                    ("outcome", outcome.to_string()),
                ],
                count as f64,
            )
        }),
    );
}

/// The at-risk share as PromQL (LOSS-AREQ2): the unspent share of the windows
/// that are within `N` hours of their reset (here 24), summed per window
/// class, in fractions of one window. `hours > 0` drops windows already past
/// their reset (they report 0 hours and are counted by the loss counter
/// instead); the `and on(...)` keeps a sample only where both gauges exist, so
/// an account without a reading contributes nothing (LOSS-INV1). The recording
/// rule `ah:unspent_at_risk_ratio:24h` and its alert live in infra (LSM6);
/// the exporter takes no `N`.
pub const AT_RISK_PROMQL_24H: &str = "sum by (window) (ah_llm_proxy_account_unspent_ratio \
and on (agent, account, window) \
((ah_llm_proxy_account_hours_to_reset > 0) <= 24))";

/// Seconds-to-hours divisor of the hours gauge.
const MS_PER_HOUR: f64 = 3_600_000.0;

/// Write the two at-risk gauges into `text` (LOSS-AREQ2).
///
/// - `unspent_ratio` is `1 - utilization` of the account-wide window's latest
///   reading, floored at 0 for a window that was exceeded. A window with no
///   reading has **no series** (LOSS-INV1: nothing is invented). It is a
///   share of the window, never tokens or money (LOSS-INV4).
/// - `hours_to_reset` counts down from the window's reset timestamp to
///   `now_ms` (the scrape's clock, injectable through
///   `RemoteStatus::generated_at_ms`) and is 0 once the reset has passed.
///
/// Only the weekly and 5-hour windows are exported: the `window` label folds
/// every other kind into `other` (as the loss counters do), and several
/// windows folded into one label would be duplicate series. Scoped windows
/// (per-model) are skipped, like the loss counters, whose detector reads the
/// account-wide window only. Labels are `agent`, `account`, `window`
/// (LOSS-INV3), two series per account-window.
pub fn render_at_risk(text: &mut PrometheusText, accounts: &[AccountStatus], now_ms: i64) {
    let windows = || {
        accounts.iter().flat_map(|account| {
            account.windows.iter().filter(|window| window.scope.is_empty()).filter_map(
                move |window| match WindowClass::of_kind(&window.window_kind) {
                    WindowClass::Other => None,
                    class => Some((account, window, class)),
                },
            )
        })
    };
    let labels = |account: &AccountStatus, class: WindowClass| {
        vec![
            ("agent", account.agent.clone()),
            ("account", account.account.clone()),
            ("window", class.label().to_string()),
        ]
    };
    text.family(
        "account_unspent_ratio",
        MetricKind::Gauge,
        "Share of the account's limit window still unspent (1 - used share), while the window \
         runs; absent while the account has no reading.",
        windows().filter_map(|(account, window, class)| {
            window
                .utilization
                .filter(|used| used.is_finite())
                .map(|used| (labels(account, class), (1.0 - used).max(0.0)))
        }),
    );
    text.family(
        "account_hours_to_reset",
        MetricKind::Gauge,
        "Hours until the account's limit window resets; 0 once the reset has passed.",
        windows().filter_map(|(account, window, class)| {
            window.reset_at_ms.map(|reset| {
                (
                    labels(account, class),
                    (reset - now_ms).max(0) as f64 / MS_PER_HOUR,
                )
            })
        }),
    );
}
