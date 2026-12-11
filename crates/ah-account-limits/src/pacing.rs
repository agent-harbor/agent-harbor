// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The 5-hour underutilization score and the other pacing figures
//! (`specs/Account-Limits-Dashboard.md` § Pacing and the underutilization
//! score; milestone AL28, AL-WEBUI-SORT).
//!
//! The score compares how much of an account's rolling five-hour limit is
//! used with how much a linear pace would have used by now:
//!
//! ```text
//! u     = used_percent / 100                       (the account-wide rolling_5h window)
//! L     = window length (window_seconds, else 5 h)
//! start = reset_at - L
//! e     = min(max(now - start, 1 min) / L, 1)      (expected fraction, floored)
//! score = u / e                                    (0 when u == 0)
//! ```
//!
//! A score below 1 means the account is used more slowly than linear pacing
//! (underutilized: listed first by the WebUI's default sort); above 1, faster.
//! An account whose five-hour **or** weekly account-wide window is depleted
//! (`limited`, or at least 100 % used) is `depleted`, the +infinity of the
//! order, and is listed last. An account whose five-hour reading is missing
//! (no window, no `used_percent`, or a used share without a reset time) is
//! `unknown`, between every finite score and the depleted accounts.
//!
//! From the same inputs, [`limit_eta`] projects when a window runs out at
//! the current burn rate (milestone AL44): the burn since the window opened,
//! `u` over the floored elapsed time, reaches the limit at
//! `start + elapsed / u`; before the reset that is `exhausts_at`, else the
//! window resets first (`not_before_reset`). A depleted window is `limited`
//! until its reset, `u = 0` is `idle`, and missing inputs are `unknown`.
//!
//! The depleted accounts are ordered by their group (milestone AL45,
//! [`depletion_key`], [`depleted_order`]): weekly-depleted first by the
//! weekly reset, then five-hour-depleted by the five-hour reset; the
//! by-provider order lists each provider's depleted accounts so, then the
//! rest by the weekly remaining share ([`provider_member_order`]).
//!
//! This is the one definition. The REST server serves it with each account
//! (`AccountLimits.pacing` in `ah-rest-api-contract`), the WebUI view model
//! (`webui/shared/src/viewmodel/account-limits-vm.ts`, `pacingOf`) evaluates
//! the same arithmetic at render time, and account selection
//! (`specs/Credentials-Management.md` § Multi-Account Selection Policy, the
//! 5-hour admission stage) is pointed here as the pacing metric to reuse. The
//! shared vectors in `tests/fixtures/pacing/vectors.json` are checked by both
//! this module's tests and the view model's, so the two cannot drift apart.
//!
//! **No 5-hour limit (milestone AL48).** For an account whose 5-hour limit
//! is absent ([`crate::five_hour_limit`]; a verified Ultra account), the
//! `_with` forms ([`pacing_with`], [`limit_etas_with`],
//! [`depletion_key_with`]) leave the superseded account-wide `rolling_5h`
//! window out and make the weekly window the sole binding: the score is
//! `u / e` over the weekly window ([`PacingBasis::Weekly`]), on the same
//! scale as the 5-hour scores, the account is depleted only by its weekly
//! window, and it has no 5-hour ETA. Any other state reads as before.
//!
//! Everything is computed from windows *as served* at the reader's clock
//! (after [`crate::view_window`]: a rolled-over window reads a presumed 0 %
//! with status `unknown`), so it is a pure function of its inputs; nothing is
//! stored.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::five_hour_limit::FiveHourLimitState;
use crate::model::{FIVE_HOURS_SECONDS, SEVEN_DAYS_SECONDS, WindowKind, WindowStatus};

/// The floor of the elapsed time the score divides by: one minute. Without
/// it a request in the first seconds of a window would score near +infinity
/// (the expected fraction tends to 0), so a freshly opened window would look
/// like the most over-used account of all.
pub const MIN_PACING_ELAPSED_MS: i64 = 60_000;

/// One day, the default length of a `daily` window with no stated length.
const ONE_DAY_SECONDS: i64 = 86_400;

/// The figures of one window the pacing rules read: a borrowed view of a
/// served window, so the server (from its typed rows) and the selection
/// snapshot (from its own) build it without copying strings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PacingWindow<'a> {
    /// The window's period.
    pub kind: WindowKind,
    /// `""` for the account-wide window.
    pub scope: &'a str,
    /// Used share 0-100 as shown (presumed 0 once rolled over).
    pub used_percent: Option<f64>,
    /// Status as shown (`unknown` once rolled over).
    pub status: WindowStatus,
    /// Absolute reset time, Unix milliseconds.
    pub reset_at_ms: Option<i64>,
    /// Window length in seconds, when the source states it.
    pub window_seconds: Option<i64>,
}

impl PacingWindow<'_> {
    /// Whether this is the account-wide window of `kind`.
    fn is_account_wide(&self, kind: WindowKind) -> bool {
        self.kind == kind && self.scope.is_empty()
    }

    /// Whether this is the banked-reset row (milestone AL27), whose
    /// `reset_at_ms` is the next reset's availability, not a limit reset.
    fn is_reset_credits_row(&self) -> bool {
        crate::model::is_reset_credits_window(self.kind, self.scope)
    }
}

/// How an account's five-hour pace reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingState {
    /// A finite score.
    Paced,
    /// No usable five-hour reading; ordered after every finite score.
    Unknown,
    /// The five-hour or weekly account-wide window is depleted: the
    /// +infinity of the order, last.
    Depleted,
}

impl PacingState {
    /// The served spelling (`paced`, `unknown`, `depleted`).
    pub fn as_str(self) -> &'static str {
        match self {
            PacingState::Paced => "paced",
            PacingState::Unknown => "unknown",
            PacingState::Depleted => "depleted",
        }
    }

    /// The rank of the state in the order: paced, unknown, depleted.
    fn rank(self) -> u8 {
        match self {
            PacingState::Paced => 0,
            PacingState::Unknown => 1,
            PacingState::Depleted => 2,
        }
    }
}

/// Which window an account's score is computed on (milestone AL48).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum PacingBasis {
    /// The account-wide `rolling_5h` window: every account whose 5-hour
    /// limit is not absent.
    #[default]
    #[serde(rename = "rolling_5h")]
    Rolling5h,
    /// The account-wide `weekly` window: an account with no 5-hour limit,
    /// whose weekly window is the sole binding.
    #[serde(rename = "weekly")]
    Weekly,
}

impl PacingBasis {
    /// The served spelling (`rolling_5h`, `weekly`).
    pub fn as_str(self) -> &'static str {
        match self {
            PacingBasis::Rolling5h => "rolling_5h",
            PacingBasis::Weekly => "weekly",
        }
    }
}

/// An account's pacing at one moment: the underutilization score, its
/// inputs, and the nearest reset of any of its windows.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Pacing {
    /// Which of the three classes the account falls in.
    pub state: PacingState,
    /// `used_fraction / expected_fraction` for a `paced` account (0 when
    /// nothing is used); `None` otherwise. Always finite and at least 0.
    pub score: Option<f64>,
    /// `u`: the account-wide five-hour window's used share, 0-1 (above 1
    /// only for a depleted window), when it reports one.
    pub used_fraction: Option<f64>,
    /// `e`: the expected fraction the score divides by, the elapsed share
    /// of the five-hour window floored at [`MIN_PACING_ELAPSED_MS`] and
    /// clamped to 1; `None` without a reset time.
    pub expected_fraction: Option<f64>,
    /// For a `depleted` account, the window that is: `rolling_5h` when both
    /// are.
    pub depleted_window: Option<WindowKind>,
    /// The earliest reset still ahead among the account's windows (the
    /// banked-reset row excluded), Unix milliseconds; `None` when no window
    /// states one.
    pub nearest_reset_at_ms: Option<i64>,
    /// The window the score, `used_fraction` and `expected_fraction` are
    /// computed on: `rolling_5h`, or `weekly` for an account with no 5-hour
    /// limit (milestone AL48).
    pub basis: PacingBasis,
}

/// The length of a window of `kind` in milliseconds: its stated
/// `window_seconds`, else the kind's fixed period (`rolling_5h` 5 h,
/// `weekly` 7 d, `daily` 1 d); `None` for a kind with no fixed period and
/// no stated length. A stated length of 0 or less reads as not stated.
pub fn window_length_ms(kind: WindowKind, window_seconds: Option<i64>) -> Option<i64> {
    let seconds = window_seconds.filter(|seconds| *seconds > 0).or(match kind {
        WindowKind::Rolling5h => Some(FIVE_HOURS_SECONDS),
        WindowKind::Weekly => Some(SEVEN_DAYS_SECONDS),
        WindowKind::Daily => Some(ONE_DAY_SECONDS),
        _ => None,
    })?;
    seconds.checked_mul(1_000)
}

/// The share of a window of `kind` that has elapsed at `now_ms`, 0-1: where
/// the dashboard draws its ideal-burn marker (`expected_pct = elapsed /
/// window length × 100`). Unfloored, unlike the score's divisor. `None`
/// without a reset time or a known length.
pub fn expected_fraction(
    kind: WindowKind,
    reset_at_ms: Option<i64>,
    window_seconds: Option<i64>,
    now_ms: i64,
) -> Option<f64> {
    let length_ms = window_length_ms(kind, window_seconds)?;
    let elapsed_ms = elapsed_ms(reset_at_ms?, length_ms, now_ms);
    Some((elapsed_ms as f64 / length_ms as f64).clamp(0.0, 1.0))
}

/// `now - (reset - length)`, saturating.
fn elapsed_ms(reset_at_ms: i64, length_ms: i64, now_ms: i64) -> i64 {
    now_ms.saturating_sub(reset_at_ms.saturating_sub(length_ms))
}

/// Whether a window is depleted: `limited`, or at least 100 % used.
pub fn is_depleted(window: &PacingWindow<'_>) -> bool {
    window.status == WindowStatus::Limited
        || window.used_percent.is_some_and(|used| used.is_finite() && used >= 100.0)
}

/// The earliest reset after `now_ms` among `windows`, leaving out the
/// banked-reset row (its time is when a reset becomes claimable, not when a
/// limit resets). A reset at or before `now_ms` has passed and is not
/// "nearest".
pub fn nearest_reset_at_ms(windows: &[PacingWindow<'_>], now_ms: i64) -> Option<i64> {
    windows
        .iter()
        .filter(|window| !window.is_reset_credits_row())
        .filter_map(|window| window.reset_at_ms)
        .filter(|reset| *reset > now_ms)
        .min()
}

/// An account's pacing at `now_ms`, from its windows as served (spec § Pacing
/// and the underutilization score), with no knowledge of its 5-hour limit's
/// state: [`pacing_with`] and [`FiveHourLimitState::Unknown`].
pub fn pacing(windows: &[PacingWindow<'_>], now_ms: i64) -> Pacing {
    pacing_with(windows, now_ms, FiveHourLimitState::Unknown)
}

/// `windows` without the account-wide `rolling_5h` window when the 5-hour
/// limit is absent (milestone AL48): that row is superseded, and no rule
/// reads it. Every window otherwise.
pub fn binding_windows<'a>(
    windows: &[PacingWindow<'a>],
    five_hour: FiveHourLimitState,
) -> Vec<PacingWindow<'a>> {
    windows
        .iter()
        .filter(|window| {
            five_hour != FiveHourLimitState::Absent
                || !window.is_account_wide(WindowKind::Rolling5h)
        })
        .copied()
        .collect()
}

/// An account's pacing at `now_ms`, from its windows as served and the state
/// of its 5-hour limit (spec § Pacing and the underutilization score; §
/// Accounts with no 5-hour limit). When the limit is absent the superseded
/// 5-hour window is left out and the score is computed on the weekly window
/// ([`PacingBasis::Weekly`]); otherwise this is the AL28 rule.
pub fn pacing_with(
    windows: &[PacingWindow<'_>],
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> Pacing {
    let windows = binding_windows(windows, five_hour_limit);
    let windows = windows.as_slice();
    let nearest_reset_at_ms = nearest_reset_at_ms(windows, now_ms);
    let five_hour = windows.iter().find(|window| window.is_account_wide(WindowKind::Rolling5h));
    let weekly = windows.iter().find(|window| window.is_account_wide(WindowKind::Weekly));
    // The binding window the score reads: the weekly one when the 5-hour
    // limit is absent (the 5-hour row was left out above).
    let (basis, binding) = if five_hour_limit == FiveHourLimitState::Absent {
        (PacingBasis::Weekly, weekly)
    } else {
        (PacingBasis::Rolling5h, five_hour)
    };
    let used_fraction = binding
        .and_then(|window| window.used_percent)
        .filter(|used| used.is_finite())
        .map(|used| used.max(0.0) / 100.0);

    let depleted_window = if five_hour.is_some_and(is_depleted) {
        Some(WindowKind::Rolling5h)
    } else if weekly.is_some_and(is_depleted) {
        Some(WindowKind::Weekly)
    } else {
        None
    };

    // The divisor: the elapsed share of the binding window, floored so an
    // early request scores finite, and clamped at the window's end (a reset
    // time already passed reads as the whole window elapsed).
    let expected_fraction = binding.and_then(|window| {
        let length_ms = window_length_ms(window.kind, window.window_seconds)?;
        let elapsed = elapsed_ms(window.reset_at_ms?, length_ms, now_ms).max(MIN_PACING_ELAPSED_MS);
        Some((elapsed as f64 / length_ms as f64).min(1.0))
    });

    let (state, score) = if depleted_window.is_some() {
        (PacingState::Depleted, None)
    } else {
        match (used_fraction, expected_fraction) {
            // Nothing used is the most underutilized an account can be, with
            // or without a reset time.
            (Some(0.0), _) => (PacingState::Paced, Some(0.0)),
            (Some(used), Some(expected)) => (PacingState::Paced, Some(used / expected)),
            _ => (PacingState::Unknown, None),
        }
    };

    Pacing {
        state,
        score,
        used_fraction,
        expected_fraction,
        depleted_window,
        nearest_reset_at_ms,
        basis,
    }
}

// ---------------------------------------------------------------------------
// The ETA to a limit (milestone AL44)
// ---------------------------------------------------------------------------

/// When a window runs out at the current burn rate, in classes (milestone
/// AL44; spec § "Pacing and the underutilization score", "The ETA to a
/// limit").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitEtaState {
    /// The projection reaches the limit before the window resets, at
    /// [`LimitEta::at_ms`].
    ExhaustsAt,
    /// The projection reaches the limit at or after the reset: the window
    /// resets first.
    NotBeforeReset,
    /// The window is depleted (`limited`, or at least 100 % used): limited
    /// until [`LimitEta::at_ms`], its reset, when known.
    Limited,
    /// Nothing is used (`u = 0`, a presumed reset included): there is no
    /// burn to project.
    Idle,
    /// No share, or a share without a reset time or a known length: the
    /// window's start, and so the rate, is not known.
    Unknown,
}

impl LimitEtaState {
    /// The served spelling (`exhausts_at`, `not_before_reset`, `limited`,
    /// `idle`, `unknown`).
    pub fn as_str(self) -> &'static str {
        match self {
            LimitEtaState::ExhaustsAt => "exhausts_at",
            LimitEtaState::NotBeforeReset => "not_before_reset",
            LimitEtaState::Limited => "limited",
            LimitEtaState::Idle => "idle",
            LimitEtaState::Unknown => "unknown",
        }
    }
}

/// A window's ETA to its limit at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitEta {
    /// The class.
    pub state: LimitEtaState,
    /// For `exhausts_at`, the projected exhaustion; for `limited`, the reset
    /// the limit holds until (`None` when the provider gave none). `None`
    /// for every other class. Unix milliseconds.
    pub at_ms: Option<i64>,
}

/// The ETA to the limit of one window at `now_ms`, from the inputs of the
/// pacing score (spec § "Pacing and the underutilization score", "The ETA to
/// a limit"): with `u` the used share (0-1), `L` the window length and
/// `start = reset_at - L`, the burn since the window opened projects the
/// limit at
///
/// ```text
/// elapsed   = max(now - start, 1 min)          (the score's floor)
/// exhausted = start + elapsed / u
/// ```
///
/// `exhausts_at` when that is before `reset_at`, else `not_before_reset`.
/// A depleted window is `limited` until its reset; `u = 0` (a rolled-over
/// window's presumed 0 included) is `idle`; a window with no share, or a
/// share without a reset time or a known length, is `unknown`. Since
/// `u < 1` below depletion and `elapsed >= now - start`, `exhausted` is never
/// before `now`.
pub fn limit_eta(window: &PacingWindow<'_>, now_ms: i64) -> LimitEta {
    let unknown = LimitEta {
        state: LimitEtaState::Unknown,
        at_ms: None,
    };
    if is_depleted(window) {
        return LimitEta {
            state: LimitEtaState::Limited,
            at_ms: window.reset_at_ms,
        };
    }
    let Some(used) = window.used_percent.filter(|used| used.is_finite()) else {
        return unknown;
    };
    let used_fraction = used.max(0.0) / 100.0;
    if used_fraction == 0.0 {
        return LimitEta {
            state: LimitEtaState::Idle,
            at_ms: None,
        };
    }
    let (Some(reset_at_ms), Some(length_ms)) = (
        window.reset_at_ms,
        window_length_ms(window.kind, window.window_seconds),
    ) else {
        return unknown;
    };
    let start_ms = reset_at_ms.saturating_sub(length_ms);
    let elapsed_ms = now_ms.saturating_sub(start_ms).max(MIN_PACING_ELAPSED_MS);
    // Rounded to the millisecond, so a projection that lands on the reset
    // within floating-point error reads as the reset (`not_before_reset`).
    // An `f64` to `i64` cast saturates.
    let to_limit_ms = (elapsed_ms as f64 / used_fraction).round() as i64;
    let exhausted_at_ms = start_ms.saturating_add(to_limit_ms);
    if exhausted_at_ms >= reset_at_ms {
        LimitEta {
            state: LimitEtaState::NotBeforeReset,
            at_ms: None,
        }
    } else {
        LimitEta {
            state: LimitEtaState::ExhaustsAt,
            at_ms: Some(exhausted_at_ms),
        }
    }
}

/// The ETAs of an account's account-wide `rolling_5h` and `weekly` windows
/// ([`limit_eta`]): what the dashboard shows beside each bar. `None` for a
/// window the account does not report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitEtas {
    /// The account-wide `rolling_5h` window's.
    pub rolling_5h: Option<LimitEta>,
    /// The account-wide `weekly` window's.
    pub weekly: Option<LimitEta>,
}

/// [`LimitEtas`] of `windows` (as served) at `now_ms`.
pub fn limit_etas(windows: &[PacingWindow<'_>], now_ms: i64) -> LimitEtas {
    limit_etas_with(windows, now_ms, FiveHourLimitState::Unknown)
}

/// [`LimitEtas`] of `windows` at `now_ms` given the state of the 5-hour
/// limit: an absent limit has no 5-hour ETA (milestone AL48).
pub fn limit_etas_with(
    windows: &[PacingWindow<'_>],
    now_ms: i64,
    five_hour_limit: FiveHourLimitState,
) -> LimitEtas {
    let windows = binding_windows(windows, five_hour_limit);
    let of = |kind| {
        windows
            .iter()
            .find(|window| window.is_account_wide(kind))
            .map(|window| limit_eta(window, now_ms))
    };
    LimitEtas {
        rolling_5h: of(WindowKind::Rolling5h),
        weekly: of(WindowKind::Weekly),
    }
}

/// The underutilization order of two accounts' pacing: finite scores
/// ascending, then `unknown`, then `depleted`. Equal elements compare equal;
/// callers break ties by account id (`.then_with(|| a_id.cmp(b_id))`) so the
/// order is total and deterministic.
pub fn pacing_order(a: &Pacing, b: &Pacing) -> Ordering {
    a.state.rank().cmp(&b.state.rank()).then_with(|| match (a.score, b.score) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        _ => Ordering::Equal,
    })
}

// ---------------------------------------------------------------------------
// The depleted groups and the by-provider order (milestone AL45)
// ---------------------------------------------------------------------------

/// Which depleted group an account falls in (milestone AL45, operator request
/// 2026-11-02; spec § "Pacing and the underutilization score", "Order" and
/// "The other orders"). Unlike [`Pacing::depleted_window`], which names
/// `rolling_5h` when both windows are, a depleted **weekly** window decides
/// the group whatever the five-hour window reads: the account cannot be used
/// until the weekly reset, so that reset is what the operator waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DepletedGroup {
    /// The account-wide weekly window is depleted.
    Weekly,
    /// The account-wide five-hour window is depleted and the weekly is not.
    FiveHour,
}

/// The figures the depleted-group and by-provider orders read, from an
/// account's windows as served at the reader's clock (milestone AL45).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepletionKey {
    /// The account's depleted group; `None` when neither account-wide window
    /// is depleted.
    pub group: Option<DepletedGroup>,
    /// The depleted window's `reset_at_ms` (the weekly window's for
    /// [`DepletedGroup::Weekly`], the five-hour window's for
    /// [`DepletedGroup::FiveHour`]); `None` when the provider stated none, or
    /// when the account is not depleted.
    pub reset_at_ms: Option<i64>,
    /// `100 - used_percent` of the account-wide weekly window (a negative
    /// reading counts as 0 used), when it reports a finite share.
    pub weekly_remaining_percent: Option<f64>,
}

/// The [`DepletionKey`] of an account's windows (as served at the reader's
/// clock, so a rolled-over window reads its presumed 0 % and is not
/// depleted).
pub fn depletion_key(windows: &[PacingWindow<'_>]) -> DepletionKey {
    depletion_key_with(windows, FiveHourLimitState::Unknown)
}

/// [`depletion_key`] given the state of the 5-hour limit: an account with no
/// 5-hour limit can only be weekly-depleted (milestone AL48), whatever its
/// superseded 5-hour row read.
pub fn depletion_key_with(
    windows: &[PacingWindow<'_>],
    five_hour_limit: FiveHourLimitState,
) -> DepletionKey {
    let windows = binding_windows(windows, five_hour_limit);
    let five_hour = windows.iter().find(|window| window.is_account_wide(WindowKind::Rolling5h));
    let weekly = windows.iter().find(|window| window.is_account_wide(WindowKind::Weekly));
    let (group, reset_at_ms) = match (weekly, five_hour) {
        (Some(weekly), _) if is_depleted(weekly) => {
            (Some(DepletedGroup::Weekly), weekly.reset_at_ms)
        }
        (_, Some(five_hour)) if is_depleted(five_hour) => {
            (Some(DepletedGroup::FiveHour), five_hour.reset_at_ms)
        }
        _ => (None, None),
    };
    let weekly_remaining_percent = weekly
        .and_then(|window| window.used_percent)
        .filter(|used| used.is_finite())
        .map(|used| 100.0 - used.max(0.0));
    DepletionKey {
        group,
        reset_at_ms,
        weekly_remaining_percent,
    }
}

/// The rank of a depleted group: weekly-depleted, then five-hour-depleted,
/// then not depleted.
fn depleted_group_rank(group: Option<DepletedGroup>) -> u8 {
    match group {
        Some(DepletedGroup::Weekly) => 0,
        Some(DepletedGroup::FiveHour) => 1,
        None => 2,
    }
}

/// Ascending, with `None` after every value.
fn none_last<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The order inside the depleted accounts (milestone AL45): weekly-depleted
/// accounts first, by the weekly window's reset soonest first; then
/// five-hour-depleted accounts, by the five-hour reset soonest first; a
/// group's accounts with no stated reset last in it. Two accounts that are
/// not depleted compare equal (a depleted account before one that is not).
/// The underutilization order applies it to its depleted tail, after
/// [`pacing_order`]; callers break the remaining ties by account id.
pub fn depleted_order(a: &DepletionKey, b: &DepletionKey) -> Ordering {
    depleted_group_rank(a.group)
        .cmp(&depleted_group_rank(b.group))
        .then_with(|| none_last(a.reset_at_ms, b.reset_at_ms))
}

/// The order of the accounts **within one provider** of the by-provider
/// order (milestone AL45): [`depleted_order`]'s depleted groups first, then
/// the accounts that are not depleted by the weekly window's remaining share,
/// most remaining first, an account with no weekly reading last. Callers
/// group by limit provider before it and break ties by account id after it.
pub fn provider_member_order(a: &DepletionKey, b: &DepletionKey) -> Ordering {
    depleted_order(a, b).then_with(|| {
        if a.group.is_some() {
            return Ordering::Equal;
        }
        match (a.weekly_remaining_percent, b.weekly_remaining_percent) {
            (Some(a), Some(b)) => b.total_cmp(&a),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RESET_CREDITS_SCOPE;

    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    /// 2026-10-21T12:00:00Z, the invented clock of every test.
    const NOW: i64 = 1_792_584_000_000;

    fn five_hour(used: Option<f64>, reset_in_ms: Option<i64>) -> PacingWindow<'static> {
        PacingWindow {
            kind: WindowKind::Rolling5h,
            scope: "",
            used_percent: used,
            status: WindowStatus::Ok,
            reset_at_ms: reset_in_ms.map(|delta| NOW + delta),
            window_seconds: Some(FIVE_HOURS_SECONDS),
        }
    }

    fn weekly(used: f64, status: WindowStatus) -> PacingWindow<'static> {
        PacingWindow {
            kind: WindowKind::Weekly,
            scope: "",
            used_percent: Some(used),
            status,
            reset_at_ms: Some(NOW + 3 * 24 * HOUR),
            window_seconds: Some(SEVEN_DAYS_SECONDS),
        }
    }

    fn close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("a value");
        assert!((actual - expected).abs() < 1e-12, "{actual} != {expected}");
    }

    #[test]
    fn test_al28_midpoint_pacing_scores_used_over_elapsed() {
        // Half the window elapsed (reset 2h30m ahead of a 5h window).
        let at_pace = pacing(&[five_hour(Some(50.0), Some(150 * MINUTE))], NOW);
        assert_eq!(at_pace.state, PacingState::Paced);
        close(at_pace.expected_fraction, 0.5);
        close(at_pace.used_fraction, 0.5);
        close(at_pace.score, 1.0);
        let under = pacing(&[five_hour(Some(20.0), Some(150 * MINUTE))], NOW);
        close(under.score, 0.4);
        let over = pacing(&[five_hour(Some(80.0), Some(150 * MINUTE))], NOW);
        close(over.score, 1.6);
        assert_eq!(pacing_order(&under, &at_pace), Ordering::Less);
        assert_eq!(pacing_order(&over, &at_pace), Ordering::Greater);
    }

    #[test]
    fn test_al28_nothing_used_scores_zero_with_or_without_a_reset() {
        let fresh = pacing(&[five_hour(Some(0.0), Some(5 * HOUR))], NOW);
        assert_eq!((fresh.state, fresh.score), (PacingState::Paced, Some(0.0)));
        let no_reset = pacing(&[five_hour(Some(0.0), None)], NOW);
        assert_eq!(
            (no_reset.state, no_reset.score),
            (PacingState::Paced, Some(0.0))
        );
        assert_eq!(no_reset.expected_fraction, None);
        // A negative reading is not "less than nothing".
        let negative = pacing(&[five_hour(Some(-3.0), Some(HOUR))], NOW);
        assert_eq!(negative.score, Some(0.0));
    }

    #[test]
    fn test_al28_a_window_that_just_started_is_floored_at_one_minute() {
        // Reset exactly one window ahead: nothing elapsed. 1 % used is then
        // 1 % over one minute of 300, a finite 3.0, never +infinity.
        let started = pacing(&[five_hour(Some(1.0), Some(5 * HOUR))], NOW);
        assert_eq!(started.state, PacingState::Paced);
        close(started.expected_fraction, 1.0 / 300.0);
        close(started.score, 3.0);
        // A reset more than a window ahead (clock skew) floors the same way.
        let skewed = pacing(&[five_hour(Some(1.0), Some(6 * HOUR))], NOW);
        close(skewed.score, 3.0);
        // Thirty seconds in is still the floor; two minutes in is not.
        let thirty_seconds = pacing(&[five_hour(Some(1.0), Some(5 * HOUR - 30_000))], NOW);
        close(thirty_seconds.score, 3.0);
        let two_minutes = pacing(&[five_hour(Some(1.0), Some(5 * HOUR - 2 * MINUTE))], NOW);
        close(two_minutes.score, 1.5);
    }

    #[test]
    fn test_al28_a_depleted_five_hour_or_weekly_window_sorts_last() {
        let five_full = pacing(&[five_hour(Some(100.0), Some(HOUR))], NOW);
        assert_eq!(five_full.state, PacingState::Depleted);
        assert_eq!(five_full.score, None);
        assert_eq!(five_full.depleted_window, Some(WindowKind::Rolling5h));
        // Over 100 % while a limit is exceeded.
        let over = pacing(&[five_hour(Some(104.0), Some(HOUR))], NOW);
        assert_eq!(over.state, PacingState::Depleted);
        let weekly_full = pacing(
            &[
                five_hour(Some(5.0), Some(HOUR)),
                weekly(100.0, WindowStatus::Warning),
            ],
            NOW,
        );
        assert_eq!(weekly_full.state, PacingState::Depleted);
        assert_eq!(weekly_full.depleted_window, Some(WindowKind::Weekly));
        // Weekly depletion overrides even an unused five-hour window.
        let idle_but_weekly = pacing(
            &[
                five_hour(Some(0.0), Some(HOUR)),
                weekly(100.0, WindowStatus::Limited),
            ],
            NOW,
        );
        assert_eq!(idle_but_weekly.state, PacingState::Depleted);
        // And it orders after an unknown and after any finite score.
        let unknown = pacing(&[], NOW);
        let busy = pacing(&[five_hour(Some(99.0), Some(4 * HOUR))], NOW);
        assert_eq!(pacing_order(&weekly_full, &unknown), Ordering::Greater);
        assert_eq!(pacing_order(&weekly_full, &busy), Ordering::Greater);
        assert_eq!(pacing_order(&weekly_full, &five_full), Ordering::Equal);
    }

    #[test]
    fn test_al28_a_limited_status_is_depleted_whatever_the_share() {
        let mut limited = five_hour(Some(62.0), Some(HOUR));
        limited.status = WindowStatus::Limited;
        let read = pacing(&[limited], NOW);
        assert_eq!(read.state, PacingState::Depleted);
        assert_eq!(read.depleted_window, Some(WindowKind::Rolling5h));
        // A limited weekly with no share at all is depleted too.
        let mut weekly_limited = weekly(0.0, WindowStatus::Limited);
        weekly_limited.used_percent = None;
        let read = pacing(&[five_hour(Some(10.0), Some(HOUR)), weekly_limited], NOW);
        assert_eq!(read.state, PacingState::Depleted);
        // Negative control: a warning (80 %) is not depleted.
        let mut warning = five_hour(Some(85.0), Some(HOUR));
        warning.status = WindowStatus::Warning;
        assert_eq!(pacing(&[warning], NOW).state, PacingState::Paced);
    }

    #[test]
    fn test_al28_unknown_data_orders_between_finite_scores_and_depleted() {
        // No windows at all, no five-hour window (only a monthly allowance),
        // no share, and a share with no reset time.
        let monthly = PacingWindow {
            kind: WindowKind::Monthly,
            scope: "",
            used_percent: Some(30.0),
            status: WindowStatus::Ok,
            reset_at_ms: Some(NOW + 10 * 24 * HOUR),
            window_seconds: None,
        };
        let scoped_five_hour = PacingWindow {
            scope: "opus",
            ..five_hour(Some(10.0), Some(HOUR))
        };
        for windows in [
            vec![],
            vec![monthly],
            vec![scoped_five_hour],
            vec![five_hour(None, Some(HOUR))],
            vec![five_hour(Some(40.0), None)],
        ] {
            let read = pacing(&windows, NOW);
            assert_eq!(read.state, PacingState::Unknown, "{windows:?}");
            assert_eq!(read.score, None);
        }
        let unknown = pacing(&[], NOW);
        let heavy = pacing(&[five_hour(Some(99.0), Some(4 * HOUR + 59 * MINUTE))], NOW);
        assert!(heavy.score.is_some_and(|score| score > 50.0));
        assert_eq!(pacing_order(&heavy, &unknown), Ordering::Less);
    }

    #[test]
    fn test_al28_a_reset_already_passed_clamps_at_the_window_end() {
        // Observed after its reset time (no rollover presumed): the whole
        // window counts as elapsed, so the score is the used share itself.
        let read = pacing(&[five_hour(Some(70.0), Some(-30 * MINUTE))], NOW);
        close(read.expected_fraction, 1.0);
        close(read.score, 0.7);
        assert_eq!(read.nearest_reset_at_ms, None);
        // The marker clamps the same way, and at 0 before the window opens.
        assert_eq!(
            expected_fraction(WindowKind::Rolling5h, Some(NOW - HOUR), None, NOW),
            Some(1.0)
        );
        assert_eq!(
            expected_fraction(WindowKind::Weekly, Some(NOW + 8 * 24 * HOUR), None, NOW),
            Some(0.0)
        );
    }

    #[test]
    fn test_al28_equal_scores_tie_and_callers_break_ties_by_account_id() {
        let a = pacing(&[five_hour(Some(30.0), Some(150 * MINUTE))], NOW);
        let b = pacing(&[five_hour(Some(30.0), Some(150 * MINUTE))], NOW);
        assert_eq!(pacing_order(&a, &b), Ordering::Equal);
        let mut accounts = [
            ("codex:b", b),
            ("claude:a", a),
            ("codex:a", pacing(&[], NOW)),
        ];
        accounts.sort_by(|(a_id, a), (b_id, b)| pacing_order(a, b).then_with(|| a_id.cmp(b_id)));
        let order: Vec<&str> = accounts.iter().map(|(id, _)| *id).collect();
        assert_eq!(order, ["claude:a", "codex:b", "codex:a"]);
    }

    #[test]
    fn test_al28_the_marker_is_elapsed_over_length_and_defaults_by_kind() {
        // Midpoint of a five-hour window, a stated length, and a weekly window
        // with no stated length two days in.
        assert_eq!(
            expected_fraction(WindowKind::Rolling5h, Some(NOW + 150 * MINUTE), None, NOW),
            Some(0.5)
        );
        assert_eq!(
            expected_fraction(WindowKind::Other, Some(NOW + HOUR), Some(4 * 3_600), NOW),
            Some(0.75)
        );
        close(
            expected_fraction(WindowKind::Weekly, Some(NOW + 5 * 24 * HOUR), None, NOW),
            2.0 / 7.0,
        );
        // No reset, a kind with no period and no length, or a length of 0.
        assert_eq!(expected_fraction(WindowKind::Weekly, None, None, NOW), None);
        assert_eq!(
            expected_fraction(WindowKind::Monthly, Some(NOW + HOUR), None, NOW),
            None
        );
        assert_eq!(
            expected_fraction(WindowKind::Monthly, Some(NOW + HOUR), Some(0), NOW),
            None
        );
    }

    /// The vectors the WebUI view model is checked against too
    /// (`webui/app/src/viewmodel/__tests__/account-limits-vm.test.ts`).
    const SHARED_VECTORS: &str = include_str!("../tests/fixtures/pacing/vectors.json");

    fn optional_close(name: &str, field: &str, actual: Option<f64>, expected: &serde_json::Value) {
        match (actual, expected.as_f64()) {
            (None, None) => assert!(expected.is_null(), "{name}: {field} is not a number"),
            (Some(actual), Some(expected)) => {
                assert!(
                    (actual - expected).abs() < 1e-9,
                    "{name}: {field} {actual} != {expected}"
                )
            }
            (actual, _) => panic!("{name}: {field} {actual:?} != {expected}"),
        }
    }

    #[test]
    fn test_al28_the_shared_vectors_hold_for_the_server_rule() {
        let fixture: serde_json::Value = serde_json::from_str(SHARED_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 10, "the fixture lost its vectors");
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let rows = vector["windows"].as_array().expect("windows");
            let windows: Vec<PacingWindow<'_>> = rows
                .iter()
                .map(|row| PacingWindow {
                    kind: WindowKind::parse(row["window_kind"].as_str().expect("kind"))
                        .expect("a known kind"),
                    scope: row["scope"].as_str().expect("scope"),
                    used_percent: row["used_percent"].as_f64(),
                    status: WindowStatus::parse(row["status"].as_str().expect("status"))
                        .expect("a known status"),
                    reset_at_ms: row["reset_at_ms"].as_i64(),
                    window_seconds: row["window_seconds"].as_i64(),
                })
                .collect();
            let read = pacing(&windows, now_ms);
            let expected = &vector["expected"];
            assert_eq!(read.state.as_str(), expected["state"], "{name}: state");
            optional_close(name, "score", read.score, &expected["score"]);
            optional_close(
                name,
                "used_fraction",
                read.used_fraction,
                &expected["used_fraction"],
            );
            optional_close(
                name,
                "expected_fraction",
                read.expected_fraction,
                &expected["expected_fraction"],
            );
            assert_eq!(
                read.depleted_window.map(WindowKind::as_str),
                expected["depleted_window"].as_str(),
                "{name}: depleted_window"
            );
            assert_eq!(
                read.nearest_reset_at_ms,
                expected["nearest_reset_at_ms"].as_i64(),
                "{name}: nearest_reset_at_ms"
            );
        }
    }

    /// The AL48 vectors (accounts with no 5-hour limit), which the dense
    /// table's tests and the WebUI view model's read too.
    const FIVE_HOUR_LIMIT_VECTORS: &str =
        include_str!("../tests/fixtures/pacing/five_hour_limit_vectors.json");

    fn vector_windows(rows: &[serde_json::Value]) -> Vec<PacingWindow<'_>> {
        rows.iter()
            .map(|row| PacingWindow {
                kind: WindowKind::parse(row["window_kind"].as_str().expect("kind"))
                    .expect("a known kind"),
                scope: row["scope"].as_str().expect("scope"),
                used_percent: row["used_percent"].as_f64(),
                status: WindowStatus::parse(row["status"].as_str().expect("status"))
                    .expect("a known status"),
                reset_at_ms: row["reset_at_ms"].as_i64(),
                window_seconds: row["window_seconds"].as_i64(),
            })
            .collect()
    }

    fn vector_eta(name: &str, kind: &str, actual: Option<LimitEta>, expected: &serde_json::Value) {
        match actual {
            None => assert!(expected.is_null(), "{name}: {kind} ETA missing"),
            Some(eta) => {
                assert_eq!(
                    eta.state.as_str(),
                    expected["state"],
                    "{name}: {kind} ETA state"
                );
                assert_eq!(
                    eta.at_ms,
                    expected["at_ms"].as_i64(),
                    "{name}: {kind} ETA at"
                );
            }
        }
    }

    #[test]
    fn test_al48_the_shared_vectors_hold_for_accounts_with_no_five_hour_limit() {
        let fixture: serde_json::Value =
            serde_json::from_str(FIVE_HOUR_LIMIT_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let mut checked = 0;
        for vector in fixture["vectors"].as_array().expect("vectors") {
            let mut ranked: Vec<(String, Pacing, DepletionKey)> = Vec::new();
            for account in vector["accounts"].as_array().expect("accounts") {
                let name = account["account_id"].as_str().expect("id");
                let state = account["five_hour_limit"]["state"]
                    .as_str()
                    .map_or(FiveHourLimitState::Unknown, FiveHourLimitState::parse);
                let windows = vector_windows(account["windows"].as_array().expect("windows"));
                let expected = &account["expected"];
                let read = pacing_with(&windows, now_ms, state);
                let served = &expected["pacing"];
                assert_eq!(read.state.as_str(), served["state"], "{name}: state");
                assert_eq!(read.basis.as_str(), served["basis"], "{name}: basis");
                optional_close(name, "score", read.score, &served["score"]);
                optional_close(
                    name,
                    "used_fraction",
                    read.used_fraction,
                    &served["used_fraction"],
                );
                optional_close(
                    name,
                    "expected_fraction",
                    read.expected_fraction,
                    &served["expected_fraction"],
                );
                assert_eq!(
                    read.depleted_window.map(WindowKind::as_str),
                    served["depleted_window"].as_str(),
                    "{name}: depleted_window"
                );
                assert_eq!(
                    read.nearest_reset_at_ms,
                    served["nearest_reset_at_ms"].as_i64(),
                    "{name}: nearest_reset_at_ms"
                );
                let etas = limit_etas_with(&windows, now_ms, state);
                vector_eta(
                    name,
                    "5h",
                    etas.rolling_5h,
                    &expected["limit_eta"]["rolling_5h"],
                );
                vector_eta(
                    name,
                    "weekly",
                    etas.weekly,
                    &expected["limit_eta"]["weekly"],
                );
                let key = depletion_key_with(&windows, state);
                let group = key.group.map(|group| match group {
                    DepletedGroup::Weekly => "weekly",
                    DepletedGroup::FiveHour => "five_hour",
                });
                assert_eq!(group, expected["depleted_group"].as_str(), "{name}: group");
                optional_close(
                    name,
                    "weekly_remaining_percent",
                    key.weekly_remaining_percent,
                    &expected["weekly_remaining_percent"],
                );
                let tier = crate::ClaudePlanTier::of(account["plan_tier"].as_str());
                assert_eq!(tier.as_str(), expected["plan"]["tier"], "{name}: tier");
                assert_eq!(
                    crate::ClaudePlanTier::label(account["plan_tier"].as_str()).as_deref(),
                    expected["plan"]["label"].as_str(),
                    "{name}: label"
                );
                assert_eq!(
                    crate::verified(state, tier),
                    expected["verified"].as_bool(),
                    "{name}: verified"
                );
                ranked.push((name.to_string(), read, key));
                checked += 1;
            }
            ranked.sort_by(|(a_id, a, a_key), (b_id, b, b_key)| {
                pacing_order(a, b)
                    .then_with(|| depleted_order(a_key, b_key))
                    .then_with(|| a_id.cmp(b_id))
            });
            let order: Vec<&str> = ranked.iter().map(|(id, ..)| id.as_str()).collect();
            let expected: Vec<&str> = vector["expected"]["underutilization"]
                .as_array()
                .expect("order")
                .iter()
                .map(|id| id.as_str().expect("id"))
                .collect();
            assert_eq!(order, expected, "the underutilization order");
            ranked.sort_by(|(a_id, _, a_key), (b_id, _, b_key)| {
                provider_member_order(a_key, b_key).then_with(|| a_id.cmp(b_id))
            });
            let order: Vec<&str> = ranked.iter().map(|(id, ..)| id.as_str()).collect();
            let expected: Vec<&str> = vector["expected"]["provider"][0]["accounts"]
                .as_array()
                .expect("order")
                .iter()
                .map(|id| id.as_str().expect("id"))
                .collect();
            assert_eq!(order, expected, "the by-provider order");
        }
        assert!(checked >= 9, "the fixture lost its accounts");
    }

    #[test]
    fn test_al48_an_absent_five_hour_limit_binds_on_the_weekly_window_alone() {
        // A verified account's superseded 5-hour row at 90 % two hours before
        // its reset, beside a weekly window two days in at 10 %.
        let windows = [
            five_hour(Some(90.0), Some(2 * HOUR)),
            PacingWindow {
                kind: WindowKind::Weekly,
                scope: "",
                used_percent: Some(10.0),
                status: WindowStatus::Ok,
                reset_at_ms: Some(NOW + 5 * DAY),
                window_seconds: None,
            },
        ];
        let absent = pacing_with(&windows, NOW, FiveHourLimitState::Absent);
        assert_eq!(absent.basis, PacingBasis::Weekly);
        close(absent.score, 0.1 / (2.0 / 7.0));
        assert_eq!(absent.nearest_reset_at_ms, Some(NOW + 5 * DAY));
        // Present and unknown read the 5-hour window, as before AL48.
        for state in [FiveHourLimitState::Present, FiveHourLimitState::Unknown] {
            let read = pacing_with(&windows, NOW, state);
            assert_eq!(read.basis, PacingBasis::Rolling5h);
            close(read.score, 0.9 / 0.6);
            assert_eq!(read, pacing(&windows, NOW));
        }
        // A superseded depleted 5-hour row never depletes the account, and
        // never puts it in the 5h-depleted group.
        let mut out = windows;
        out[0].status = WindowStatus::Limited;
        out[0].used_percent = Some(100.0);
        let read = pacing_with(&out, NOW, FiveHourLimitState::Absent);
        assert_eq!(read.state, PacingState::Paced);
        assert_eq!(
            depletion_key_with(&out, FiveHourLimitState::Absent).group,
            None
        );
        assert_eq!(
            depletion_key_with(&out, FiveHourLimitState::Unknown).group,
            Some(DepletedGroup::FiveHour)
        );
        assert_eq!(
            limit_etas_with(&out, NOW, FiveHourLimitState::Absent).rolling_5h,
            None
        );
    }

    #[test]
    fn test_al44_the_eta_projects_the_burn_since_the_window_opened() {
        // One hour into a 5-hour window at 50 %: the limit two hours after
        // the window opened, an hour from now, three hours before the reset.
        let over = limit_eta(&five_hour(Some(50.0), Some(4 * HOUR)), NOW);
        assert_eq!(over.state, LimitEtaState::ExhaustsAt);
        assert_eq!(over.at_ms, Some(NOW + HOUR));
        // On pace (40 % two hours in) the projection lands on the reset:
        // the window resets first.
        let on_pace = limit_eta(&five_hour(Some(40.0), Some(3 * HOUR)), NOW);
        assert_eq!(
            (on_pace.state, on_pace.at_ms),
            (LimitEtaState::NotBeforeReset, None)
        );
        let under = limit_eta(&five_hour(Some(20.0), Some(150 * MINUTE)), NOW);
        assert_eq!(under.state, LimitEtaState::NotBeforeReset);
        // A projection is never before now.
        let heavy = limit_eta(&five_hour(Some(99.0), Some(4 * HOUR)), NOW);
        assert_eq!(heavy.state, LimitEtaState::ExhaustsAt);
        assert!(heavy.at_ms.is_some_and(|at| at > NOW));
    }

    #[test]
    fn test_al44_the_eta_edge_cases() {
        // u = 0, with or without a reset: no burn.
        for window in [five_hour(Some(0.0), Some(HOUR)), five_hour(Some(0.0), None)] {
            assert_eq!(limit_eta(&window, NOW).state, LimitEtaState::Idle);
        }
        // u >= 1 or a limited status: limited until the reset.
        let full = limit_eta(&five_hour(Some(100.0), Some(HOUR)), NOW);
        assert_eq!(
            (full.state, full.at_ms),
            (LimitEtaState::Limited, Some(NOW + HOUR))
        );
        let mut limited = five_hour(Some(62.0), Some(HOUR));
        limited.status = WindowStatus::Limited;
        assert_eq!(limit_eta(&limited, NOW).state, LimitEtaState::Limited);
        // The elapsed floor: 1 % in a window that just opened projects the
        // limit 100 minutes after it opened, not now.
        let started = limit_eta(&five_hour(Some(1.0), Some(5 * HOUR)), NOW);
        assert_eq!(started.at_ms, Some(NOW + 100 * MINUTE));
        // A rolled-over window, as served: a presumed 0 % with status
        // unknown, its reset behind.
        let mut rolled = five_hour(Some(0.0), Some(-HOUR));
        rolled.status = WindowStatus::Unknown;
        assert_eq!(limit_eta(&rolled, NOW).state, LimitEtaState::Idle);
        // Unknown data: no share, a share without a reset, no length.
        assert_eq!(
            limit_eta(&five_hour(None, Some(HOUR)), NOW).state,
            LimitEtaState::Unknown
        );
        assert_eq!(
            limit_eta(&five_hour(Some(40.0), None), NOW).state,
            LimitEtaState::Unknown
        );
        let monthly = PacingWindow {
            kind: WindowKind::Monthly,
            window_seconds: None,
            ..five_hour(Some(30.0), Some(10 * 24 * HOUR))
        };
        assert_eq!(limit_eta(&monthly, NOW).state, LimitEtaState::Unknown);
        // The account's two bars: the weekly window and no 5-hour window.
        let etas = limit_etas(&[weekly(10.0, WindowStatus::Ok)], NOW);
        assert_eq!(etas.rolling_5h, None);
        assert!(etas.weekly.is_some());
    }

    /// The ETA vectors the WebUI view model is checked against too.
    const SHARED_ETA_VECTORS: &str = include_str!("../tests/fixtures/pacing/eta_vectors.json");

    #[test]
    fn test_al44_the_shared_eta_vectors_hold_for_the_server_rule() {
        let fixture: serde_json::Value =
            serde_json::from_str(SHARED_ETA_VECTORS).expect("eta vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 12, "the fixture lost its vectors");
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let row = &vector["window"];
            let window = PacingWindow {
                kind: WindowKind::parse(row["window_kind"].as_str().expect("kind"))
                    .expect("a known kind"),
                scope: row["scope"].as_str().expect("scope"),
                used_percent: row["used_percent"].as_f64(),
                status: WindowStatus::parse(row["status"].as_str().expect("status"))
                    .expect("a known status"),
                reset_at_ms: row["reset_at_ms"].as_i64(),
                window_seconds: row["window_seconds"].as_i64(),
            };
            let eta = limit_eta(&window, now_ms);
            assert_eq!(
                eta.state.as_str(),
                vector["expected"]["state"],
                "{name}: state"
            );
            assert_eq!(
                eta.at_ms,
                vector["expected"]["at_ms"].as_i64(),
                "{name}: at_ms"
            );
        }
    }

    #[test]
    fn test_al28_the_nearest_reset_skips_passed_resets_and_the_banked_reset_row() {
        let banked = PacingWindow {
            kind: WindowKind::Credits,
            scope: RESET_CREDITS_SCOPE,
            used_percent: None,
            status: WindowStatus::Ok,
            reset_at_ms: Some(NOW + MINUTE),
            window_seconds: None,
        };
        let windows = [
            banked,
            five_hour(Some(10.0), Some(-MINUTE)),
            weekly(20.0, WindowStatus::Ok),
            PacingWindow {
                scope: "opus",
                ..five_hour(Some(10.0), Some(2 * HOUR))
            },
        ];
        assert_eq!(nearest_reset_at_ms(&windows, NOW), Some(NOW + 2 * HOUR));
        assert_eq!(
            pacing(&windows, NOW).nearest_reset_at_ms,
            Some(NOW + 2 * HOUR)
        );
        assert_eq!(nearest_reset_at_ms(&[banked], NOW), None);
    }

    /// A depleted weekly window resetting `reset_in_ms` from now (`None`: no
    /// stated reset).
    fn weekly_out(reset_in_ms: Option<i64>) -> PacingWindow<'static> {
        PacingWindow {
            reset_at_ms: reset_in_ms.map(|delta| NOW + delta),
            ..weekly(100.0, WindowStatus::Limited)
        }
    }

    #[test]
    fn test_al45_the_depleted_group_is_weekly_whatever_the_five_hour_window_reads() {
        // Weekly depleted with a light, an unused and a depleted 5-hour window:
        // the group is weekly, its reset the weekly one.
        for five in [Some(10.0), Some(0.0), Some(100.0)] {
            let key = depletion_key(&[five_hour(five, Some(HOUR)), weekly_out(Some(2 * DAY))]);
            assert_eq!(key.group, Some(DepletedGroup::Weekly), "{five:?}");
            assert_eq!(key.reset_at_ms, Some(NOW + 2 * DAY));
            assert_eq!(key.weekly_remaining_percent, Some(0.0));
        }
        // Only the 5-hour window depleted: the 5-hour group and reset.
        let key = depletion_key(&[
            five_hour(Some(100.0), Some(HOUR)),
            weekly(30.0, WindowStatus::Ok),
        ]);
        assert_eq!(key.group, Some(DepletedGroup::FiveHour));
        assert_eq!(key.reset_at_ms, Some(NOW + HOUR));
        assert_eq!(key.weekly_remaining_percent, Some(70.0));
        // Not depleted: no group and no reset; a negative weekly share counts
        // as nothing used; a scoped weekly window is not the account's.
        let key = depletion_key(&[
            five_hour(Some(10.0), Some(HOUR)),
            weekly(-4.0, WindowStatus::Ok),
        ]);
        assert_eq!((key.group, key.reset_at_ms), (None, None));
        assert_eq!(key.weekly_remaining_percent, Some(100.0));
        let scoped = PacingWindow {
            scope: "opus",
            ..weekly_out(Some(DAY))
        };
        let key = depletion_key(&[scoped]);
        assert_eq!((key.group, key.weekly_remaining_percent), (None, None));
    }

    #[test]
    fn test_al45_weekly_depleted_accounts_order_by_weekly_reset_then_five_hour_depleted() {
        let key = |windows: &[PacingWindow<'_>]| depletion_key(windows);
        let mut accounts = [
            (
                "claude:a-five-late",
                key(&[five_hour(Some(100.0), Some(4 * HOUR))]),
            ),
            ("claude:b-week-none", key(&[weekly_out(None)])),
            ("claude:c-week-late", key(&[weekly_out(Some(3 * DAY))])),
            (
                "claude:d-five-soon",
                key(&[five_hour(Some(100.0), Some(10 * MINUTE))]),
            ),
            ("claude:e-week-soon", key(&[weekly_out(Some(DAY))])),
            ("claude:f-week-soon", key(&[weekly_out(Some(DAY))])),
            ("claude:g-five-none", key(&[five_hour(Some(100.0), None)])),
        ];
        accounts.sort_by(|(a_id, a), (b_id, b)| depleted_order(a, b).then_with(|| a_id.cmp(b_id)));
        let order: Vec<&str> = accounts.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            order,
            [
                "claude:e-week-soon",
                "claude:f-week-soon",
                "claude:c-week-late",
                "claude:b-week-none",
                "claude:d-five-soon",
                "claude:a-five-late",
                "claude:g-five-none",
            ]
        );
        // Two accounts that are not depleted compare equal, after the depleted.
        let idle = key(&[
            five_hour(Some(10.0), Some(HOUR)),
            weekly(20.0, WindowStatus::Ok),
        ]);
        let busy = key(&[
            five_hour(Some(90.0), Some(HOUR)),
            weekly(80.0, WindowStatus::Ok),
        ]);
        assert_eq!(depleted_order(&idle, &busy), Ordering::Equal);
        assert_eq!(depleted_order(&accounts[6].1, &idle), Ordering::Less);
    }

    #[test]
    fn test_al45_a_providers_rest_orders_by_weekly_remaining_descending() {
        let key = |windows: &[PacingWindow<'_>]| depletion_key(windows);
        let mut accounts = [
            ("codex:a-used", key(&[weekly(80.0, WindowStatus::Warning)])),
            ("codex:b-fresh", key(&[weekly(5.0, WindowStatus::Ok)])),
            ("codex:c-none", key(&[five_hour(Some(1.0), Some(HOUR))])),
            ("codex:d-mid", key(&[weekly(40.0, WindowStatus::Ok)])),
            (
                "codex:e-five",
                key(&[
                    five_hour(Some(100.0), Some(HOUR)),
                    weekly(1.0, WindowStatus::Ok),
                ]),
            ),
            ("codex:f-week", key(&[weekly_out(Some(DAY))])),
            ("codex:g-mid", key(&[weekly(40.0, WindowStatus::Ok)])),
        ];
        accounts.sort_by(|(a_id, a), (b_id, b)| {
            provider_member_order(a, b).then_with(|| a_id.cmp(b_id))
        });
        let order: Vec<&str> = accounts.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            order,
            [
                "codex:f-week",
                "codex:e-five",
                "codex:b-fresh",
                "codex:d-mid",
                "codex:g-mid",
                "codex:a-used",
                "codex:c-none",
            ]
        );
    }
}
