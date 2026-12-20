// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rollover detector of Unspent Limits Loss (ULL), milestone LSM2 of
//! `milestones/2026-11-15-Loss-Metrics.milestones.org`, requirement
//! [LOSS-AREQ1](../../../specs/Loss-Metrics.md#loss-areq1).
//!
//! A limit window resets and the quota left in it is gone. This module finds
//! the windows that have ended in an account's limit history and says, for
//! each one, how it ended:
//!
//! | Outcome       | Meaning                                                                    |
//! | ------------- | -------------------------------------------------------------------------- |
//! | `loss`        | more than [`LOSS_THRESHOLD`] unspent and no limit recorded in the window   |
//! | `spent`       | at most [`LOSS_THRESHOLD`] unspent (or ended by a claim: not a loss)       |
//! | `limited`     | a limit was recorded in the window                                         |
//! | `unknown`     | no reading in the last [`READING_FRESHNESS_MS`] before the end (LOSS-INV1) |
//! | `unreachable` | the account's standing was not good at the rollover (LOSS-INV5)            |
//!
//! # Where the numbers come from
//!
//! The detector is a **pure function of a window history** ([`WindowHistory`])
//! and of two injected inputs: a [`Clock`] and a [`StandingSource`]. It keeps
//! no state and reads no global, so a proxy or hub restart recomputes exactly
//! the same totals from the hub's stored limit history (LOSS-INV2,
//! `specs/Account-Limits-Dashboard.md` AL18; a test rebuilds the history and
//! compares). The same function serves the live exporter (history from the hub
//! database, see [`LimitHistorySource`]), `ah credentials status`
//! ([`last_ended_window`]) and the EWS2 backtest over the recorded fixture
//! (`replay::Recording::loss_history`, which reuses [`RESET_TOLERANCE_MS`]).
//!
//! # Counters never decrease
//!
//! [`LossTotals`] is a function of the history the hub still holds, and the
//! hub prunes history (AL18). A window pruned away would lower a recomputed
//! total, so the process-lifetime [`LossLedger`] keeps the per-series maximum:
//! within one process a counter never decreases. Across a restart the counter
//! is recomputed from the retained history, which Prometheus reads as a counter
//! reset (`rate()` and `increase()` handle it).
//!
//! # Standing
//!
//! The account-standing work of the Model-Access plan (MRP16) is not in the
//! code yet (see the LSM2 section of the milestone plan for what was found).
//! The detector therefore takes the standing as an input,
//! [`StandingSource`]. With no source ([`NoStandingSource`]) it falls back to
//! the rule of LOSS-AREQ1: a window is unreachable when the account was held
//! back by an account fault (an observed 403 account-suspended, health
//! `second_channel` confirmed) at the rollover ([`FaultSpan`]).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use ah_rest_api_contract::AccountLimitHistory;
use futures_util::future::BoxFuture;

/// A window is a loss when more than this share of it is unspent (decision
/// LD-1 of `specs/Loss-Metrics.md`).
pub const LOSS_THRESHOLD: f64 = 0.05;

/// The newest reading of a window must be at most this old at the end of the
/// window, else the window is `unknown` (six hours, LOSS-AREQ1, LOSS-INV1).
pub const READING_FRESHNESS_MS: i64 = 6 * 60 * 60 * 1000;

/// Two reset times closer than this are the same window: a provider may report
/// the same reset a few seconds apart. It is the tolerance of the EWS2 reader
/// (`replay::RESET_TOLERANCE_SECONDS`, which derives from this constant) so
/// both group windows alike.
pub const RESET_TOLERANCE_MS: i64 = 300_000;

/// The most series the ULL families may export (LOSS-INV3).
pub const MAX_SERIES: usize = 1000;

/// Float slack when comparing a share with [`LOSS_THRESHOLD`]: `1 - 0.95` is
/// `0.05000000000000004`, which must not make a 5%-unspent window a loss.
const THRESHOLD_EPSILON: f64 = 1e-9;

/// Why a history cannot be turned into windows.
#[derive(Debug, thiserror::Error, PartialEq)]
pub enum LossError {
    /// A reading carries a value that cannot be a utilization.
    #[error("account {account}: the reading at {at_ms} ms has a non-finite or negative {field}")]
    InvalidReading {
        account: String,
        at_ms: i64,
        field: &'static str,
    },
    /// The account id of a history is not `<agent>:<name>`.
    #[error("the account id {0:?} is not <agent>:<name>")]
    InvalidAccountId(String),
}

/// Time as the detector sees it. Injected so a test fixes it (no global clock).
pub trait Clock: Send + Sync {
    /// Now, Unix milliseconds.
    fn now_ms(&self) -> i64;
}

/// The wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

/// A clock a test sets and advances.
#[derive(Debug, Default)]
pub struct FixedClock(AtomicI64);

impl FixedClock {
    /// A clock showing `now_ms`.
    pub fn new(now_ms: i64) -> Self {
        Self(AtomicI64::new(now_ms))
    }

    /// Show `now_ms` from now on.
    pub fn set(&self, now_ms: i64) {
        self.0.store(now_ms, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// The `window` label: `weekly`, `rolling_5h` or `other` (every other kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WindowClass {
    Weekly,
    Rolling5h,
    Other,
}

impl WindowClass {
    /// The class of a window kind as the hub names it
    /// ([`ah_account_limits::WindowKind`] spellings).
    pub fn of_kind(kind: &str) -> Self {
        match kind {
            "weekly" => Self::Weekly,
            "rolling_5h" => Self::Rolling5h,
            _ => Self::Other,
        }
    }

    /// The label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Weekly => "weekly",
            Self::Rolling5h => "rolling_5h",
            Self::Other => "other",
        }
    }
}

/// An account's standing (LOSS-AREQ1; the Model-Access plan's MRP16 will
/// provide the real source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountStanding {
    Active,
    Suspended,
    PaymentExpired,
    Disabled,
}

impl AccountStanding {
    /// The `cause` spelling of an unreachable window.
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Suspended => "suspended",
            Self::PaymentExpired => "payment_expired",
            Self::Disabled => "disabled",
        }
    }
}

/// Where the account standing comes from.
pub trait StandingSource: Send + Sync {
    /// The standing of `(agent, account)` at `at_ms`, or `None` when this
    /// source knows nothing about it (the detector then falls back to the
    /// observed fault spans of the history).
    fn standing_at(&self, agent: &str, account: &str, at_ms: i64) -> Option<AccountStanding>;
}

/// No standing source exists yet: every account is unknown to it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStandingSource;

impl StandingSource for NoStandingSource {
    fn standing_at(&self, _agent: &str, _account: &str, _at_ms: i64) -> Option<AccountStanding> {
        None
    }
}

/// One reading of a window.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitObservation {
    /// When it was observed, Unix ms.
    pub at_ms: i64,
    /// The used share (1 = the limit), when the reading has one.
    pub used_ratio: Option<f64>,
    /// When the window resets, Unix ms, when the reading says.
    pub reset_at_ms: Option<i64>,
    /// The provider reported the window as limited at this reading.
    pub limited: bool,
}

/// A span during which the account was held back by an account fault (an
/// observed 403 account-suspended, an organization refusal): the fallback
/// evidence of "unreachable" while no standing source exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaultSpan {
    pub from_ms: i64,
    pub until_ms: i64,
}

/// Everything the detector reads about one window kind of one account.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowHistory {
    pub agent: String,
    pub account: String,
    pub window: WindowClass,
    /// The readings, in any order.
    pub readings: Vec<LimitObservation>,
    /// When banked-reset claims ended the window early, Unix ms.
    pub claims_ms: Vec<i64>,
    /// When the account was recorded as limited (the `limited` gauge, a
    /// recorded limit fault), Unix ms; a reading's own `limited` flag counts
    /// too.
    pub limited_ms: Vec<i64>,
    /// The spans the account was held back by an account fault.
    pub faults: Vec<FaultSpan>,
}

impl WindowHistory {
    /// An empty history of one window kind of one account.
    pub fn new(agent: &str, account: &str, window: WindowClass) -> Self {
        Self {
            agent: agent.to_string(),
            account: account.to_string(),
            window,
            readings: Vec::new(),
            claims_ms: Vec::new(),
            limited_ms: Vec::new(),
            faults: Vec::new(),
        }
    }

    /// The history the hub's history route answers
    /// (`GET /account-limits/{account_id}/history`, milestone AL18) as a
    /// window history. A row stored with `future_skew` is not a reading (it
    /// never became the latest row either).
    pub fn from_hub_history(history: &AccountLimitHistory) -> Result<Self, LossError> {
        let (agent, account) = history
            .account_id
            .split_once(':')
            .ok_or_else(|| LossError::InvalidAccountId(history.account_id.clone()))?;
        let mut window = Self::new(agent, account, WindowClass::of_kind(&history.window_kind));
        for row in history.rows.iter().filter(|row| !row.future_skew) {
            window.readings.push(LimitObservation {
                at_ms: row.observed_at_ms,
                used_ratio: row.used_percent.map(|percent| percent / 100.0),
                reset_at_ms: row.reset_at_ms,
                limited: row.status == "limited",
            });
        }
        Ok(window)
    }
}

/// How a window ended (the `outcome` label).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    Loss,
    Spent,
    Limited,
    Unknown,
    Unreachable,
}

impl Outcome {
    /// Every outcome, in label order.
    pub const ALL: [Outcome; 5] = [
        Outcome::Loss,
        Outcome::Spent,
        Outcome::Limited,
        Outcome::Unknown,
        Outcome::Unreachable,
    ];

    /// The label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Loss => "loss",
            Self::Spent => "spent",
            Self::Limited => "limited",
            Self::Unknown => "unknown",
            Self::Unreachable => "unreachable",
        }
    }
}

/// One window that has ended.
#[derive(Debug, Clone, PartialEq)]
pub struct EndedWindow {
    pub agent: String,
    pub account: String,
    pub window: WindowClass,
    /// The reset the window announced, Unix ms.
    pub reset_at_ms: i64,
    /// When it ended: its reset, or earlier when a claim or an advanced reset
    /// ended it, Unix ms.
    pub ended_at_ms: i64,
    /// The last utilization before the end, when there is a fresh one.
    pub u_end: Option<f64>,
    /// `1 - u_end`, in `[0, 1]`, when `u_end` is known.
    pub unspent: Option<f64>,
    pub outcome: Outcome,
    /// A banked-reset claim ended the window (`cause="claimed"`): its unspent
    /// share is counted apart and is not a loss.
    pub claimed: bool,
    /// For `unreachable`: the standing that made it so.
    pub standing: Option<AccountStanding>,
}

impl EndedWindow {
    /// The window in one short phrase for `ah credentials status`
    /// (`38% unspent, lost`, `3% unspent`, `limited`, `no reading`,
    /// `unreachable (suspended)`); a claim is named.
    pub fn describe(&self) -> String {
        let percent = |share: f64| format!("{:.0}%", share * 100.0);
        match (self.outcome, self.unspent) {
            (Outcome::Unreachable, _) => format!(
                "unreachable ({})",
                self.standing.map_or("unknown", AccountStanding::label)
            ),
            (Outcome::Unknown, _) => "no reading".to_string(),
            (Outcome::Limited, _) => "limited".to_string(),
            (Outcome::Loss, Some(unspent)) => format!("{} unspent, lost", percent(unspent)),
            (_, Some(unspent)) if self.claimed => format!("{} unspent, claimed", percent(unspent)),
            (_, Some(unspent)) => format!("{} unspent", percent(unspent)),
            (_, None) => "no reading".to_string(),
        }
    }
}

/// One window instance: the current readings that announce one reset.
struct Instance {
    reset_ms: i64,
    first_seen_ms: i64,
    /// `(at, utilization)` of the readings with a utilization, time-ordered.
    utilization: Vec<(i64, f64)>,
    /// When the provider reported the window limited.
    limited_ms: Vec<i64>,
}

/// Validates and orders the readings, then groups the current ones (reset
/// after the sample time, as `replay::LimitReading::is_current`) into
/// instances by reset within [`RESET_TOLERANCE_MS`].
fn instances(history: &WindowHistory) -> Result<Vec<Instance>, LossError> {
    let mut readings: Vec<&LimitObservation> = history.readings.iter().collect();
    for reading in &readings {
        if reading.used_ratio.is_some_and(|ratio| !ratio.is_finite() || ratio < 0.0) {
            return Err(LossError::InvalidReading {
                account: history.account.clone(),
                at_ms: reading.at_ms,
                field: "utilization",
            });
        }
    }
    readings.sort_by_key(|reading| reading.at_ms);
    let mut instances: Vec<Instance> = Vec::new();
    for reading in readings {
        let Some(reset) = reading.reset_at_ms.filter(|reset| *reset > reading.at_ms) else {
            continue;
        };
        let found = instances
            .iter_mut()
            .find(|instance| (instance.reset_ms - reset).abs() <= RESET_TOLERANCE_MS);
        let instance = match found {
            Some(instance) => instance,
            None => {
                instances.push(Instance {
                    reset_ms: reset,
                    first_seen_ms: reading.at_ms,
                    utilization: Vec::new(),
                    limited_ms: Vec::new(),
                });
                instances.last_mut().expect("just pushed")
            }
        };
        instance.reset_ms = reset;
        if let Some(ratio) = reading.used_ratio {
            instance.utilization.push((reading.at_ms, ratio));
        }
        if reading.limited {
            instance.limited_ms.push(reading.at_ms);
        }
    }
    instances.sort_by_key(|instance| instance.reset_ms);
    Ok(instances)
}

/// The windows of `history` that have ended at `clock.now_ms()`, oldest
/// first. See the module documentation for the rules; each window is reported
/// once, because the result is a function of the history.
pub fn detect_windows(
    history: &WindowHistory,
    standing: &dyn StandingSource,
    clock: &dyn Clock,
) -> Result<Vec<EndedWindow>, LossError> {
    let now_ms = clock.now_ms();
    let instances = instances(history)?;
    let mut ended = Vec::new();
    for (index, instance) in instances.iter().enumerate() {
        // The end: the reset, or earlier when a claim ended the window or a
        // reading announced a later reset while this one still stood (the
        // reset timestamp advanced).
        let claim = history
            .claims_ms
            .iter()
            .copied()
            .filter(|at| *at >= instance.first_seen_ms && *at < instance.reset_ms)
            .min();
        let advanced = instances
            .get(index + 1)
            .map(|next| next.first_seen_ms)
            .filter(|seen| *seen < instance.reset_ms);
        let end_ms = [Some(instance.reset_ms), claim, advanced].into_iter().flatten().min();
        let Some(end_ms) = end_ms.filter(|end| *end <= now_ms) else {
            continue; // still open
        };
        let claimed = claim.is_some_and(|at| at == end_ms);
        let mut window = EndedWindow {
            agent: history.agent.clone(),
            account: history.account.clone(),
            window: history.window,
            reset_at_ms: instance.reset_ms,
            ended_at_ms: end_ms,
            u_end: None,
            unspent: None,
            outcome: Outcome::Unknown,
            claimed,
            standing: None,
        };

        // LOSS-INV5: unreachable is not wasted. The standing source decides;
        // without an answer, an account fault held the account back.
        let standing_now = standing.standing_at(&history.agent, &history.account, end_ms);
        let unreachable = match standing_now {
            Some(AccountStanding::Active) => None,
            Some(other) => Some(other),
            None => history
                .faults
                .iter()
                .any(|span| span.from_ms <= end_ms && end_ms <= span.until_ms)
                .then_some(AccountStanding::Suspended),
        };
        if let Some(cause) = unreachable {
            window.outcome = Outcome::Unreachable;
            window.standing = Some(cause);
            ended.push(window);
            continue;
        }

        // LOSS-AREQ1: `u_end` is the last reading before the end, and only a
        // reading of the last six hours counts (LOSS-INV1).
        let u_end = instance
            .utilization
            .iter()
            .rev()
            .find(|(at, _)| *at < end_ms)
            .filter(|(at, _)| end_ms - *at <= READING_FRESHNESS_MS)
            .map(|(_, ratio)| *ratio);
        let Some(u_end) = u_end else {
            ended.push(window); // outcome unknown
            continue;
        };
        let unspent = (1.0 - u_end).clamp(0.0, 1.0);
        window.u_end = Some(u_end);
        window.unspent = Some(unspent);
        let limited = instance.limited_ms.iter().any(|at| *at < end_ms)
            || history
                .limited_ms
                .iter()
                .any(|at| *at >= instance.first_seen_ms && *at < end_ms);
        window.outcome = if limited {
            Outcome::Limited
        } else if unspent > LOSS_THRESHOLD + THRESHOLD_EPSILON && !claimed {
            Outcome::Loss
        } else {
            Outcome::Spent
        };
        ended.push(window);
    }
    Ok(ended)
}

/// The window of `history` that ended last (for `ah credentials status`), or
/// `None` when none has ended.
pub fn last_ended_window(
    history: &WindowHistory,
    standing: &dyn StandingSource,
    clock: &dyn Clock,
) -> Result<Option<EndedWindow>, LossError> {
    Ok(detect_windows(history, standing, clock)?.into_iter().next_back())
}

/// `agent, account, window label`.
type AccountWindowKey = (String, String, &'static str);

/// The counters of the two ULL families
/// (`ah_llm_proxy_account_unspent_limit_loss_ratio_total` and
/// `ah_llm_proxy_account_windows_ended_total`), as a value, so the same
/// function serves the exporter, the backtest and the tests.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LossTotals {
    /// `(agent, account, window)` and `cause` (`expired`, `claimed`): the
    /// unspent shares, in fractions of one window.
    ratio: BTreeMap<(AccountWindowKey, &'static str), f64>,
    /// `(agent, account, window)` and `outcome`: windows ended.
    ended: BTreeMap<(AccountWindowKey, Outcome), u64>,
}

impl LossTotals {
    /// The totals of `windows`.
    pub fn from_windows<'a>(windows: impl IntoIterator<Item = &'a EndedWindow>) -> Self {
        let mut totals = Self::default();
        for window in windows {
            totals.record(window);
        }
        totals
    }

    /// Count one ended window.
    pub fn record(&mut self, window: &EndedWindow) {
        let key: AccountWindowKey = (
            window.agent.clone(),
            window.account.clone(),
            window.window.label(),
        );
        *self.ended.entry((key.clone(), window.outcome)).or_insert(0) += 1;
        // The `expired` series exists, at 0, once any window of the account
        // has ended, so a scraper sees the counter and `increase()` has a base.
        let expired = self.ratio.entry((key.clone(), "expired")).or_insert(0.0);
        match (window.outcome, window.unspent) {
            (Outcome::Loss, Some(unspent)) => *expired += unspent,
            // A claim ended the window with a share unspent: counted apart.
            (Outcome::Spent, Some(unspent))
                if window.claimed && unspent > LOSS_THRESHOLD + THRESHOLD_EPSILON =>
            {
                *self.ratio.entry((key, "claimed")).or_insert(0.0) += unspent;
            }
            _ => {}
        }
    }

    /// `(agent, account, window, cause, value)` of the loss counter.
    pub fn ratio_series(
        &self,
    ) -> impl Iterator<Item = (&str, &str, &'static str, &'static str, f64)> {
        self.ratio.iter().map(|(((agent, account, window), cause), value)| {
            (agent.as_str(), account.as_str(), *window, *cause, *value)
        })
    }

    /// `(agent, account, window, outcome, count)` of the windows-ended
    /// counter; only the outcomes counted at least once.
    pub fn ended_series(
        &self,
    ) -> impl Iterator<Item = (&str, &str, &'static str, &'static str, u64)> {
        self.ended.iter().map(|(((agent, account, window), outcome), count)| {
            (
                agent.as_str(),
                account.as_str(),
                *window,
                outcome.label(),
                *count,
            )
        })
    }

    /// The loss counter's value for one series, 0 when it has no sample.
    pub fn ratio(&self, agent: &str, account: &str, window: WindowClass, cause: &str) -> f64 {
        self.ratio_series()
            .find(|s| s.0 == agent && s.1 == account && s.2 == window.label() && s.3 == cause)
            .map_or(0.0, |s| s.4)
    }

    /// The number of windows of one outcome, 0 when there is none.
    pub fn ended(&self, agent: &str, account: &str, window: WindowClass, outcome: Outcome) -> u64 {
        self.ended_series()
            .find(|s| {
                s.0 == agent && s.1 == account && s.2 == window.label() && s.3 == outcome.label()
            })
            .map_or(0, |s| s.4)
    }

    /// How many series the two families export (LOSS-INV3: at most
    /// [`MAX_SERIES`]).
    pub fn series_count(&self) -> usize {
        self.ratio.len() + self.ended.len()
    }

    /// Raise every series to at least the value `other` holds: a counter that
    /// never decreases.
    pub fn raise_to(&mut self, other: &Self) {
        for (key, value) in &other.ratio {
            let slot = self.ratio.entry(key.clone()).or_insert(0.0);
            *slot = slot.max(*value);
        }
        for (key, count) in &other.ended {
            let slot = self.ended.entry(key.clone()).or_insert(0);
            *slot = (*slot).max(*count);
        }
    }
}

/// The totals a process has exported: each recomputation is merged by
/// [`LossTotals::raise_to`], so a window the hub pruned from its history never
/// lowers a counter while the process runs.
#[derive(Debug, Default)]
pub struct LossLedger {
    totals: Mutex<LossTotals>,
}

impl LossLedger {
    /// Merge a recomputation and return the totals to export.
    pub fn absorb(&self, recomputed: &LossTotals) -> LossTotals {
        let mut totals = self.totals.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        totals.raise_to(recomputed);
        totals.clone()
    }
}

/// Where the limit history comes from: the hub (the server's history route, or
/// the daemon database), never the proxy's own memory (LOSS-INV2).
pub trait LimitHistorySource: Send + Sync {
    /// The stored history of the account-wide window `window_kind` of
    /// `account_id` (`<agent>:<name>`), oldest first.
    fn history<'a>(
        &'a self,
        account_id: &'a str,
        window_kind: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<AccountLimitHistory>>;
}

/// The spans an account was held back by an account fault, read from its
/// health record: an episode the second channel confirmed or its organization
/// refused (the observed 403 account-suspended faults,
/// [`crate::limit_reset::classify_upstream_fault`]). An episode that has not
/// recovered lasts until `now_ms`.
pub fn fault_spans(
    record: &crate::account_health::AccountHealthRecord,
    now_ms: i64,
) -> Vec<FaultSpan> {
    use crate::account_health::UnhealthyCause;
    let faulted = matches!(
        record.cause,
        Some(UnhealthyCause::SecondChannelConfirmed | UnhealthyCause::OrganizationRefused)
    );
    match (faulted, record.unhealthy_at_ms) {
        (true, Some(from_ms)) => {
            let until_ms = record.recovered.map_or(now_ms, |recovery| recovery.at_ms);
            vec![FaultSpan { from_ms, until_ms }]
        }
        _ => Vec::new(),
    }
}
