// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inference supply `I` (Balance-Model.md, Inference supply `I`) and the
//! quota half of the perishable surplus (Perishable surplus).
//!
//! ```text
//! sessions_w = remaining_w / (burn_per_session_w × min(H, resets_in_w))
//! I_account  = min(max_concurrent_per_account, min over windows w of sessions_w)
//! ```

use ah_rest_api_contract::fleet_balance::PerishableSurplus;
use chrono::{DateTime, Utc};

use crate::config::hours;
use crate::inputs::{AccountInput, AccountSignal, AccountStatus, LimitWindow};
use crate::round2;

/// `burn_per_session_w`: the measured median when it is an observation
/// (positive and finite), else the plan prior when that is positive and
/// finite, else `None`: the window cannot be converted to sessions.
///
/// A measured 0 is not read as "no session burns this window", which would
/// make the window unbounded: a session on the account burns every window,
/// and a zero median says the measurement is missing.
pub fn burn_per_session(window: &LimitWindow) -> Option<f64> {
    let usable = |b: &f64| b.is_finite() && *b > 0.0;
    window
        .burn_per_session_per_hour
        .filter(usable)
        .or(Some(window.prior_burn_per_session_per_hour).filter(usable))
}

/// The window's utilization, clamped to `[0, 1]`: a provider reports usage
/// past the limit (1.02) while overage is allowed, and such a window has
/// nothing left, not less than nothing. `None` when it is not a number.
pub fn utilization(window: &LimitWindow) -> Option<f64> {
    window.used.is_finite().then(|| window.used.clamp(0.0, 1.0))
}

/// `sessions_w` of one window at `now`, for a horizon of `horizon_hours`;
/// `None` when the window cannot be read (no utilization, no usable burn).
///
/// A window that resets before the horizon ends limits only the time until
/// its reset. A window already past its reset does not limit the account at
/// all (`f64::INFINITY`), whatever its last reading of `used` says: "after
/// the reset the account's capacity is unbounded until the next window
/// binds", and a reading from before the reset is stale. That is checked
/// first, so a window last seen at its cap and since reset is unbounded, not
/// 0. Otherwise a window with nothing remaining gives 0.
pub fn window_sessions(
    window: &LimitWindow,
    now: DateTime<Utc>,
    horizon_hours: f64,
) -> Option<f64> {
    let span = horizon_hours.min(hours(window.resets_at - now));
    if span <= 0.0 {
        return Some(f64::INFINITY);
    }
    let used = utilization(window)?;
    let burn = burn_per_session(window)?;
    let remaining = 1.0 - used;
    if remaining <= 0.0 {
        return Some(0.0);
    }
    Some(remaining / (burn * span))
}

/// Whether an account contributes inference: in rotation, and `ok` or
/// `surplus`.
pub fn contributes(account: &AccountInput) -> bool {
    account.status == AccountStatus::InRotation
        && matches!(account.verdict, AccountSignal::Ok | AccountSignal::Surplus)
}

/// `I_account`: 0 for an account that does not [contribute](contributes),
/// else the per-account cap or its tightest window, whichever is smaller.
///
/// `None` when a contributing account has a window that cannot be read (no
/// utilization, or neither a usable measured burn nor a positive plan
/// prior): its sessions are not known, and the model counts the account
/// under `unknown` instead of guessing them.
pub fn account_sessions(
    account: &AccountInput,
    now: DateTime<Utc>,
    horizon_hours: f64,
) -> Option<f64> {
    if !contributes(account) {
        return Some(0.0);
    }
    let mut sessions = f64::from(account.max_concurrent);
    for w in &account.windows {
        sessions = sessions.min(window_sessions(w, now, horizon_hours)?);
    }
    Some(sessions)
}

/// The quota resetting unused (Perishable surplus): per window of an account
/// in rotation, Signal 2's projected unused fraction at reset,
/// `max(0, 1 − used − burn × resets_in)`, over `burn_per_session_w`, in
/// session-hours, with the window's reset time.
///
/// Choices where the spec leaves the rule open:
///
/// - an `unknown` account is skipped: its windows have no fresh observation,
///   so a projection from them would report quota the fleet manager has not
///   verified (Fleet-Capacity.md, Know the quota before using it);
/// - a window already past its reset is skipped, as nothing about it is
///   still to perish;
/// - a window that cannot be read (no utilization, no usable burn, or an
///   account burn that is negative or not finite) is skipped rather than
///   abort the snapshot, whatever the account's verdict; `used` is clamped
///   to `[0, 1]`;
/// - an `exhausted` account is **not** skipped: the measure is "per account
///   window", while the verdict is the account's "most constrained window's"
///   (Fleet-Capacity.md, Signal 2). An account capped by its 5-hour window can
///   still hold weekly quota that resets unused, and that window is listed;
/// - an entry is kept only when its rounded `session_hours` is positive; the
///   snapshot lists every such window, and the popup applies its own 24-hour
///   qualification (Snapshot additions, Perishable entries).
///
/// The entries come back largest `session_hours` first, ties by account and
/// window, so the list is deterministic.
pub fn quota_resetting_unused(
    accounts: &[AccountInput],
    now: DateTime<Utc>,
) -> Vec<PerishableSurplus> {
    let mut entries: Vec<(f64, &str, &str, DateTime<Utc>)> = Vec::new();
    for account in accounts {
        if account.status != AccountStatus::InRotation || account.verdict == AccountSignal::Unknown
        {
            continue;
        }
        for window in &account.windows {
            let resets_in = hours(window.resets_at - now);
            let (Some(burn), Some(used)) = (burn_per_session(window), utilization(window)) else {
                continue;
            };
            let account_burn = window.burn_per_hour;
            if resets_in <= 0.0 || !(account_burn.is_finite() && account_burn >= 0.0) {
                continue;
            }
            let unused = (1.0 - used - account_burn * resets_in).max(0.0);
            let session_hours = round2(unused / burn);
            if session_hours > 0.0 {
                entries.push((
                    session_hours,
                    &account.account,
                    &window.kind,
                    window.resets_at,
                ));
            }
        }
    }
    entries
        .sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(b.1)).then_with(|| a.2.cmp(b.2)));
    entries
        .into_iter()
        .map(|(session_hours, account, window, resets_at)| {
            PerishableSurplus::QuotaResettingUnused {
                account: account.to_string(),
                window: window.to_string(),
                session_hours,
                resets_at,
            }
        })
        .collect()
}
