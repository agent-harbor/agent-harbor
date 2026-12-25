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
//! | Outcome       | At the window's end (the first row that applies decides)                    |
//! | ------------- | --------------------------------------------------------------------------- |
//! | `unreachable` | the account's standing was not good (LOSS-INV5)                             |
//! | `limited`     | a limit was recorded in the window, however long ago                        |
//! | `spent`       | the last reading leaves at most [`LOSS_THRESHOLD`] unspent, however old     |
//! | `loss`        | the last reading leaves more, and is at most [`READING_FRESHNESS_MS`] old   |
//! |               | (`spent` when a claim ended the window: not a loss; `unknown` when another  |
//! |               | reset cut it short, see below)                                              |
//! | `unknown`     | anything else: an older reading that leaves more, no reading, or a window   |
//! |               | that another reset cut short (LOSS-INV1)                                    |
//!
//! A used-up window needs no late reading, because utilization only rises
//! within a window: an account at its limit gets no requests, so its last
//! reading is days old at the reset.
//!
//! # When a window ends
//!
//! One window of a kind stands at a time. It ends at its reset, or earlier when
//! a banked-reset claim or the provider ended it. The provider ended it when the
//! account reads a different reset, later or earlier, while the window still
//! stands, and does not return to the first one. A return proves that the
//! window never ended, so a reset whose every reading lies between two readings
//! of some other reset is no window. An early provider reset is therefore
//! certain, and reported, only once the new reset has stood for
//! [`READING_FRESHNESS_MS`] or the old one has passed.
//!
//! Only what was read before a window's end was certain decides that end and
//! the outcome. Later readings may add later windows; they never change, move
//! or remove a reported one. So a return after that moment undoes nothing: a
//! reading of a reported window's reset belongs to no window.
//!
//! A reset that displaced a standing window and was itself displaced, before it
//! passed, within [`READING_FRESHNESS_MS`] of its first reading never stood: it
//! is no window, unless a claim ended it. The window it displaced ends at the
//! first reading of the next reset that did stand. This too goes by what was
//! read before the displaced window's end was certain, so a reset first read in
//! the last hours of a window and displaced after that window's reset is
//! reported, as one short window.
//!
//! # Another reset is no proof of a loss
//!
//! One stray reading of another account's reset, followed by six hours without a
//! reading, looks the same as an early provider reset. So a window is never a
//! `loss` when another reset ended it more than [`RESET_TOLERANCE_MS`] before its
//! own, nor when it displaced a window that way and lasted no longer than
//! [`READING_FRESHNESS_MS`] or an ended window's reset was read again
//! meanwhile: it is `unknown` unless it was limited or used up.
//! Quota lost to a real early reset is therefore not counted. A claim is an event
//! of its own and proves the end, so this does not touch a claimed window or the
//! one after it.
//!
//! After a weekly window has ended, each further seven days without a reading of
//! a weekly window, up to the first reading of the next one, is one ended window
//! too, for at most [`MAX_UNREAD_WEEKS`] in a row. A 5-hour window starts only
//! with a request, so none is assumed.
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
//! # Each window is counted once
//!
//! [`LossTotals`] is a function of the history the hub still holds, and that
//! history changes: the hub prunes it (AL18), a reading arrives late, an
//! account's standing record is cleared. The process-lifetime [`LossLedger`]
//! therefore remembers the windows it saw, by account, window kind and reset
//! time within [`RESET_TOLERANCE_MS`]. Each counts with the outcome it had when
//! it was first seen, or not at all when its end was certain before the process
//! started (LOSS-AREQ7). The totals are the sum over them, so no
//! counter decreases and no window has two outcomes. Across a restart the
//! counters start again, which Prometheus reads as a counter reset (`rate()`
//! and `increase()` handle it); [`EndedWindow::known_at_ms`] says which
//! process a window belongs to.
//!
//! # Standing
//!
//! The detector takes the account's standing as an input, [`StandingSource`].
//! [`RecordedStandings`] answers from the accounts' standing records
//! (`MAS-AREQ8`, written by `ah accounts disable`). A record holds the present
//! state and since when, so it speaks only for a non-active state that had
//! begun by the window's end; a process that reads the records repeatedly keeps
//! the earlier ones ([`RecordedStandings::following`]). Where the source has no answer
//! ([`NoStandingSource`] never has one), a window is unreachable when an
//! observed account fault (a 403 account-suspended or an organization refusal,
//! confirmed by the second channel) held the account back at its end
//! ([`FaultSpan`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use ah_domain_types::account_standing::AccountStanding as StandingRecord;
pub use ah_domain_types::account_standing::StandingState;
use ah_rest_api_contract::AccountLimitHistory;
use futures_util::future::BoxFuture;

/// A window is a loss when more than this share of it is unspent (decision
/// LD-1 of `specs/Loss-Metrics.md`).
pub const LOSS_THRESHOLD: f64 = 0.05;

/// A last reading that leaves more than [`LOSS_THRESHOLD`] unspent must be at
/// most this old at the end of the window, else the window is `unknown` (six
/// hours, LOSS-AREQ1, LOSS-INV1). An early provider reset must stand for as long
/// before it counts.
pub const READING_FRESHNESS_MS: i64 = 6 * 60 * 60 * 1000;

/// Two reset times closer than this are the same window: a provider may report
/// the same reset a few seconds apart. It is the tolerance of the EWS2 reader
/// (`replay::RESET_TOLERANCE_SECONDS`, which derives from this constant) so
/// both group windows alike.
pub const RESET_TOLERANCE_MS: i64 = 300_000;

/// The length of a weekly window.
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// The most weekly windows nobody read that are counted after the last one that
/// was: a year of them. The weeks beyond are not counted, until a reading starts
/// a window again. The bound keeps the work and the result finite for any
/// history and clock.
pub const MAX_UNREAD_WEEKS: usize = 52;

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

/// Where the account standing comes from.
pub trait StandingSource: Send + Sync {
    /// The standing of `(agent, account)` at `at_ms`, or `None` when this
    /// source knows nothing about it (the detector then falls back to the
    /// observed fault spans of the history).
    fn standing_at(&self, agent: &str, account: &str, at_ms: i64) -> Option<StandingState>;
}

/// A source without an answer for any account: the observed fault spans alone
/// decide whether a window was unreachable.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStandingSource;

impl StandingSource for NoStandingSource {
    fn standing_at(&self, _agent: &str, _account: &str, _at_ms: i64) -> Option<StandingState> {
        None
    }
}

/// The accounts' standing records (`MAS-AREQ8`) as a standing source.
///
/// A record holds the present state and since when, not the earlier ones, and
/// every change of it, of its detail alone too, begins it anew. A process that
/// reads the records again and again keeps the earlier ones with
/// [`RecordedStandings::following`].
///
/// The record in force at a moment is the last one that had begun by then. It
/// answers when its state is not active; otherwise nothing is said about that
/// moment, and the observed fault spans decide.
#[derive(Debug, Clone, Default)]
pub struct RecordedStandings {
    /// The known records of each `(agent, account)`, oldest first: when the
    /// state began, Unix ms, and the state. Never empty.
    records: BTreeMap<(String, String), Vec<(i64, StandingState)>>,
}

impl RecordedStandings {
    /// The source over `(agent, account, record)` entries, one per account.
    pub fn new(entries: impl IntoIterator<Item = (String, String, StandingRecord)>) -> Self {
        let records = entries
            .into_iter()
            .map(|(agent, account, record)| {
                ((agent, account), vec![(record.since_ms, record.state)])
            })
            .collect();
        Self { records }
    }

    /// These records, just read, with what `earlier` knew of the same accounts
    /// before each of them began. A record that is not newer than the known one
    /// (the registry was replaced) stands alone. An account that is no longer
    /// among them keeps what was known: its last window is still to be judged.
    #[must_use]
    pub fn following(mut self, earlier: &Self) -> Self {
        for (account, records) in &mut self.records {
            let Some(known) = earlier.records.get(account) else {
                continue;
            };
            let (Some(last), Some(first)) = (known.last(), records.first()) else {
                continue;
            };
            if last == first {
                records.clone_from(known);
            } else if last.0 < first.0 {
                let mut all = known.clone();
                all.append(records);
                *records = all;
            }
        }
        for (account, known) in &earlier.records {
            self.records.entry(account.clone()).or_insert_with(|| known.clone());
        }
        self
    }
}

impl StandingSource for RecordedStandings {
    fn standing_at(&self, agent: &str, account: &str, at_ms: i64) -> Option<StandingState> {
        self.records
            .get(&(agent.to_string(), account.to_string()))?
            .iter()
            .rev()
            .find(|(since_ms, _)| *since_ms <= at_ms)
            .map(|(_, state)| *state)
            .filter(|state| !state.is_active())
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
/// observed 403 account-suspended, an organization refusal): the evidence of
/// "unreachable" where the standing source has no answer.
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
    /// The reset the window announced, Unix ms; for a weekly window nobody
    /// read, the end of its seven days.
    pub reset_at_ms: i64,
    /// When it ended: its reset, or earlier when a claim or the provider ended
    /// it, Unix ms.
    pub ended_at_ms: i64,
    /// When the end became certain, Unix ms: for an early provider reset, six
    /// hours after the end or the reset the window had announced, whichever is
    /// earlier; else the end. Never earlier than the reading that settled it. No
    /// history shows the window as ended before it, and no later reading changes
    /// the window.
    pub known_at_ms: i64,
    /// The last utilization before the end, when it holds to the end: it is
    /// fresh, or it leaves at most [`LOSS_THRESHOLD`] unspent. Never set for an
    /// unreachable or an unknown window.
    pub u_end: Option<f64>,
    /// `1 - u_end`, in `[0, 1]`, when `u_end` is known.
    pub unspent: Option<f64>,
    pub outcome: Outcome,
    /// A banked-reset claim ended the window (`cause="claimed"`): its unspent
    /// share is counted apart and is not a loss.
    pub claimed: bool,
    /// For `unreachable`: the standing that made it so.
    pub standing: Option<StandingState>,
}

impl EndedWindow {
    /// The window in one short phrase for `ah credentials status`
    /// (`38% unspent, lost`, `3% unspent`, `limited`, `unspent share unknown`,
    /// `unreachable (suspended)`); a claim is named.
    pub fn describe(&self) -> String {
        let percent = |share: f64| format!("{:.0}%", share * 100.0);
        match (self.outcome, self.unspent) {
            (Outcome::Unreachable, _) => format!(
                "unreachable ({})",
                self.standing.map_or("unknown", StandingState::as_str)
            ),
            (Outcome::Limited, _) => "limited".to_string(),
            (Outcome::Loss, Some(unspent)) => format!("{} unspent, lost", percent(unspent)),
            (_, Some(unspent)) if self.claimed => format!("{} unspent, claimed", percent(unspent)),
            (_, Some(unspent)) => format!("{} unspent", percent(unspent)),
            // `unknown`: never read, last read too long before the end, or cut
            // short by another reset.
            (_, None) => "unspent share unknown".to_string(),
        }
    }
}

/// The readings of one reset, in the order they were taken; never empty.
struct Instance<'a> {
    /// The reset its latest reading announced.
    reset_ms: i64,
    /// Each reading with its position among the readings it was grouped from.
    seen: Vec<(usize, &'a LimitObservation)>,
}

impl<'a> Instance<'a> {
    fn new(position: usize, reset_ms: i64, reading: &'a LimitObservation) -> Self {
        Self {
            reset_ms,
            seen: vec![(position, reading)],
        }
    }

    /// Whether `reset_ms` is this one's reset, within [`RESET_TOLERANCE_MS`].
    fn announces(&self, reset_ms: i64) -> bool {
        same_reset(self.reset_ms, reset_ms)
    }

    fn push(&mut self, position: usize, reset_ms: i64, reading: &'a LimitObservation) {
        self.reset_ms = reset_ms;
        self.seen.push((position, reading));
    }

    fn first_seen_ms(&self) -> i64 {
        self.seen[0].1.at_ms
    }

    fn last_position(&self) -> usize {
        self.seen[self.seen.len() - 1].0
    }

    /// Whether the reading at `position` was taken between two of this one.
    fn encloses(&self, position: usize) -> bool {
        self.seen[0].0 < position && position < self.last_position()
    }

    /// When any of the `later` instances was first read after this one's last
    /// reading.
    fn taken_over_ms(&self, later: &[Self]) -> Option<i64> {
        let last = self.last_position();
        later
            .iter()
            .filter_map(|next| next.seen.iter().find(|(position, _)| *position > last))
            .map(|(_, reading)| reading.at_ms)
            .min()
    }
}

/// Whether two reset times are the same window's.
fn same_reset(a_ms: i64, b_ms: i64) -> bool {
    a_ms.saturating_sub(b_ms).saturating_abs() <= RESET_TOLERANCE_MS
}

/// The reset `reading` announces, when that lies after it (as
/// `replay::LimitReading::is_current`).
fn current_reset(reading: &LimitObservation) -> Option<i64> {
    reading.reset_at_ms.filter(|reset| *reset > reading.at_ms)
}

/// The readings of `history` taken by `now_ms` that announce a current reset,
/// in time order. Every reading is validated. Readings of one moment are
/// ordered by their reset, so the result does not depend on the order stored.
fn current_readings(
    history: &WindowHistory,
    now_ms: i64,
) -> Result<Vec<&LimitObservation>, LossError> {
    for reading in &history.readings {
        if reading.used_ratio.is_some_and(|ratio| !ratio.is_finite() || ratio < 0.0) {
            return Err(LossError::InvalidReading {
                account: history.account.clone(),
                at_ms: reading.at_ms,
                field: "utilization",
            });
        }
    }
    let mut readings: Vec<&LimitObservation> = history
        .readings
        .iter()
        .filter(|reading| reading.at_ms <= now_ms && current_reset(reading).is_some())
        .collect();
    readings.sort_by_key(|reading| (reading.at_ms, reading.reset_at_ms));
    Ok(readings)
}

/// How a window ended: its span in time and what ended it.
struct Span {
    /// When it was first read, or for an unread window when it began.
    start_ms: i64,
    end_ms: i64,
    /// When the end became certain ([`EndedWindow::known_at_ms`]).
    known_ms: i64,
    reset_ms: i64,
    claimed: bool,
    /// Another reset ended it before its own; or it ended a window that way, and
    /// lasted no longer than [`READING_FRESHNESS_MS`] or an ended window's reset
    /// was read again meanwhile. Stray readings of another account's reset look the
    /// same, so this is no evidence of a loss.
    doubtful: bool,
}

/// The weekly windows nobody read since the last one that was.
struct Unread {
    /// The end of the last window counted.
    from_ms: i64,
    /// How many were counted since the last window that was read.
    weeks: usize,
}

/// The one pass over a history, forward in time.
///
/// A window is settled at the moment its end is certain, with what had been
/// read by then, and is not looked at again. So the windows settled by some
/// moment are the same whatever is read later (LOSS-INV2): judging the history
/// again, in this process or the next, only adds windows.
struct Timeline<'a> {
    history: &'a WindowHistory,
    standing: &'a dyn StandingSource,
    /// The window that stands.
    window: Option<Instance<'a>>,
    /// Whether `window` cut short the one before it.
    displaced_one: bool,
    /// When the reset of a settled window was last read again, too late to undo
    /// that end.
    late_return_ms: i64,
    /// The readings of other resets since the last reading of `window`.
    pending: Vec<&'a LimitObservation>,
    unread: Option<Unread>,
    /// The resets of the settled windows. A reading that announces one of them
    /// again came too late to undo its end, and belongs to no window.
    settled: Vec<i64>,
    /// The latest reading taken or window settled: nothing is certain earlier.
    latest_ms: i64,
    ended: Vec<EndedWindow>,
}

impl<'a> Timeline<'a> {
    fn new(history: &'a WindowHistory, standing: &'a dyn StandingSource) -> Self {
        Self {
            history,
            standing,
            window: None,
            displaced_one: false,
            late_return_ms: i64::MIN,
            pending: Vec::new(),
            unread: None,
            settled: Vec::new(),
            latest_ms: i64::MIN,
            ended: Vec::new(),
        }
    }

    /// Settles every window whose end is certain by `to_ms`.
    fn advance(&mut self, to_ms: i64) {
        while self.settle_window(to_ms) || self.settle_unread_week(to_ms) {}
    }

    /// Takes the readings of one moment; [`Self::advance`] has come to it.
    /// Those of the standing window count last: a window read at a moment
    /// stands at that moment.
    fn read(&mut self, moment: &[&'a LimitObservation]) {
        let stands = |reading: &LimitObservation| {
            self.window
                .as_ref()
                .zip(current_reset(reading))
                .is_some_and(|(window, reset_ms)| window.announces(reset_ms))
        };
        let (standing, others): (Vec<_>, Vec<_>) =
            moment.iter().copied().partition(|reading| stands(reading));
        for reading in others.into_iter().chain(standing) {
            let Some(reset_ms) = current_reset(reading) else {
                continue;
            };
            if self.settled.iter().any(|settled| same_reset(*settled, reset_ms)) {
                self.late_return_ms = reading.at_ms;
                continue;
            }
            self.latest_ms = reading.at_ms;
            self.unread = None;
            match &mut self.window {
                Some(window) if window.announces(reset_ms) => {
                    // A return: the window never ended.
                    window.push(0, reset_ms, reading);
                    self.pending.clear();
                }
                Some(_) => self.pending.push(reading),
                None => {
                    self.window = Some(Instance::new(0, reset_ms, reading));
                    self.displaced_one = false;
                }
            }
        }
    }

    /// Ends the standing window when that is certain by `to_ms`; whether it
    /// did. The reset that displaced it stands next.
    fn settle_window(&mut self, to_ms: i64) -> bool {
        let Some(window) = &self.window else {
            return false;
        };
        let (start_ms, reset_ms) = (window.first_seen_ms(), window.reset_ms);
        let next = self.successor();
        let claim = self.first_claim(start_ms, reset_ms).filter(|at| *at <= to_ms);
        let takeover = next.as_ref().map(Instance::first_seen_ms);
        let end_ms = [claim, takeover].into_iter().flatten().fold(reset_ms, i64::min);
        let claimed = claim == Some(end_ms);
        // A claim and a passed reset are certain at once. Of an early provider
        // reset the account may still return, until the old reset has passed.
        let certain_ms = if claimed {
            end_ms
        } else {
            end_ms.saturating_add(READING_FRESHNESS_MS).min(reset_ms)
        };
        let known_ms = certain_ms.max(self.latest_ms);
        if known_ms > to_ms {
            return false; // still open, or too early to tell
        }
        // Two resets first read at one moment, with none standing: the one that
        // was not read again covered no time, and is no window.
        let is_window = end_ms > start_ms;
        if is_window {
            let cut_short = !claimed && !same_reset(end_ms, reset_ms);
            let span = Span {
                start_ms,
                end_ms,
                known_ms,
                reset_ms,
                claimed,
                doubtful: cut_short
                    || (self.displaced_one
                        && (self.late_return_ms >= start_ms
                            || end_ms - start_ms <= READING_FRESHNESS_MS)),
            };
            self.ended.push(classify(self.history, self.standing, &span, &window.seen));
            self.settled.push(reset_ms);
            self.displaced_one = cut_short;
        }
        self.latest_ms = known_ms;
        match &next {
            Some(next) => drop(self.pending.drain(..=next.last_position())),
            None => {
                self.unread = (self.history.window == WindowClass::Weekly).then_some(Unread {
                    from_ms: end_ms,
                    weeks: 0,
                });
            }
        }
        self.window = next;
        true
    }

    /// Ends the next weekly window nobody read when its seven days are over by
    /// `to_ms`; whether it did.
    fn settle_unread_week(&mut self, to_ms: i64) -> bool {
        let Some(unread) = &mut self.unread else {
            return false;
        };
        let start_ms = unread.from_ms;
        let end_ms = start_ms.saturating_add(WEEK_MS);
        let known_ms = end_ms.max(self.latest_ms);
        if unread.weeks == MAX_UNREAD_WEEKS || known_ms > to_ms {
            return false;
        }
        *unread = Unread {
            from_ms: end_ms,
            weeks: unread.weeks + 1,
        };
        let span = Span {
            start_ms,
            end_ms,
            known_ms,
            reset_ms: end_ms,
            claimed: false,
            doubtful: false,
        };
        self.ended.push(classify(self.history, self.standing, &span, &[]));
        self.latest_ms = known_ms;
        true
    }

    /// The reset that displaced the standing window, going by the readings
    /// since the last one of it. Two kinds of reset did not:
    ///
    /// - one whose every reading lies between two readings of some other, not
    ///   necessarily the same one for each: the return to the other proves that
    ///   it stood at that reading. All are judged against the same set, so
    ///   nested ones go too;
    /// - one that [never stood](Self::never_stood).
    fn successor(&self) -> Option<Instance<'a>> {
        let mut instances: Vec<Instance<'a>> = Vec::new();
        for (position, reading) in self.pending.iter().copied().enumerate() {
            let Some(reset_ms) = current_reset(reading) else {
                continue;
            };
            match instances.iter_mut().find(|instance| instance.announces(reset_ms)) {
                Some(instance) => instance.push(position, reset_ms, reading),
                None => instances.push(Instance::new(position, reset_ms, reading)),
            }
        }
        let returned_from: Vec<bool> = instances
            .iter()
            .map(|instance| {
                // No instance encloses its own first reading.
                instance.seen.iter().all(|(position, _)| {
                    instances.iter().any(|other| {
                        !other.announces(instance.reset_ms) && other.encloses(*position)
                    })
                })
            })
            .collect();
        let mut stood = instances
            .into_iter()
            .zip(returned_from)
            .filter_map(|(instance, returned_from)| (!returned_from).then_some(instance))
            .collect::<Vec<_>>();
        stood.sort_by_key(Instance::last_position);
        let first = (0..stood.len())
            .find(|index| !self.never_stood(&stood[*index], &stood[index + 1..]))?;
        Some(stood.swap_remove(first))
    }

    /// Whether `instance`, which displaced the standing window, was itself
    /// displaced by one of `later`, before its own reset, within
    /// [`READING_FRESHNESS_MS`] of its first reading. A claim is an event of its
    /// own: an `instance` that one ended was a window. Only what was read before
    /// the standing window's end became certain is here to be judged.
    fn never_stood(&self, instance: &Instance<'_>, later: &[Instance<'_>]) -> bool {
        let first_ms = instance.first_seen_ms();
        instance
            .taken_over_ms(later)
            .filter(|at| *at < instance.reset_ms)
            .filter(|at| at.saturating_sub(first_ms) < READING_FRESHNESS_MS)
            .is_some_and(|at| self.first_claim(first_ms, at).is_none())
    }

    /// The first banked-reset claim after `after_ms` and before `before_ms`.
    fn first_claim(&self, after_ms: i64, before_ms: i64) -> Option<i64> {
        self.history
            .claims_ms
            .iter()
            .copied()
            .filter(|at| after_ms < *at && *at < before_ms)
            .min()
    }
}

/// The outcome of the window that covered `span`, from its readings (`seen`,
/// empty for a window nobody read): the table of the module documentation, in
/// its order.
fn classify(
    history: &WindowHistory,
    standing: &dyn StandingSource,
    span: &Span,
    seen: &[(usize, &LimitObservation)],
) -> EndedWindow {
    let end_ms = span.end_ms;
    let mut window = EndedWindow {
        agent: history.agent.clone(),
        account: history.account.clone(),
        window: history.window,
        reset_at_ms: span.reset_ms,
        ended_at_ms: end_ms,
        known_at_ms: span.known_ms,
        u_end: None,
        unspent: None,
        outcome: Outcome::Unknown,
        claimed: span.claimed,
        standing: None,
    };

    // LOSS-INV5: unreachable is not wasted. The standing source decides;
    // without an answer, an account fault held the account back.
    window.standing = match standing.standing_at(&history.agent, &history.account, end_ms) {
        Some(state) => (!state.is_active()).then_some(state),
        None => history
            .faults
            .iter()
            .any(|fault| fault.from_ms <= end_ms && end_ms <= fault.until_ms)
            .then_some(StandingState::Suspended),
    };
    if window.standing.is_some() {
        window.outcome = Outcome::Unreachable;
        return window;
    }

    // `u_end` is the last utilization before the end, when it holds to the end:
    // utilization only rises, so a used-up window stays used up, and any other
    // reading holds for six hours (LOSS-INV1).
    let used_up = |used: f64| 1.0 - used <= LOSS_THRESHOLD + THRESHOLD_EPSILON;
    let before_end = || seen.iter().map(|(_, reading)| *reading).filter(|r| r.at_ms < end_ms);
    window.u_end = before_end()
        .filter_map(|reading| Some((reading.at_ms, reading.used_ratio?)))
        .next_back()
        .filter(|(at, used)| used_up(*used) || end_ms - at <= READING_FRESHNESS_MS)
        .map(|(_, used)| used);
    window.unspent = window.u_end.map(|used| (1.0 - used).clamp(0.0, 1.0));

    let limited = before_end().any(|reading| reading.limited)
        || history.limited_ms.iter().any(|at| (span.start_ms..end_ms).contains(at));
    window.outcome = match window.u_end {
        _ if limited => Outcome::Limited,
        None => Outcome::Unknown,
        Some(used) if used_up(used) || span.claimed => Outcome::Spent,
        Some(_) if span.doubtful => Outcome::Unknown,
        Some(_) => Outcome::Loss,
    };
    if window.outcome == Outcome::Unknown {
        (window.u_end, window.unspent) = (None, None); // no share is invented
    }
    window
}

/// The windows of `history` that have ended at `clock.now_ms()`, oldest end
/// first. See the module documentation for the rules. Each window is reported
/// once, and a window reported at one moment is reported the same at every
/// later one, whatever was read since.
pub fn detect_windows(
    history: &WindowHistory,
    standing: &dyn StandingSource,
    clock: &dyn Clock,
) -> Result<Vec<EndedWindow>, LossError> {
    let now_ms = clock.now_ms();
    let readings = current_readings(history, now_ms)?;
    let mut timeline = Timeline::new(history, standing);
    for moment in readings.chunk_by(|a, b| a.at_ms == b.at_ms) {
        timeline.advance(moment[0].at_ms);
        timeline.read(moment);
    }
    timeline.advance(now_ms);
    Ok(timeline.ended)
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
}

/// The windows a process has seen, and the totals of those it counts
/// (LOSS-AREQ7).
#[derive(Debug, Default)]
pub struct LossLedger {
    counted: Mutex<CountedWindows>,
}

#[derive(Debug, Default)]
struct CountedWindows {
    /// The reset times of the windows seen of each account and window kind, as
    /// the hub names it: several kinds share the class `other`.
    resets: BTreeMap<(String, String, String), BTreeSet<i64>>,
    totals: LossTotals,
}

impl LossLedger {
    /// Take the ended windows of the kind `window_kind`. One not seen before
    /// counts when its end became certain at or after `counted_from_ms`, and is
    /// remembered either way: the hub thins its history, which can move the
    /// moment an end became certain past the start of this process. One seen
    /// before changes nothing, whatever `ended` says of it now, and one missing
    /// from `ended` stays counted.
    pub fn absorb<'a>(
        &self,
        window_kind: &str,
        ended: impl IntoIterator<Item = &'a EndedWindow>,
        counted_from_ms: i64,
    ) {
        let mut counted = self.counted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let CountedWindows { resets, totals } = &mut *counted;
        for window in ended {
            let of_account = resets
                .entry((
                    window.agent.clone(),
                    window.account.clone(),
                    window_kind.to_string(),
                ))
                .or_default();
            let same_window = window.reset_at_ms.saturating_sub(RESET_TOLERANCE_MS)
                ..=window.reset_at_ms.saturating_add(RESET_TOLERANCE_MS);
            if of_account.range(same_window).next().is_none() {
                of_account.insert(window.reset_at_ms);
                if window.known_at_ms >= counted_from_ms {
                    totals.record(window);
                }
            }
        }
    }

    /// The totals to export.
    pub fn totals(&self) -> LossTotals {
        let counted = self.counted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        counted.totals.clone()
    }
}

/// Where the limit history comes from: the hub (the server's history route, or
/// the daemon database), never the proxy's own memory (LOSS-INV2).
pub trait LimitHistorySource: Send + Sync {
    /// The stored history of the account-wide window `window_kind` of
    /// `account_id` (`<agent>:<name>`), oldest first. An account or a window
    /// the hub holds nothing of has an empty history; an error is a read that
    /// failed.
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
