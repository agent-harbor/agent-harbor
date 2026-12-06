// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal 2, the account verdict (`specs/Fleet-Capacity.md`, Signal 2: Token
//! Surplus), and the balance model's account input built from an account's
//! served limits (`GET /api/v1/account-limits`'s [`AccountLimits`]).
//!
//! ```text
//! projected unused at reset = max(0, 1 − used − burn × resets_in)
//! surplus    projected unused ≥ surplus-threshold (0.3), reset within surplus-horizon (48 h)
//! exhausted  the window is at its cap; carries the reset time
//! ok         neither
//! unknown    no observation fresher than the window's staleness rule
//! ```
//!
//! "An account's verdict is its most constrained window's": `exhausted` over
//! `ok` over `surplus`, so an account is `surplus` only when every fresh
//! window is.
//!
//! Choices where the spec leaves the rule open, each pinned by a test in
//! `tests/fleet_balance_live.rs`:
//!
//! - **Fresh** is the store's `fresh` or `held` freshness
//!   (`specs/Account-Limits-Dashboard.md`, Staleness and presumed resets). A
//!   `stale` one is past its staleness rule.
//! - **A presumed reset** (`rolled_over`: the window's reset passed after its
//!   last reading) is not stale: it reads as presumed 0, as the Account
//!   Limits spec decides for the availability rule
//!   (`specs/Account-Limits-Dashboard.md:1059-1075`, "rolled over" and the
//!   operator's 2026-11-04 decision, "The presumed 0 stays only where it
//!   decides something: the availability rule"), and the inference supply
//!   reads the window as not limiting the account, since "After the reset the
//!   account's capacity is unbounded until the next window binds"
//!   (`specs/Fleet-Balance/Balance-Model.md:161-163`). Its next reset is not
//!   known, so it is never `surplus` ([`window_has_surplus`]): an account
//!   with one is `ok` at best.
//! - **The judged windows** of `ok` and `surplus` are the account's limit
//!   windows ([`is_limit_window`]) that are fresh or presumed reset; a
//!   balance, an overage row or a scoped window never turns `surplus` into
//!   `ok`.
//! - **Capped** is a window whose served status is `limited` and whose reset
//!   is not past, whatever its freshness: the cap is the provider's refusal,
//!   and steering work to an account on a stale reading of it would hit the
//!   limit (Fleet-Capacity.md, Know the quota before using it). An account
//!   capped by several windows is exhausted until the last of them resets;
//!   `resets_at` is `None` when any of them states no reset.
//!   An `overage` row is never capped (Account-Limits-Dashboard.md,
//!   AL-INVALID-FIX).
//! - **Burn** is the served runway's `rate_pct_per_hour` of the window
//!   (`rolling_5h` or `weekly`), divided by 100. The runway measures the last
//!   30 minutes of observations, not the spec's last hour; it is the only
//!   burn the server measures. A window whose burn is not known cannot be
//!   projected, so it is never `surplus`: claiming quota nobody measured is
//!   the guess this milestone forbids.
//! - **Burn priors** come from [`BurnPriors`], configured through
//!   `FleetBalanceSettings::burn_priors`.
//! - **Signed out** (`signed_in` `signed_out` or `invalid`) takes the account
//!   out of rotation: it is counted under `fleet.accounts.needs_login`, and
//!   its verdict is not read by the model.
//! - **The limit windows** of an account, the ones whose reading decides
//!   whether it is known, are its account-wide windows (scope `""`) other
//!   than `credits` (a balance, not a window) and `overage` (never a limit,
//!   `specs/Account-Limits-Dashboard.md` AL-INVALID-FIX; a Claude account
//!   without extra usage reports one with no utilization and no reset).
//!   [`is_limit_window`].
//! - **An unreadable limit window is never guessed** (Balance-Model.md,
//!   Inference supply `I`; FBAL-M2, "each missing input is reported under
//!   `unknown` rather than guessed"). A limit window with no utilization
//!   makes the account `unknown`; so does a stale one (not a presumed reset),
//!   by [`OPEN_QUESTION_STALE_LIMIT_WINDOW`]. The inference
//!   supply is given every limit window, an unreadable one with a
//!   utilization that is not a number, which the model counts under
//!   `unknown` (`ah_fleet_balance::inference::account_sessions`) rather than
//!   leave the window out and read the account as unbounded by it. A fresh
//!   window with no reset is unreadable to the inference supply by
//!   [`OPEN_QUESTION_LIMIT_WINDOW_WITHOUT_RESET`]; its Signal 2 verdict is
//!   still `ok` (an observation, but never `surplus` without a reset).

use ah_fleet_balance::inputs::{AccountInput, AccountSignal, AccountStatus, LimitWindow};
use ah_rest_api_contract::AccountLimits;
use ah_rest_api_contract::account_limits::AccountLimitWindow;
use chrono::{DateTime, Duration, Utc};

/// `fleet.capacity.surplus-threshold` (Fleet-Capacity.md, Configuration).
pub const SURPLUS_THRESHOLD: f64 = 0.3;

/// `fleet.capacity.surplus-horizon` (Fleet-Capacity.md, Signal 2).
pub fn surplus_horizon() -> Duration {
    Duration::hours(48)
}

/// The priors of `burn_per_session_w`, in window fractions per session-hour,
/// for the account-wide windows the inference supply reads
/// (`specs/Fleet-Balance/Balance-Model.md`, Inference supply `I`, "Decided
/// 2026-11-27"). They are **priors until measured**, not measurements: the
/// proxy's reconciled usage will give the measured `burn_per_session_w`.
///
/// `plan-capacity-priors.toml` is not the source: its priors are the
/// API-equivalent dollars one full window holds
/// (`specs/Credentials-Management.md`, Plan cost), which do not convert into
/// a window fraction per session-hour without a dollar rate per session-hour
/// that no store measures.
///
/// A window kind with no prior here (`None`, or a kind other than
/// `rolling_5h` and `weekly`) has none, and the model counts its account as
/// `unknown` rather than unbounded by that window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BurnPriors {
    /// The prior of a `rolling_5h` window; [`DEFAULT_BURN_PRIOR_FIVE_HOUR`]
    /// by default.
    pub five_hour: Option<f64>,
    /// The prior of a `weekly` window; [`DEFAULT_BURN_PRIOR_WEEKLY`] by
    /// default.
    pub weekly: Option<f64>,
}

/// The default prior of a `rolling_5h` window, `[fleet-balance]
/// burn-prior.five-hour`'s: one session alone uses it in 10 hours, so two
/// concurrent sessions (the default `max_concurrent_per_account`) use it up
/// in 5. A prior until measured.
pub const DEFAULT_BURN_PRIOR_FIVE_HOUR: f64 =
    ah_config_types::fleet_balance::DEFAULT_BURN_PRIOR_FIVE_HOUR;

/// The default prior of a `weekly` window, `burn-prior.weekly`'s: one session
/// alone uses it in 50 hours. A prior until measured.
pub const DEFAULT_BURN_PRIOR_WEEKLY: f64 =
    ah_config_types::fleet_balance::DEFAULT_BURN_PRIOR_WEEKLY;

impl Default for BurnPriors {
    fn default() -> Self {
        Self {
            five_hour: Some(DEFAULT_BURN_PRIOR_FIVE_HOUR),
            weekly: Some(DEFAULT_BURN_PRIOR_WEEKLY),
        }
    }
}

impl BurnPriors {
    /// The priors `[fleet-balance]` resolves to
    /// ([`ah_config_types::fleet_balance::FleetBalanceConfig::burn_priors`]).
    pub fn from_config(resolved: &ah_config_types::fleet_balance::ResolvedBurnPriors) -> Self {
        Self {
            five_hour: Some(resolved.five_hour),
            weekly: Some(resolved.weekly),
        }
    }

    /// The prior of a window of `window_kind`, the account limits store's
    /// spelling (`rolling_5h`, `weekly`); `None` when it has none.
    pub fn of(&self, window_kind: &str) -> Option<f64> {
        match window_kind {
            "rolling_5h" => self.five_hour,
            "weekly" => self.weekly,
            _ => None,
        }
    }
}

/// How a stale limit window beside fresh ones counts (a presumed reset is
/// not stale; module docs). Fleet-Capacity.md, Signal 2, gives a window with "no
/// observation fresher than the window's staleness rule" the verdict
/// `unknown` and an account "its most constrained window's" verdict, but does
/// not rank `unknown` against `ok` and `surplus`. Open for the operator:
///
/// - [`StaleLimitWindowRule::AccountUnknown`] (implemented, the conservative
///   reading): the account is `unknown`, as a weekly window stale at 95% may
///   be the one that binds;
/// - [`StaleLimitWindowRule::JudgedByFreshWindows`]: the account is judged by
///   its fresh windows, and `unknown` only when none is fresh (FBAL-M2's
///   first implementation).
pub const OPEN_QUESTION_STALE_LIMIT_WINDOW: StaleLimitWindowRule =
    StaleLimitWindowRule::AccountUnknown;

/// The answers to [`OPEN_QUESTION_STALE_LIMIT_WINDOW`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleLimitWindowRule {
    /// A limit window that is not fresh makes the account `unknown`.
    AccountUnknown,
    /// The account is judged by its fresh windows alone.
    JudgedByFreshWindows,
}

/// How the inference supply reads a fresh limit window with a utilization
/// but no reset time. Balance-Model.md, Inference supply `I`, needs
/// `resets_in_w` (`min(H, resets_in_w)`) and says nothing of a window without
/// one; such a reading is also what the Claude usage API answers between two
/// windows ("nothing used, no reset time", Account-Limits-Dashboard.md,
/// Staleness and presumed resets). Open for the operator:
///
/// - [`NoResetRule::AccountUnknown`] (implemented, the conservative reading):
///   the window cannot be read, so the account is `unknown`;
/// - [`NoResetRule::LimitsTheWholeHorizon`]: the window limits the whole
///   horizon, `min(H, resets_in_w) = H`, the smallest `sessions_w` any reset
///   could give.
pub const OPEN_QUESTION_LIMIT_WINDOW_WITHOUT_RESET: NoResetRule = NoResetRule::AccountUnknown;

/// The answers to [`OPEN_QUESTION_LIMIT_WINDOW_WITHOUT_RESET`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoResetRule {
    /// The window cannot be read: the account is `unknown`.
    AccountUnknown,
    /// The window limits the whole horizon.
    LimitsTheWholeHorizon,
}

/// Whether `window` is one of the account's limit windows (module docs):
/// account-wide, and neither a `credits` balance nor an `overage` row.
pub fn is_limit_window(window: &AccountLimitWindow) -> bool {
    window.scope.is_empty() && !matches!(window.window_kind.as_str(), "credits" | "overage")
}

/// The model's input for `account` at `now`, with the selection policy's
/// `max_concurrent` per account and the burn `priors` (module docs for the
/// rules).
pub fn account_input(
    account: &AccountLimits,
    now: DateTime<Utc>,
    max_concurrent: u32,
    priors: &BurnPriors,
) -> AccountInput {
    let status = match account.signed_in.as_str() {
        "signed_out" | "invalid" => AccountStatus::SignedOut,
        _ => AccountStatus::InRotation,
    };
    let verdict = match status {
        // Not read by the model: a signed-out account is out of rotation.
        AccountStatus::SignedOut => AccountSignal::Unknown,
        AccountStatus::InRotation => verdict(account, now),
    };
    AccountInput {
        account: account.account_id.clone(),
        status,
        verdict,
        max_concurrent,
        windows: model_windows(account, priors),
    }
}

/// The Signal 2 verdict of an account in rotation (module docs).
pub fn verdict(account: &AccountLimits, now: DateTime<Utc>) -> AccountSignal {
    let now_ms = now.timestamp_millis();
    // Capped windows first: they decide the verdict whatever the others say.
    // An `overage` row is never a cap: a rejected overage says only that
    // extra usage does not cover a request, and an account without extra
    // usage reports one with no reset (Account-Limits-Dashboard.md,
    // AL-INVALID-FIX).
    let capped: Vec<&AccountLimitWindow> = account
        .windows
        .iter()
        .filter(|w| w.window_kind != "overage")
        .filter(|w| w.status == "limited" && w.reset_at_ms.is_none_or(|reset| reset > now_ms))
        .collect();
    if !capped.is_empty() {
        let resets_at = capped
            .iter()
            .map(|w| w.reset_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis))
            .try_fold(None::<DateTime<Utc>>, |latest, reset| {
                reset.map(|reset| Some(latest.map_or(reset, |l| l.max(reset))))
            })
            .flatten();
        return AccountSignal::Exhausted { resets_at };
    }
    // A limit window that cannot be read makes the account unknown (module
    // docs): with no utilization always, when stale by the open question.
    let unreadable = |w: &&AccountLimitWindow| {
        w.used_percent.is_none()
            || (is_stale(w)
                && OPEN_QUESTION_STALE_LIMIT_WINDOW == StaleLimitWindowRule::AccountUnknown)
    };
    if account.windows.iter().filter(|w| is_limit_window(w)).any(|w| unreadable(&w)) {
        return AccountSignal::Unknown;
    }
    // The judged windows (module docs): limit windows read now or presumed
    // reset, with a utilization.
    let judged: Vec<&AccountLimitWindow> = account
        .windows
        .iter()
        .filter(|w| is_limit_window(w) && !is_stale(w) && w.used_percent.is_some())
        .collect();
    if judged.is_empty() {
        return AccountSignal::Unknown;
    }
    if judged.iter().all(|w| window_has_surplus(account, w, now)) {
        AccountSignal::Surplus
    } else {
        AccountSignal::Ok
    }
}

/// Whether `window` is an observation fresher than its staleness rule.
fn is_fresh(window: &AccountLimitWindow) -> bool {
    matches!(window.freshness.as_str(), "fresh" | "held")
}

/// Whether `window` is a presumed reset: its reset passed after its last
/// reading, and the wire serves its utilization as presumed 0 (module docs).
fn is_presumed_reset(window: &AccountLimitWindow) -> bool {
    window.freshness == "rolled_over"
}

/// Whether `window` is past its staleness rule and not a presumed reset: the
/// one reading that says nothing about the window now.
fn is_stale(window: &AccountLimitWindow) -> bool {
    !is_fresh(window) && !is_presumed_reset(window)
}

/// The burn of `window`, in window fractions per hour: the served runway of
/// its kind (module docs), `None` when not measured.
fn window_burn(account: &AccountLimits, window: &AccountLimitWindow) -> Option<f64> {
    // Only the account-wide windows have a runway.
    if !window.scope.is_empty() {
        return None;
    }
    let runways = account.runway.as_ref()?;
    let runway = match window.window_kind.as_str() {
        "rolling_5h" => runways.rolling_5h.as_ref()?,
        "weekly" => runways.weekly.as_ref()?,
        _ => return None,
    };
    runway
        .rate_pct_per_hour
        .filter(|rate| rate.is_finite() && *rate >= 0.0)
        .map(|rate| rate / 100.0)
}

/// Whether one fresh window projects at least [`SURPLUS_THRESHOLD`] unused at
/// a reset within [`surplus_horizon`].
fn window_has_surplus(
    account: &AccountLimits,
    window: &AccountLimitWindow,
    now: DateTime<Utc>,
) -> bool {
    let (Some(used_percent), Some(reset_ms)) = (window.used_percent, window.reset_at_ms) else {
        return false;
    };
    let Some(resets_at) = DateTime::<Utc>::from_timestamp_millis(reset_ms) else {
        return false;
    };
    let resets_in = resets_at - now;
    if resets_in <= Duration::zero() || resets_in > surplus_horizon() {
        return false;
    }
    let Some(burn) = window_burn(account, window) else {
        return false;
    };
    let used = (used_percent / 100.0).clamp(0.0, 1.0);
    let resets_in_hours = resets_in.num_milliseconds() as f64 / 3_600_000.0;
    let unused = (1.0 - used - burn * resets_in_hours).max(0.0);
    unused >= SURPLUS_THRESHOLD
}

/// The windows the inference supply reads: every limit window
/// ([`is_limit_window`]). A readable one (fresh or a presumed reset, with a
/// utilization and a reset) carries its utilization as a fraction clamped to `[0, 1]`, as the
/// verdict clamps it. One that cannot be read carries a utilization that is
/// not a number, which the model counts under `unknown` instead of treating
/// the account as unbounded by the window (module docs; the two open
/// questions decide which windows are unreadable). A window of a kind
/// without a prior in `priors` is passed with a prior of 0, which the model
/// counts the same way (`ah_fleet_balance::inference::account_sessions`).
fn model_windows(account: &AccountLimits, priors: &BurnPriors) -> Vec<LimitWindow> {
    account
        .windows
        .iter()
        .filter(|w| is_limit_window(w))
        .filter(|w| {
            !is_stale(w) || OPEN_QUESTION_STALE_LIMIT_WINDOW == StaleLimitWindowRule::AccountUnknown
        })
        .map(|w| {
            let reset = w.reset_at_ms.and_then(DateTime::<Utc>::from_timestamp_millis);
            // A presumed reset is read as served: presumed 0, with its past
            // reset, which `window_sessions` reads as no limit
            // (Balance-Model.md:161-163; module docs).
            let readable_used = w
                .used_percent
                .filter(|_| !is_stale(w))
                .filter(|_| {
                    reset.is_some()
                        || OPEN_QUESTION_LIMIT_WINDOW_WITHOUT_RESET
                            == NoResetRule::LimitsTheWholeHorizon
                })
                .map(|used| (used / 100.0).clamp(0.0, 1.0));
            LimitWindow {
                kind: w.window_kind.clone(),
                // Not a number: the window cannot be read.
                used: readable_used.unwrap_or(f64::NAN),
                // No reset: the window binds past any horizon, so
                // `min(H, resets_in_w)` is `H`. An unreadable window is read
                // as such only before its reset (`window_sessions` reads a
                // window past its reset as no limit), so it never gets an
                // earlier one here.
                resets_at: reset.unwrap_or(DateTime::<Utc>::MAX_UTC),
                // Not measured, or no reset to project to: the model skips
                // the window's perishable projection for a burn that is not
                // a number.
                burn_per_hour: window_burn(account, w)
                    .filter(|_| reset.is_some())
                    .unwrap_or(f64::NAN),
                burn_per_session_per_hour: None,
                prior_burn_per_session_per_hour: priors.of(&w.window_kind).unwrap_or(0.0),
            }
        })
        .collect()
}
