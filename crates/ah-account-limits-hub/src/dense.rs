// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The rules of the fleet view's **dense table**, shared by every terminal
//! surface that shows it (`specs/Account-Limits-Dashboard.md` § WebUI
//! dashboard, "Dense table", § "Pacing and the underutilization score", § CLI
//! "`ah account-limits`" and § "TUI limits page"; milestones AL42 and AL43).
//!
//! `ah account-limits` (`ah-cli`) and the `ah tui` limits page (`ah-tui`)
//! read the same hub view through this crate's reader and must say the same
//! thing about the same account: the same order, the same reading of the
//! ideal-burn marker (`under`, `over`, `full`), the same reset times, the same
//! bankable-reset words and the same freshness. The rules live here, beside
//! the reader both surfaces already depend on, so neither depends on the
//! other; each surface only lays the cells out (the CLI as text columns, the
//! TUI as bars). The WebUI view model
//! (`webui/shared/src/viewmodel/account-limits-vm.ts`) implements the same
//! rules in TypeScript; the shared pacing vectors
//! (`crates/ah-account-limits/tests/fixtures/pacing/vectors.json`) are
//! asserted against both.
//!
//! Every function is pure: the caller passes the clock (`now_ms`) and, for a
//! clock time, the time zone, so a test with fake time renders the same
//! frame on every host.
//!
//! **No 5-hour limit (milestone AL48).** An account whose served
//! `five_hour_limit` is `absent` (a verified Ultra account) has no 5-hour
//! window on any surface: its account-wide `rolling_5h` row, if a server
//! still sends one, is superseded and read by no rule here
//! ([`shown_windows`]); the order, the pace and the ETA are on its weekly
//! window alone, and the 5h cell is [`BarCell::NoFiveHourCap`] ("no 5h
//! cap"), never a share, a bar or an ETA.
//!
//! **A rolled-over window shows its reset time only (milestone AL51, Open
//! Question 23, Option B).** A window whose reset passed since it was last
//! read is [`BarCell::RolledOver`]: its cell reads [`rolled_over_cell`]
//! (`reset at 14:05`) and nothing else, no share, bar, marker or ETA, and
//! the row detail [`rolled_over_detail`] (`reset 14:05 — not observed
//! since`). The presumed 0 % stays only where it decides something: the
//! availability, the pacing and the orders ([`pacing_at`],
//! [`depletion_key_at`], [`sort_accounts`]) still read the window as freshly
//! reset (`specs/Account-Limits-Dashboard.md` § Staleness and presumed
//! resets).

use std::cmp::Ordering;

use ah_account_limits::{
    DepletionKey, FiveHourLimitState, FiveHourUnknownReason, LimitEta, LimitEtaState, Pacing,
    PacingBasis, PacingState, PacingWindow, WindowKind, WindowStatus,
};
use ah_rest_api_contract::{
    AccountAvailability, AccountLimitWindow, AccountLimits, AccountResetCredits,
};

/// The placeholder of a cell of an account that has a readable limit source
/// but no observation yet (AL4b). It is not `-`, which means "this account
/// has no such window", nor "unknown", which is reserved for accounts with no
/// limit source.
pub const NO_DATA_CELL: &str = "—";

/// The DATA (or AVAILABLE) cell of an account with no observation yet.
pub const NO_DATA_AVAILABLE: &str = "no data yet";

/// The mark of an account whose refresh is in flight on some device.
pub const REFRESHING: &str = "refreshing…";

/// The DATA cell of an account whose provider publishes no limits.
pub const NO_LIMIT_SOURCE: &str = "no limit source";

/// The 5h cell of an account with no 5-hour limit (milestone AL48), in the
/// terminal surfaces' words; the WebUI's is "No 5h cap".
pub const NO_FIVE_HOUR_CAP: &str = "no 5h cap";

/// What the 5h cell's indicator says in full (its hover and assistive text
/// on the WebUI; the detail line on the terminal surfaces).
pub const NO_FIVE_HOUR_CAP_DESCRIPTION: &str =
    "No 5-hour limit: verified account; the weekly limit is the only one";

/// The cell of a rolled-over window whose reset time is not known (a server
/// said `rolled_over` without one): the Data column's freshness word.
pub const ROLLED_OVER_NO_TIME: &str = "reset since";

/// The 5h or Weekly cell of a rolled-over window (milestone AL51): `reset at
/// 14:05`, the reset as `clock` formats it against `now_ms` (the friendly
/// clock of [`friendly_clock`]); [`ROLLED_OVER_NO_TIME`] without a reset
/// time. The WebUI's cell (`toLimitBarModel`) and `ah credentials status`
/// say the same words.
pub fn rolled_over_cell(
    reset_at_ms: Option<i64>,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> String {
    match reset_at_ms {
        Some(reset) => format!("reset at {}", clock(reset, now_ms)),
        None => ROLLED_OVER_NO_TIME.to_string(),
    }
}

/// The row detail's words for a rolled-over window (milestone AL51), with no
/// share: `reset 14:05 — not observed since`, the WebUI detail's reset line
/// (`toWindowMeterModel`).
pub fn rolled_over_detail(
    reset_at_ms: Option<i64>,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> String {
    match reset_at_ms {
        Some(reset) => format!("reset {} — not observed since", clock(reset, now_ms)),
        None => "reset — not observed since".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Orders
// ---------------------------------------------------------------------------

/// The dense table's orders, the WebUI's sort choices in the order its
/// control lists them (`SORT_OPTIONS` of the view model).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DenseOrder {
    /// The 5-hour underutilization score: the most slowly used first, then
    /// accounts with no 5-hour reading, then depleted ones (the default):
    /// weekly-depleted by the weekly reset, then 5-hour-depleted by the
    /// 5-hour reset (AL45).
    #[default]
    Underutilization,
    /// The nearest reset of any window first; none ahead last.
    NearestReset,
    /// By account id.
    Alphabetical,
    /// The oldest registry account first; unknown age last.
    Age,
    /// Soonest availability first (spec § Availability).
    Availability,
    /// By limit provider; within one, weekly-depleted accounts by the weekly
    /// reset, then 5-hour-depleted by the 5-hour reset, then the rest by the
    /// weekly remaining share, most first (AL45); then account id.
    Provider,
}

impl DenseOrder {
    /// Every order, in the order a sort key cycles through them.
    pub const ALL: [DenseOrder; 6] = [
        DenseOrder::Underutilization,
        DenseOrder::NearestReset,
        DenseOrder::Alphabetical,
        DenseOrder::Age,
        DenseOrder::Availability,
        DenseOrder::Provider,
    ];

    /// The stored spelling: the WebUI's sort value (`underutilization`,
    /// `nearest_reset`, `alphabetical`, `account_age`, `availability`,
    /// `provider`), so a preference reads the same on both surfaces.
    pub fn key(self) -> &'static str {
        match self {
            DenseOrder::Underutilization => "underutilization",
            DenseOrder::NearestReset => "nearest_reset",
            DenseOrder::Alphabetical => "alphabetical",
            DenseOrder::Age => "account_age",
            DenseOrder::Availability => "availability",
            DenseOrder::Provider => "provider",
        }
    }

    /// The order's name as the WebUI's sort control shows it.
    pub fn label(self) -> &'static str {
        match self {
            DenseOrder::Underutilization => "5h underutilization",
            DenseOrder::NearestReset => "Nearest reset",
            DenseOrder::Alphabetical => "Alphabetical",
            DenseOrder::Age => "Account age (oldest first)",
            DenseOrder::Availability => "Soonest available",
            DenseOrder::Provider => "By provider",
        }
    }

    /// The order a stored spelling names; `None` for one this version does
    /// not know (a later version's, or an edited file).
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|order| order.key() == key)
    }

    /// The next order of the cycle, wrapping to the first.
    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|order| *order == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

/// Put `accounts` in `order` at `now_ms`, evaluated here as the WebUI
/// evaluates it at its render time (`compareAccounts`). Ties fall to the
/// account id in every order, so every order is total.
///
/// The depleted accounts of the underutilization order, and each provider's
/// accounts in the by-provider order, are ordered by their depleted group
/// and its reset (milestone AL45; [`ah_account_limits::depleted_order`],
/// [`ah_account_limits::provider_member_order`]). The server's
/// `sort=provider` orders through here too, so `ah credentials status`, `ah
/// account-limits`, the `ah tui` limits page and the REST list agree.
pub fn sort_accounts(accounts: &mut [AccountLimits], order: DenseOrder, now_ms: i64) {
    match order {
        DenseOrder::Underutilization => accounts.sort_by(|a, b| {
            let (pa, pb) = (pacing_at(a, now_ms), pacing_at(b, now_ms));
            ah_account_limits::pacing_order(&pa, &pb)
                .then_with(|| {
                    ah_account_limits::depleted_order(
                        &depletion_key_at(a, now_ms),
                        &depletion_key_at(b, now_ms),
                    )
                })
                .then_with(|| a.account_id.cmp(&b.account_id))
        }),
        DenseOrder::NearestReset => accounts.sort_by(|a, b| {
            let (ra, rb) = (
                pacing_at(a, now_ms).nearest_reset_at_ms,
                pacing_at(b, now_ms).nearest_reset_at_ms,
            );
            none_last(ra, rb).then_with(|| a.account_id.cmp(&b.account_id))
        }),
        DenseOrder::Alphabetical => accounts.sort_by(|a, b| a.account_id.cmp(&b.account_id)),
        DenseOrder::Age => accounts.sort_by(|a, b| {
            none_last(a.created_at_ms, b.created_at_ms)
                .then_with(|| a.account_id.cmp(&b.account_id))
        }),
        DenseOrder::Availability => {
            accounts.sort_by(|a, b| availability_order(a, b, now_ms));
        }
        DenseOrder::Provider => accounts.sort_by(|a, b| {
            a.limit_provider
                .cmp(&b.limit_provider)
                .then_with(|| {
                    ah_account_limits::provider_member_order(
                        &depletion_key_at(a, now_ms),
                        &depletion_key_at(b, now_ms),
                    )
                })
                .then_with(|| a.account_id.cmp(&b.account_id))
        }),
    }
}

/// Ascending, with `None` after every value.
fn none_last(a: Option<i64>, b: Option<i64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// The account's availability at `now_ms`: a served "available at" time that
/// has passed reads as available now (the WebUI's `availabilityAt`).
pub fn availability_at(account: &AccountLimits, now_ms: i64) -> AccountAvailability {
    let served = &account.availability;
    if served.state == "at" && served.available_at_ms.is_some_and(|at| at <= now_ms) {
        return AccountAvailability {
            state: "now".to_string(),
            available_at_ms: None,
            reason: None,
            stale: false,
        };
    }
    served.clone()
}

/// The availability sort group (spec § Availability, "Sort by soonest
/// availability"): 0 available now and not stale, 1 available now but stale,
/// 2 available at a known time, 3 unknown.
fn availability_group(availability: &AccountAvailability) -> u8 {
    match availability.state.as_str() {
        "now" if !availability.stale => 0,
        "now" => 1,
        "at" => 2,
        _ => 3,
    }
}

/// The highest used share among the account's windows at `now_ms`; credits
/// balances are not shares and are left out.
fn peak_used_percent_at(account: &AccountLimits, now_ms: i64) -> Option<f64> {
    shown_windows(account)
        .filter(|window| window.window_kind != "credits")
        .filter_map(|window| shown_used_percent(window, now_ms))
        .fold(None, |peak: Option<f64>, used| {
            Some(peak.map_or(used, |peak| peak.max(used)))
        })
}

/// The "soonest available" order (`ah_account_limits::availability_order`,
/// the WebUI's `compareByAvailability`), at `now_ms`.
fn availability_order(a: &AccountLimits, b: &AccountLimits, now_ms: i64) -> Ordering {
    let (aa, ab) = (availability_at(a, now_ms), availability_at(b, now_ms));
    let group = availability_group(&aa);
    let within = match group {
        0 | 1 => peak_used_percent_at(a, now_ms)
            .unwrap_or(0.0)
            .total_cmp(&peak_used_percent_at(b, now_ms).unwrap_or(0.0)),
        2 => aa.available_at_ms.unwrap_or(0).cmp(&ab.available_at_ms.unwrap_or(0)),
        _ => Ordering::Equal,
    };
    group
        .cmp(&availability_group(&ab))
        .then(within)
        .then_with(|| a.account_id.cmp(&b.account_id))
}

// ---------------------------------------------------------------------------
// Windows and pacing
// ---------------------------------------------------------------------------

/// Whether an account has a readable limit source but no reading yet (AL4b).
pub fn awaits_first_observation(account: &AccountLimits) -> bool {
    !account.no_limit_source && account.windows.is_empty()
}

/// The state of the account's 5-hour limit as served (milestone AL48):
/// `unknown` without a `five_hour_limit` (another provider, or a server that
/// predates AL48), which reads as before.
pub fn five_hour_state(account: &AccountLimits) -> FiveHourLimitState {
    account.five_hour_limit.as_ref().map_or(FiveHourLimitState::Unknown, |limit| {
        FiveHourLimitState::parse(&limit.state)
    })
}

/// Whether the account has no 5-hour limit (milestone AL48).
pub fn has_no_five_hour_limit(account: &AccountLimits) -> bool {
    five_hour_state(account) == FiveHourLimitState::Absent
}

/// The row detail's 5-hour-limit line (milestone AL48; spec § "Accounts
/// with no 5-hour limit", "The cell, on every surface"), in the WebUI row
/// detail's words, as its key and its value: `Verified` / `no 5-hour limit
/// (usage API, 12m ago)` for an absent limit, from the served evidence (a
/// limit served absent but not verified says `5-hour limit` / `none (…)`);
/// `5-hour limit` / `signals disagree` for an unknown state whose signals
/// disagree. `None` otherwise: a present limit, or no evidence, reads as
/// before AL48 and adds no line.
pub fn five_hour_limit_detail(
    account: &AccountLimits,
    now_ms: i64,
) -> Option<(&'static str, String)> {
    let limit = account.five_hour_limit.as_ref()?;
    match FiveHourLimitState::parse(&limit.state) {
        FiveHourLimitState::Absent => {
            let evidence = limit.evidence.as_ref().map_or_else(String::new, |evidence| {
                format!(
                    " ({}, {} ago)",
                    five_hour_signal_name(&evidence.signal),
                    short_duration(now_ms.saturating_sub(evidence.observed_at_ms))
                )
            });
            Some(if limit.verified == Some(true) {
                ("Verified", format!("no 5-hour limit{evidence}"))
            } else {
                ("5-hour limit", format!("none{evidence}"))
            })
        }
        FiveHourLimitState::Unknown
            if limit.reason.as_deref() == Some(FiveHourUnknownReason::SignalsDisagree.as_str()) =>
        {
            Some(("5-hour limit", "signals disagree".to_string()))
        }
        _ => None,
    }
}

/// The key of the row detail's pace line: `Pace` for an account paced on
/// its weekly window (no 5-hour limit, AL48), `5h pace` otherwise, as the
/// WebUI row detail words it.
pub fn pace_key(account: &AccountLimits, now_ms: i64) -> &'static str {
    match pacing_at(account, now_ms).basis {
        PacingBasis::Weekly => "Pace",
        PacingBasis::Rolling5h => "5h pace",
    }
}

/// A 5-hour-limit evidence signal in words; a signal this version does not
/// know reads `other signal`, so a served free-text value is never shown.
fn five_hour_signal_name(signal: &str) -> &'static str {
    match signal {
        "usage_api" => "usage API",
        "usage_page" => "usage page",
        "window" => "5-hour reading",
        _ => "other signal",
    }
}

/// Whether `window` is the account-wide `rolling_5h` window of an account
/// whose 5-hour limit is absent: superseded, read by no rule (AL48).
fn is_superseded(account: &AccountLimits, window: &AccountLimitWindow) -> bool {
    window.window_kind == "rolling_5h" && window.scope.is_empty() && has_no_five_hour_limit(account)
}

/// The account's windows as every rule here reads them: all of them, except
/// a superseded 5-hour window and a 5-hour-limit marker row (AL48). A
/// current server never serves a marker; a hub that predates AL48 serves
/// one as an ordinary `other` window, and this client still shows none.
pub fn shown_windows(account: &AccountLimits) -> impl Iterator<Item = &AccountLimitWindow> {
    account.windows.iter().filter(move |window| {
        // The banked-expiry row (CLD-M10) is part of the banked resets
        // ([`banked_resets`]), never a window of its own.
        let banked_expiry = window.window_kind == "credits"
            && window.scope == ah_rest_api_contract::RESET_CREDITS_EXPIRY_SCOPE;
        !(is_superseded(account, window)
            || ah_account_limits::is_five_hour_limit_marker_str(&window.window_kind, &window.scope)
            || banked_expiry)
    })
}

/// The account-wide window of `kind` (`rolling_5h`, `weekly`); never the
/// superseded 5-hour window of an account with no 5-hour limit (AL48).
pub fn account_wide<'a>(account: &'a AccountLimits, kind: &str) -> Option<&'a AccountLimitWindow> {
    shown_windows(account).find(|window| window.window_kind == kind && window.scope.is_empty())
}

/// Whether `window` has rolled over at `now_ms`: the server said so, or its
/// reset has passed since it was observed (spec § Staleness and presumed
/// resets). Its share then reads a presumed 0 % with status `unknown`.
pub fn rolled_over(window: &AccountLimitWindow, now_ms: i64) -> bool {
    window.freshness == "rolled_over"
        || window
            .reset_at_ms
            .is_some_and(|reset| reset <= now_ms && window.observed_at_ms < reset)
}

/// The used share `window` shows at `now_ms`: the presumed 0 once it rolled
/// over, else the served share when it is a finite number.
fn shown_used_percent(window: &AccountLimitWindow, now_ms: i64) -> Option<f64> {
    if rolled_over(window, now_ms) {
        Some(0.0)
    } else {
        window.used_percent.filter(|used| used.is_finite())
    }
}

/// The pacing rules' view of one window at `now_ms`, the presumed reset
/// applied; `None` for a window this version cannot parse (the server leaves
/// it out the same way).
fn pacing_window(window: &AccountLimitWindow, now_ms: i64) -> Option<PacingWindow<'_>> {
    let rolled = rolled_over(window, now_ms);
    Some(PacingWindow {
        kind: WindowKind::parse(&window.window_kind).ok()?,
        scope: &window.scope,
        used_percent: if rolled {
            Some(0.0)
        } else {
            window.used_percent
        },
        status: if rolled {
            WindowStatus::Unknown
        } else {
            WindowStatus::parse(&window.status).ok()?
        },
        reset_at_ms: window.reset_at_ms,
        window_seconds: window.window_seconds,
    })
}

/// `account`'s pacing at `now_ms` (`ah_account_limits::pacing`), over its
/// windows as shown at that time.
pub fn pacing_at(account: &AccountLimits, now_ms: i64) -> Pacing {
    let windows: Vec<PacingWindow<'_>> = account
        .windows
        .iter()
        .filter_map(|window| pacing_window(window, now_ms))
        .collect();
    ah_account_limits::pacing_with(&windows, now_ms, five_hour_state(account))
}

/// `account`'s depleted group, its reset and its weekly remaining share at
/// `now_ms` (`ah_account_limits::depletion_key`, milestone AL45), over its
/// windows as shown at that time: a rolled-over window is not depleted.
pub fn depletion_key_at(account: &AccountLimits, now_ms: i64) -> DepletionKey {
    let windows: Vec<PacingWindow<'_>> = account
        .windows
        .iter()
        .filter_map(|window| pacing_window(window, now_ms))
        .collect();
    ah_account_limits::depletion_key_with(&windows, five_hour_state(account))
}

/// The row detail's 5-hour pace (spec § WebUI dashboard, "Row detail"):
/// `0.40× ideal pace`, `depleted (weekly)`; `None` without a 5-hour reading.
/// An account with no 5-hour limit is paced on its weekly window (AL48):
/// `0.40× ideal pace (weekly)`.
pub fn pace_phrase(account: &AccountLimits, now_ms: i64) -> Option<String> {
    let pacing = pacing_at(account, now_ms);
    let basis = match pacing.basis {
        PacingBasis::Weekly => " (weekly)",
        PacingBasis::Rolling5h => "",
    };
    match pacing.state {
        PacingState::Paced => pacing.score.map(|score| format!("{score:.2}× ideal pace{basis}")),
        PacingState::Depleted => Some(match pacing.depleted_window {
            Some(WindowKind::Weekly) => "depleted (weekly)".to_string(),
            _ => "depleted (5h)".to_string(),
        }),
        PacingState::Unknown => None,
    }
}

// ---------------------------------------------------------------------------
// The weekly expiry and the latest binding (MAS-AREQ7)
// ---------------------------------------------------------------------------

/// `account`'s weekly expiry at `now_ms` (`ah_account_limits::weekly_expiry`):
/// the reset of its account-wide weekly window and the share of the quota not
/// yet spent, over the windows as shown at that time (a rolled-over window
/// reads as unspent with no days to its reset). `None` without a weekly
/// window or reset time. The WebUI view model implements the same rule; the
/// shared vectors (`crates/ah-account-limits/tests/fixtures/expiry/vectors.json`)
/// are asserted against both.
pub fn weekly_expiry_at(
    account: &AccountLimits,
    now_ms: i64,
) -> Option<ah_account_limits::WeeklyExpiry> {
    let windows: Vec<PacingWindow<'_>> = account
        .windows
        .iter()
        .filter_map(|window| pacing_window(window, now_ms))
        .collect();
    ah_account_limits::weekly_expiry(&windows, now_ms)
}

/// The lines of an account's detail that say what the expiry-weighted
/// ordering (`MAS-AREQ7`) sees of it: `Weekly reset`, `Unspent`, and, when the
/// proxy host recorded one (`binding`, from its store, never from an API
/// payload), `Last binding` with whether the weekly reset ordering decided it.
/// `clock` formats a clock time (`(at_ms, now_ms)`), so a test fixes the zone.
/// Empty for an account with no weekly window and no reported binding.
pub fn expiry_lines(
    account: &AccountLimits,
    binding: Option<&ah_account_limits::LatestBinding>,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    if let Some(expiry) = weekly_expiry_at(account, now_ms) {
        let when = clock(expiry.reset_at_ms, now_ms);
        lines.push((
            "Weekly reset",
            match expiry.days_to_reset {
                Some(_) => format!(
                    "{when} (in {})",
                    short_duration(expiry.reset_at_ms.saturating_sub(now_ms))
                ),
                None => format!("{when} (passed)"),
            },
        ));
        if let Some(share) = expiry.unspent_share {
            lines.push((
                "Unspent",
                format!("{:.0}% of the weekly quota", share * 100.0),
            ));
        }
    }
    if let Some(binding) = binding {
        lines.push((
            "Last binding",
            format!(
                "{} {} ago, {} the weekly reset ordering",
                binding.reason,
                short_duration(now_ms.saturating_sub(binding.at_ms)),
                if binding.reset_ordering_decided {
                    "decided by"
                } else {
                    "not decided by"
                }
            ),
        ));
    }
    lines
}

// ---------------------------------------------------------------------------
// The 5h and Weekly bars
// ---------------------------------------------------------------------------

/// How a window's used share compares with the ideal-burn marker, in the
/// words a terminal prints beside the bar (color always comes with a word).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// At or below the ideal burn.
    Under,
    /// Above the ideal burn.
    Over,
    /// Depleted: `limited`, or at least 100 % used.
    Full,
    /// No share, or no marker (no reset or no length).
    Unknown,
}

impl Pace {
    /// `under`, `over`, `full`; `None` when the pace is unknown.
    pub fn word(self) -> Option<&'static str> {
        match self {
            Pace::Under => Some("under"),
            Pace::Over => Some("over"),
            Pace::Full => Some("full"),
            Pace::Unknown => None,
        }
    }
}

/// One account-wide window as the dense table's bar shows it at one moment.
/// A rolled-over window has no bar ([`BarCell::RolledOver`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bar {
    /// The used share 0-100 as shown, never negative; `None` when the
    /// provider stated no share (MiniMax's Token Plan, AL-AREQ9), which stays
    /// unknown rather than reading 0.
    pub used_percent: Option<f64>,
    /// The window is depleted (`limited`, or at least 100 % used).
    pub depleted: bool,
    /// The ideal-burn marker: the elapsed share of the window, 0-100,
    /// unfloored; `None` without a reset or a length.
    pub expected_percent: Option<f64>,
    /// The share against the marker.
    pub pace: Pace,
    /// The window's reset (Unix milliseconds).
    pub reset_at_ms: Option<i64>,
    /// When the window runs out at the current burn rate (AL44).
    pub eta: LimitEta,
}

/// A 5h or Weekly cell of the dense table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BarCell {
    /// The account has no such window, or no limit source (`-`).
    Absent,
    /// The account has a limit source and no reading yet ([`NO_DATA_CELL`]).
    NoData,
    /// The 5h cell of an account with no 5-hour limit (AL48): the indicator
    /// [`NO_FIVE_HOUR_CAP`], never a share, a bar, a marker or an ETA.
    NoFiveHourCap,
    /// A window whose reset passed since it was last read (milestone AL51):
    /// [`rolled_over_cell`] (`reset at 14:05`), never a share, a bar, a
    /// marker or an ETA. The orders still read it at its presumed 0 %.
    RolledOver {
        /// The reset that passed (Unix milliseconds); `None` when a server
        /// said `rolled_over` without one.
        reset_at_ms: Option<i64>,
    },
    /// The window's bar.
    Bar(Bar),
}

/// The account-wide window of `kind` as the dense table's bar at `now_ms`.
pub fn bar_of(account: &AccountLimits, kind: WindowKind, now_ms: i64) -> BarCell {
    if account.no_limit_source {
        return BarCell::Absent;
    }
    if kind == WindowKind::Rolling5h && has_no_five_hour_limit(account) {
        return BarCell::NoFiveHourCap;
    }
    if awaits_first_observation(account) {
        return BarCell::NoData;
    }
    let Some(window) = account_wide(account, kind.as_str()) else {
        return BarCell::Absent;
    };
    if rolled_over(window, now_ms) {
        return BarCell::RolledOver {
            reset_at_ms: window.reset_at_ms,
        };
    }
    let used = shown_used_percent(window, now_ms).map(|used| used.max(0.0));
    let depleted = window.status == "limited"
        || window.used_percent.is_some_and(|used| used.is_finite() && used >= 100.0);
    let expected_percent = ah_account_limits::expected_fraction(
        kind,
        window.reset_at_ms,
        window.window_seconds,
        now_ms,
    )
    .map(|fraction| fraction * 100.0);
    let pace = if depleted {
        Pace::Full
    } else {
        match (used, expected_percent) {
            (Some(used), Some(expected)) if used <= expected => Pace::Under,
            (Some(_), Some(_)) => Pace::Over,
            _ => Pace::Unknown,
        }
    };
    let eta = pacing_window(window, now_ms)
        .map(|pacing| ah_account_limits::limit_eta(&pacing, now_ms))
        .unwrap_or(LimitEta {
            state: LimitEtaState::Unknown,
            at_ms: None,
        });
    BarCell::Bar(Bar {
        used_percent: used,
        depleted,
        expected_percent,
        pace,
        reset_at_ms: window.reset_at_ms,
        eta,
    })
}

/// The ETA under a bar, in the WebUI's words (AL44, `toLimitEtaModel`):
/// `limit in ~1h40m`, `ok until reset`, `limited`, `idle`; `None` when the
/// ETA is unknown.
pub fn eta_label(eta: &LimitEta, now_ms: i64) -> Option<String> {
    match eta.state {
        LimitEtaState::ExhaustsAt => Some(format!(
            "limit in ~{}",
            compact_duration(eta.at_ms.unwrap_or(now_ms).saturating_sub(now_ms))
        )),
        LimitEtaState::NotBeforeReset => Some("ok until reset".to_string()),
        LimitEtaState::Limited => Some("limited".to_string()),
        LimitEtaState::Idle => Some("idle".to_string()),
        LimitEtaState::Unknown => None,
    }
}

// ---------------------------------------------------------------------------
// The other cells
// ---------------------------------------------------------------------------

/// The time to the reset of the account-wide window of `kind`
/// ([`short_duration`]), when one is ahead at `now_ms`.
pub fn reset_in(account: &AccountLimits, kind: &str, now_ms: i64) -> Option<String> {
    account_wide(account, kind)
        .and_then(|window| window.reset_at_ms)
        .filter(|reset| *reset > now_ms)
        .map(|reset| short_duration(reset - now_ms))
}

/// RESETS IN: the time to the 5-hour reset, then to the weekly one
/// (`4h40m · 3d6h`); `-` for a side with no reset ahead.
pub fn resets_in_cell(account: &AccountLimits, now_ms: i64) -> String {
    if account.no_limit_source {
        return "-".to_string();
    }
    if awaits_first_observation(account) {
        return NO_DATA_CELL.to_string();
    }
    match (
        reset_in(account, "rolling_5h", now_ms),
        reset_in(account, "weekly", now_ms),
    ) {
        (None, None) => "-".to_string(),
        (five, weekly) => format!(
            "{} · {}",
            five.unwrap_or_else(|| "-".to_string()),
            weekly.unwrap_or_else(|| "-".to_string())
        ),
    }
}

/// The account's bankable resets (milestone AL27): the server's, or (from a
/// server that predates the field, and after a `window_updated` event) the
/// same rule applied to the windows here.
pub fn banked_resets(account: &AccountLimits) -> Option<AccountResetCredits> {
    account
        .reset_credits
        .clone()
        .or_else(|| AccountResetCredits::of(&account.limit_provider, &account.windows))
}

/// The bankable resets in words, by the provider's model (spec § "Banked
/// resets"): Codex banks a count (`3 banked`, `0 banked`); Claude has a
/// reset usable now (`1 available`) or the time the next one becomes
/// available (`next: 18:00`, or `next: 18:00 (passed; not observed since)`
/// once that time has gone by unobserved); `0 available` when it names none.
/// `clock` formats a time against `now_ms` (`(at_ms, now_ms)`).
pub fn reset_phrase(
    banked: &AccountResetCredits,
    limit_provider: &str,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> String {
    let noun = if limit_provider == "openai-chatgpt" {
        "banked"
    } else {
        "available"
    };
    // Claude's grants (CLD-M10, AL-AREQ17): every banked reset and when the
    // soonest expires, `2 banked · expires 18:00`, with `1 usable` when one
    // can be claimed now.
    if let Some(count) = banked.banked_count {
        let mut phrase = format!("{count} banked");
        if let Some(expires) = banked.expires_at_ms.filter(|_| count > 0) {
            if expires <= now_ms {
                phrase.push_str(&format!(" · expired {}", clock(expires, now_ms)));
            } else {
                phrase.push_str(&format!(" · expires {}", clock(expires, now_ms)));
            }
        }
        if banked.available_count > 0 {
            phrase.push_str(&format!(" · {} usable", banked.available_count));
        }
        return phrase;
    }
    match banked.next_available_at_ms {
        Some(next) if banked.available_count == 0 => {
            if banked.freshness == "rolled_over" || next <= now_ms {
                format!("next: {} (passed; not observed since)", clock(next, now_ms))
            } else {
                format!("next: {}", clock(next, now_ms))
            }
        }
        _ => format!("{} {noun}", banked.available_count),
    }
}

/// RESETS: the bankable resets by their label (`3 banked`, `1 available`,
/// `next: 18:00`), `?` after an unconfirmed reading (Claude's mapping) and
/// `stale` after a stale one; [`NO_DATA_CELL`] for a Claude or Codex account
/// whose count was not observed yet and `-` for a provider without the
/// feature. `clock` as for [`reset_phrase`].
pub fn resets_cell(
    account: &AccountLimits,
    now_ms: i64,
    clock: &dyn Fn(i64, i64) -> String,
) -> String {
    match banked_resets(account) {
        Some(banked) => {
            let mut cell = reset_phrase(&banked, &account.limit_provider, now_ms, clock);
            if !banked.confirmed {
                cell.push('?');
            }
            if banked.freshness == "stale" {
                cell.push_str(" stale");
            }
            cell
        }
        None if matches!(
            account.limit_provider.as_str(),
            "anthropic" | "openai-chatgpt"
        ) =>
        {
            NO_DATA_CELL.to_string()
        }
        None => "-".to_string(),
    }
}

/// The freshness word of an account's newest reading at `now_ms`: `reset
/// since`, `fresh`, `stale`, `held`, `unknown`.
fn freshness_word(newest: &AccountLimitWindow, now_ms: i64) -> &'static str {
    if rolled_over(newest, now_ms) {
        return "reset since";
    }
    match newest.freshness.as_str() {
        "fresh" => "fresh",
        "stale" => "stale",
        "held" => "held",
        _ => "unknown",
    }
}

/// DATA: the freshness, age and (with `source`) source of the newest
/// reading (`fresh · 2m · api`), [`REFRESHING`] while some device refreshes
/// the account, [`NO_DATA_AVAILABLE`], or [`NO_LIMIT_SOURCE`].
pub fn data_cell(account: &AccountLimits, now_ms: i64, source: bool) -> String {
    if account.refreshing.is_some() {
        return REFRESHING.to_string();
    }
    if account.no_limit_source {
        return NO_LIMIT_SOURCE.to_string();
    }
    let Some(newest) = shown_windows(account).max_by_key(|window| window.observed_at_ms) else {
        return NO_DATA_AVAILABLE.to_string();
    };
    let age = short_duration(now_ms.saturating_sub(newest.observed_at_ms));
    if source {
        format!(
            "{} · {age} · {}",
            freshness_word(newest, now_ms),
            source_name(&newest.source)
        )
    } else {
        format!("{} · {age}", freshness_word(newest, now_ms))
    }
}

/// The account's plan, when one is known: the subscription's `family · tier`
/// when served, else (AL48) a Claude plan's renamed tier label (`Pro`, `Max`,
/// `Ultra`, `Max or Ultra`), else the plan tier.
pub fn plan_label(account: &AccountLimits) -> Option<String> {
    account
        .subscription
        .as_ref()
        .and_then(|subscription| {
            subscription
                .tier
                .as_deref()
                .or(subscription.raw_tier.as_deref())
                .map(|tier| format!("{} · {tier}", subscription.family))
        })
        .or_else(|| account.plan.as_ref().and_then(|plan| plan.label.clone()))
        .or_else(|| account.plan_tier.clone())
}

/// A window source's short name.
pub fn source_name(source: &str) -> &str {
    match source {
        "proxy_header" | "proxy_body" => "proxy",
        "provider_api" => "api",
        "browser_page" => "browser",
        "agent_output" => "agent",
        "legacy_accounts_toml" => "legacy",
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Durations and clock times
// ---------------------------------------------------------------------------

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

/// A duration as its two largest units, truncated: `3d4h`, `1h12m`, `22m`;
/// `<1m` under a minute.
pub fn short_duration(ms: i64) -> String {
    if ms < MINUTE_MS {
        return "<1m".to_string();
    }
    let minutes = ms / MINUTE_MS;
    let (days, hours, minutes) = (minutes / (24 * 60), (minutes / 60) % 24, minutes % 60);
    match (days, hours, minutes) {
        (0, 0, minutes) => format!("{minutes}m"),
        (0, hours, 0) => format!("{hours}h"),
        (0, hours, minutes) => format!("{hours}h{minutes}m"),
        (days, 0, _) => format!("{days}d"),
        (days, hours, _) => format!("{days}d{hours}h"),
    }
}

/// A compact duration as the WebUI's ETA shows it (`formatCompactDuration`):
/// `45s`, `12m`, `2h05m`, `3d6h`.
pub fn compact_duration(ms: i64) -> String {
    let whole = ms.max(0);
    if whole < MINUTE_MS {
        return format!("{}s", whole / 1000);
    }
    if whole < HOUR_MS {
        return format!("{}m", whole / MINUTE_MS);
    }
    if whole < DAY_MS {
        return format!("{}h{:02}m", whole / HOUR_MS, (whole % HOUR_MS) / MINUTE_MS);
    }
    format!("{}d{}h", whole / DAY_MS, (whole % DAY_MS) / HOUR_MS)
}

/// `at_ms` as a friendly clock time in `zone` (AL44's `formatClockTime`; a
/// surface shows no raw timestamp): `14:05` on the day of `now_ms`; the
/// weekday within six days either way (`Thu 14:05`); otherwise the date
/// (`Oct 19, 14:05`), with the year when it is not the current one
/// (`Oct 19, 2025, 14:05`). `?` for a time outside the calendar.
pub fn friendly_clock<Tz: chrono::TimeZone>(at_ms: i64, now_ms: i64, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (Some(at), Some(now)) = (
        zone.timestamp_millis_opt(at_ms).single(),
        zone.timestamp_millis_opt(now_ms).single(),
    ) else {
        return "?".to_string();
    };
    let days = (at.date_naive() - now.date_naive()).num_days().abs();
    if days == 0 {
        at.format("%H:%M").to_string()
    } else if days <= 6 {
        at.format("%a %H:%M").to_string()
    } else if chrono::Datelike::year(&at) == chrono::Datelike::year(&now) {
        at.format("%b %-d, %H:%M").to_string()
    } else {
        at.format("%b %-d, %Y, %H:%M").to_string()
    }
}

#[cfg(test)]
mod tests {
    //! The shared rules over contract values: pure functions, no mock.

    use super::*;
    use ah_rest_api_contract::{AccountFiveHourLimit, AccountPlan};

    /// 2026-10-21T12:00:00Z, the shared vectors' clock.
    const NOW: i64 = 1_792_584_000_000;

    fn window(
        kind: &str,
        used: Option<f64>,
        status: &str,
        reset: Option<i64>,
    ) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: kind.into(),
            scope: String::new(),
            label: None,
            used_percent: used,
            used: None,
            limit_value: None,
            unit: None,
            status: status.into(),
            reset_at_ms: reset,
            window_seconds: None,
            observed_at_ms: NOW - 2 * MINUTE_MS,
            freshness: "fresh".into(),
            source: "provider_api".into(),
            source_detail: None,
            device_id: "dev-al43-invented".into(),
        }
    }

    fn account(id: &str, windows: Vec<AccountLimitWindow>) -> AccountLimits {
        let (agent, name) = id.split_once(':').expect("an id");
        AccountLimits {
            account_id: id.into(),
            agent: agent.into(),
            name: name.into(),
            limit_provider: "anthropic".into(),
            plan_tier: None,
            subscription: None,
            signed_in: "signed_in".into(),
            availability: AccountAvailability {
                state: "now".into(),
                available_at_ms: None,
                reason: None,
                stale: false,
            },
            windows,
            credentials: Vec::new(),
            collectors: Vec::new(),
            no_limit_source: false,
            credential_summary: None,
            refreshing: None,
            last_refresh: None,
            last_fallback: None,
            reset_credits: None,
            pacing: None,
            limit_eta: None,
            runway: None,
            five_hour_limit: None,
            plan: None,
            created_at_ms: None,
            vault_credentials: Vec::new(),
            view: None,
            latest_binding: None,
        }
    }

    /// AL-AREQ17 (CLD-M10): a Claude account whose body stated grants shows
    /// `<n> banked · expires <time>` under RESETS, with the usable count when
    /// one is usable now; the expiry row is no window of its own; an expiry
    /// row from an older body is not paired with a newer count. Falsifying
    /// mutation: dropping the `observed_at_ms` check pairs the stale expiry.
    #[test]
    fn banked_resets_show_their_count_and_expiry() {
        let clock = |at: i64, _now: i64| format!("@{at}");
        let credits = |scope: &str, count: f64, reset: Option<i64>| AccountLimitWindow {
            window_kind: "credits".into(),
            scope: scope.into(),
            limit_value: Some(count),
            unit: Some("resets".into()),
            ..window("credits", None, "ok", reset)
        };
        let expires = NOW + 20 * HOUR_MS;
        let claude = account(
            "claude:zk-fixture",
            vec![
                window("weekly", Some(40.0), "ok", Some(NOW + 2 * DAY_MS)),
                credits(ah_rest_api_contract::RESET_CREDITS_SCOPE, 1.0, None),
                credits(
                    ah_rest_api_contract::RESET_CREDITS_EXPIRY_SCOPE,
                    3.0,
                    Some(expires),
                ),
            ],
        );
        assert_eq!(
            resets_cell(&claude, NOW, &clock),
            format!("3 banked · expires @{expires} · 1 usable?")
        );
        assert!(
            shown_windows(&claude)
                .all(|w| w.scope != ah_rest_api_contract::RESET_CREDITS_EXPIRY_SCOPE),
            "the expiry row is not a window of its own"
        );
        // An expiry read with an older body is left out.
        let mut older = claude.clone();
        older.windows[2].observed_at_ms -= MINUTE_MS;
        assert_eq!(resets_cell(&older, NOW, &clock), "1 available?");
        // Nothing usable now: the banked count and the expiry alone.
        let mut spent = claude.clone();
        spent.windows[1].limit_value = Some(0.0);
        assert_eq!(
            resets_cell(&spent, NOW, &clock),
            format!("3 banked · expires @{expires}?")
        );
    }

    /// `MAS-AREQ7`: the detail says the weekly reset, the unspent share and
    /// whether the weekly reset ordering decided the latest binding; the 5-hour
    /// window never stands in for the weekly one; a rolled-over window says its
    /// reset passed; an account with neither a weekly window nor a binding has
    /// no such lines.
    #[test]
    fn the_expiry_lines_say_the_weekly_reset_the_unspent_share_and_the_binding() {
        let clock = |at: i64, _now: i64| format!("@{at}");
        let weekly_reset = NOW + 3 * DAY_MS + 12 * HOUR_MS;
        let with_binding = account(
            "claude:work",
            vec![
                // The 5-hour window resets in an hour; the weekly one in 3d12h.
                window("rolling_5h", Some(90.0), "ok", Some(NOW + HOUR_MS)),
                window("weekly", Some(30.0), "ok", Some(weekly_reset)),
            ],
        );
        let mut binding = ah_account_limits::LatestBinding {
            reason: "policy".into(),
            reset_ordering_decided: true,
            at_ms: NOW - 5 * MINUTE_MS,
        };
        assert_eq!(
            expiry_lines(&with_binding, Some(&binding), NOW, &clock),
            vec![
                ("Weekly reset", format!("@{weekly_reset} (in 3d12h)")),
                ("Unspent", "70% of the weekly quota".to_string()),
                (
                    "Last binding",
                    "policy 5m ago, decided by the weekly reset ordering".to_string()
                ),
            ]
        );
        let expiry = weekly_expiry_at(&with_binding, NOW).expect("a weekly window");
        assert_eq!(expiry.bucket(), "2-4");

        // A binding the ordering did not decide says so.
        binding.reset_ordering_decided = false;
        binding.reason = "load_fallback".into();
        let lines = expiry_lines(&with_binding, Some(&binding), NOW, &clock);
        assert_eq!(
            lines.last().map(|(_, value)| value.as_str()),
            Some("load_fallback 5m ago, not decided by the weekly reset ordering")
        );

        // A rolled-over weekly window: the reset passed, the share reads unspent.
        let mut rolled = window("weekly", Some(80.0), "ok", Some(NOW - HOUR_MS));
        rolled.observed_at_ms = NOW - 2 * HOUR_MS;
        let rolled = account("claude:rolled", vec![rolled]);
        let lines = expiry_lines(&rolled, None, NOW, &clock);
        assert_eq!(
            lines[0],
            ("Weekly reset", format!("@{} (passed)", NOW - HOUR_MS))
        );
        assert_eq!(
            lines[1],
            ("Unspent", "100% of the weekly quota".to_string())
        );
        assert_eq!(
            weekly_expiry_at(&rolled, NOW).expect("rolled").bucket(),
            "unknown"
        );

        // Nothing to say without a weekly window or a binding.
        let five_hour_only = account(
            "claude:fresh",
            vec![window("rolling_5h", Some(10.0), "ok", Some(NOW + HOUR_MS))],
        );
        assert!(expiry_lines(&five_hour_only, None, NOW, &clock).is_empty());
    }

    /// The order key cycles through every order and reads back its spelling.
    #[test]
    fn the_orders_cycle_and_read_back_their_spelling() {
        let mut order = DenseOrder::default();
        assert_eq!(order, DenseOrder::Underutilization);
        let mut seen = Vec::new();
        for _ in 0..DenseOrder::ALL.len() {
            seen.push(order);
            assert_eq!(DenseOrder::from_key(order.key()), Some(order));
            order = order.next();
        }
        assert_eq!(order, DenseOrder::Underutilization, "the cycle wraps");
        assert_eq!(seen, DenseOrder::ALL);
        assert_eq!(DenseOrder::from_key("a later order"), None);
    }

    /// The bar's pace against the marker, the depleted and rolled-over
    /// windows, and the unknown share kept unknown (AL-AREQ9).
    #[test]
    fn the_bar_reads_the_marker_and_keeps_an_unknown_share_unknown() {
        // Two and a half hours into a five-hour window: the marker at 50 %.
        let reset = Some(NOW + 150 * MINUTE_MS);
        let bar = |used, status| match bar_of(
            &account("claude:a", vec![window("rolling_5h", used, status, reset)]),
            WindowKind::Rolling5h,
            NOW,
        ) {
            BarCell::Bar(bar) => bar,
            other => panic!("a bar, got {other:?}"),
        };
        assert_eq!(bar(Some(42.0), "ok").pace, Pace::Under);
        assert_eq!(bar(Some(50.0), "ok").pace, Pace::Under);
        assert_eq!(bar(Some(61.0), "ok").pace, Pace::Over);
        let full = bar(Some(100.0), "limited");
        assert_eq!((full.pace, full.depleted), (Pace::Full, true));
        assert_eq!(full.eta.state, LimitEtaState::Limited);
        let unknown = bar(None, "unknown");
        assert_eq!((unknown.used_percent, unknown.pace), (None, Pace::Unknown));
        assert!((bar(Some(42.0), "ok").expected_percent.expect("a marker") - 50.0).abs() < 1e-9);

        // A rolled-over window has no bar (AL51; its own test below).
        let mut rolled = window("rolling_5h", Some(80.0), "ok", Some(NOW - HOUR_MS));
        rolled.observed_at_ms = NOW - 2 * HOUR_MS;
        assert_eq!(
            bar_of(
                &account("claude:a", vec![rolled]),
                WindowKind::Rolling5h,
                NOW
            ),
            BarCell::RolledOver {
                reset_at_ms: Some(NOW - HOUR_MS)
            }
        );

        assert_eq!(
            bar_of(&account("claude:none", Vec::new()), WindowKind::Weekly, NOW),
            BarCell::NoData
        );
        let mut amp = account("amp:main", Vec::new());
        amp.no_limit_source = true;
        assert_eq!(bar_of(&amp, WindowKind::Rolling5h, NOW), BarCell::Absent);
    }

    /// The ETA's words, as the WebUI writes them.
    #[test]
    fn the_eta_reads_as_the_webui_writes_it() {
        let at = |state, at_ms| LimitEta { state, at_ms };
        assert_eq!(
            eta_label(
                &at(LimitEtaState::ExhaustsAt, Some(NOW + 100 * MINUTE_MS)),
                NOW
            )
            .as_deref(),
            Some("limit in ~1h40m")
        );
        assert_eq!(
            eta_label(
                &at(LimitEtaState::ExhaustsAt, Some(NOW + 65 * MINUTE_MS)),
                NOW
            )
            .as_deref(),
            Some("limit in ~1h05m")
        );
        assert_eq!(
            eta_label(&at(LimitEtaState::NotBeforeReset, None), NOW).as_deref(),
            Some("ok until reset")
        );
        assert_eq!(
            eta_label(&at(LimitEtaState::Idle, None), NOW).as_deref(),
            Some("idle")
        );
        assert_eq!(eta_label(&at(LimitEtaState::Unknown, None), NOW), None);
        assert_eq!(compact_duration(45_000), "45s");
        assert_eq!(compact_duration(3 * DAY_MS + 6 * HOUR_MS), "3d6h");
    }

    /// Friendly clock times (AL44): today, a weekday within six days, a date
    /// beyond, the year when it is not this one.
    #[test]
    fn friendly_clock_times_follow_the_webui_forms() {
        let utc = chrono::Utc;
        assert_eq!(friendly_clock(NOW + 3 * HOUR_MS, NOW, &utc), "15:00");
        // 2026-10-21 is a Wednesday.
        assert_eq!(friendly_clock(NOW + DAY_MS, NOW, &utc), "Thu 12:00");
        assert_eq!(friendly_clock(NOW - 2 * DAY_MS, NOW, &utc), "Mon 12:00");
        assert_eq!(
            friendly_clock(NOW + 10 * DAY_MS, NOW, &utc),
            "Oct 31, 12:00"
        );
        assert_eq!(
            friendly_clock(NOW - 400 * DAY_MS, NOW, &utc),
            "Sep 16, 2025, 12:00"
        );
        let east = chrono::FixedOffset::east_opt(9 * 3600).expect("an offset");
        assert_eq!(friendly_clock(NOW, NOW, &east), "21:00");
    }

    /// The availability and provider orders, evaluated at the clock.
    #[test]
    fn the_availability_and_provider_orders_are_evaluated_here() {
        let mut later = account(
            "claude:later",
            vec![window("rolling_5h", Some(10.0), "ok", None)],
        );
        later.availability = AccountAvailability {
            state: "at".into(),
            available_at_ms: Some(NOW + HOUR_MS),
            reason: None,
            stale: false,
        };
        let mut passed = account("claude:passed", Vec::new());
        passed.availability = AccountAvailability {
            state: "at".into(),
            available_at_ms: Some(NOW - MINUTE_MS),
            reason: None,
            stale: false,
        };
        let busy = account(
            "claude:busy",
            vec![window("rolling_5h", Some(70.0), "ok", None)],
        );
        let idle = account(
            "claude:idle",
            vec![window("rolling_5h", Some(5.0), "ok", None)],
        );
        let mut unknown = account("codex:unknown", Vec::new());
        unknown.availability.state = "unknown".into();
        unknown.limit_provider = "openai-chatgpt".into();
        let mut accounts = vec![unknown, later, busy, idle, passed];
        sort_accounts(&mut accounts, DenseOrder::Availability, NOW);
        let ids: Vec<&str> = accounts.iter().map(|a| a.account_id.as_str()).collect();
        // A passed "available at" is available now with no share (0).
        assert_eq!(
            ids,
            [
                "claude:passed",
                "claude:idle",
                "claude:busy",
                "claude:later",
                "codex:unknown"
            ]
        );
        sort_accounts(&mut accounts, DenseOrder::Provider, NOW);
        assert_eq!(accounts[0].limit_provider, "anthropic");
        assert_eq!(accounts[4].account_id, "codex:unknown");
    }

    /// The order vectors the WebUI view model is checked against too
    /// (`webui/app/src/viewmodel/__tests__/account-limits-vm.test.ts`;
    /// milestone AL45).
    const ORDER_VECTORS: &str =
        include_str!("../../ah-account-limits/tests/fixtures/pacing/order_vectors.json");

    /// A served window from one of the order vectors' rows.
    fn vector_window(row: &serde_json::Value) -> AccountLimitWindow {
        AccountLimitWindow {
            window_kind: row["window_kind"].as_str().expect("kind").into(),
            scope: row["scope"].as_str().expect("scope").into(),
            used_percent: row["used_percent"].as_f64(),
            status: row["status"].as_str().expect("status").into(),
            reset_at_ms: row["reset_at_ms"].as_i64(),
            window_seconds: row["window_seconds"].as_i64(),
            observed_at_ms: row["observed_at_ms"].as_i64().expect("observed_at_ms"),
            freshness: row["freshness"].as_str().expect("freshness").into(),
            ..window("rolling_5h", None, "ok", None)
        }
    }

    /// AL45: the underutilization order's depleted tail and the by-provider
    /// order agree with the shared vectors: weekly-depleted accounts by the
    /// weekly reset (none last), then 5-hour-depleted by the 5-hour reset,
    /// then (by provider) the weekly remaining share descending.
    #[test]
    fn test_al45_the_shared_order_vectors_hold_for_the_dense_orders() {
        let fixture: serde_json::Value = serde_json::from_str(ORDER_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(vectors.len() >= 3, "the fixture lost its vectors");
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let accounts: Vec<AccountLimits> = vector["accounts"]
                .as_array()
                .expect("accounts")
                .iter()
                .map(|row| {
                    let mut listed = account(
                        row["account_id"].as_str().expect("id"),
                        row["windows"]
                            .as_array()
                            .expect("windows")
                            .iter()
                            .map(vector_window)
                            .collect(),
                    );
                    listed.limit_provider =
                        row["limit_provider"].as_str().expect("provider").into();
                    listed
                })
                .collect();
            let ids = |order: DenseOrder| -> Vec<String> {
                let mut sorted = accounts.clone();
                sort_accounts(&mut sorted, order, now_ms);
                sorted.into_iter().map(|account| account.account_id).collect()
            };
            let expected: Vec<String> = vector["expected"]["underutilization"]
                .as_array()
                .expect("underutilization")
                .iter()
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(
                ids(DenseOrder::Underutilization),
                expected,
                "{name}: underutilization"
            );
            let expected: Vec<String> = vector["expected"]["provider"]
                .as_array()
                .expect("provider")
                .iter()
                .flat_map(|group| group["accounts"].as_array().expect("accounts").iter())
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(ids(DenseOrder::Provider), expected, "{name}: provider");
        }
    }

    /// AL45: the depleted order reads the windows at the clock: a weekly
    /// window that rolls over while the table is watched leaves the
    /// weekly-depleted group, and the order moves with it.
    #[test]
    fn test_al45_a_weekly_reset_that_passes_leaves_the_weekly_depleted_group() {
        let weekly = |reset| AccountLimitWindow {
            window_seconds: Some(604_800),
            ..window("weekly", Some(100.0), "limited", Some(reset))
        };
        let soon = account("claude:soon", vec![weekly(NOW + MINUTE_MS)]);
        let late = account("claude:late", vec![weekly(NOW + 2 * HOUR_MS)]);
        let five = account(
            "claude:five",
            vec![window(
                "rolling_5h",
                Some(100.0),
                "limited",
                Some(NOW + HOUR_MS),
            )],
        );
        let ids = |accounts: &[AccountLimits]| -> Vec<String> {
            accounts.iter().map(|account| account.account_id.clone()).collect()
        };
        let mut accounts = vec![five.clone(), late.clone(), soon.clone()];
        sort_accounts(&mut accounts, DenseOrder::Underutilization, NOW);
        assert_eq!(
            ids(&accounts),
            ["claude:soon", "claude:late", "claude:five"]
        );
        sort_accounts(&mut accounts, DenseOrder::Provider, NOW);
        assert_eq!(
            ids(&accounts),
            ["claude:soon", "claude:late", "claude:five"]
        );
        // Two minutes on, claude:soon's weekly window has rolled over: it is
        // no longer depleted (a presumed 0 %, the most remaining) and leaves
        // the depleted tail of the default order for the unknown group.
        let later = NOW + 2 * MINUTE_MS;
        sort_accounts(&mut accounts, DenseOrder::Underutilization, later);
        assert_eq!(
            ids(&accounts),
            ["claude:soon", "claude:late", "claude:five"]
        );
        assert_eq!(depletion_key_at(&soon, later).group, None);
        sort_accounts(&mut accounts, DenseOrder::Provider, later);
        assert_eq!(
            ids(&accounts),
            ["claude:late", "claude:five", "claude:soon"]
        );
    }

    /// AL51 (Open Question 23, Option B): a rolled-over window's cell is its
    /// reset time only, while a fresh, stale or held window keeps its bar;
    /// and the orders still read the rolled-over window at its presumed 0 %,
    /// so every shared order vector keeps its order and a rolled-over
    /// account its place.
    #[test]
    fn test_al51_bar_of_a_rolled_over_window_is_its_reset_time() {
        let utc = |at: i64, now: i64| friendly_clock(at, now, &chrono::Utc);
        // 2026-10-21T12:00Z; the 5-hour window reset at 11:05, read at 09:30.
        let reset = NOW - 55 * MINUTE_MS;
        let mut rolled = window("rolling_5h", Some(80.0), "ok", Some(reset));
        rolled.observed_at_ms = NOW - 150 * MINUTE_MS;
        let rolled_account = account("claude:rolled", vec![rolled.clone()]);
        let cell = bar_of(&rolled_account, WindowKind::Rolling5h, NOW);
        assert_eq!(
            cell,
            BarCell::RolledOver {
                reset_at_ms: Some(reset)
            }
        );
        assert_eq!(rolled_over_cell(Some(reset), NOW, &utc), "reset at 11:05");
        assert_eq!(
            rolled_over_detail(Some(reset), NOW, &utc),
            "reset 11:05 — not observed since"
        );
        assert_eq!(rolled_over_cell(None, NOW, &utc), "reset since");
        // A weekly window that reset on an earlier day reads its friendly date.
        assert_eq!(
            rolled_over_cell(Some(NOW - 2 * DAY_MS), NOW, &utc),
            "reset at Mon 12:00"
        );
        // A server that said `rolled_over` (its clock ahead of this one).
        let mut served = window("weekly", Some(0.0), "unknown", Some(NOW + MINUTE_MS));
        served.freshness = "rolled_over".into();
        assert!(matches!(
            bar_of(
                &account("claude:served", vec![served]),
                WindowKind::Weekly,
                NOW
            ),
            BarCell::RolledOver { .. }
        ));
        // The same window before its reset is a bar; a stale and a held one too.
        assert!(matches!(
            bar_of(&rolled_account, WindowKind::Rolling5h, reset - MINUTE_MS),
            BarCell::Bar(_)
        ));
        let mut stale = window("rolling_5h", Some(30.0), "ok", Some(NOW + HOUR_MS));
        stale.freshness = "stale".into();
        stale.observed_at_ms = NOW - 5 * HOUR_MS;
        let mut held = window("weekly", Some(100.0), "limited", Some(NOW + DAY_MS));
        held.freshness = "held".into();
        held.observed_at_ms = NOW - 3 * DAY_MS;
        let mixed = account("claude:mixed", vec![stale, held]);
        assert!(matches!(
            bar_of(&mixed, WindowKind::Rolling5h, NOW),
            BarCell::Bar(Bar {
                used_percent: Some(_),
                ..
            })
        ));
        assert!(matches!(
            bar_of(&mixed, WindowKind::Weekly, NOW),
            BarCell::Bar(Bar { depleted: true, .. })
        ));

        // The orders: the rolled-over account paces at its presumed 0 (the
        // most underutilized, ahead of a paced and an unknown account), and
        // is never depleted.
        assert_eq!(pacing_at(&rolled_account, NOW).score, Some(0.0));
        assert_eq!(depletion_key_at(&rolled_account, NOW).group, None);
        let paced = account(
            "claude:a-paced",
            vec![window(
                "rolling_5h",
                Some(10.0),
                "ok",
                Some(NOW + 150 * MINUTE_MS),
            )],
        );
        let unread = account(
            "claude:b-unread",
            vec![window("weekly", None, "unknown", None)],
        );
        let mut accounts = vec![unread, paced, rolled_account];
        sort_accounts(&mut accounts, DenseOrder::Underutilization, NOW);
        let ids: Vec<&str> = accounts.iter().map(|a| a.account_id.as_str()).collect();
        assert_eq!(ids, ["claude:rolled", "claude:a-paced", "claude:b-unread"]);

        // Every shared order vector: its rolled-over windows are reset-only
        // cells, and its orders are unchanged.
        let fixture: serde_json::Value = serde_json::from_str(ORDER_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let mut rolled_seen = 0;
        for vector in fixture["vectors"].as_array().expect("vectors") {
            let name = vector["name"].as_str().expect("name");
            let accounts: Vec<AccountLimits> = vector["accounts"]
                .as_array()
                .expect("accounts")
                .iter()
                .map(|row| {
                    let mut listed = account(
                        row["account_id"].as_str().expect("id"),
                        row["windows"]
                            .as_array()
                            .expect("windows")
                            .iter()
                            .map(vector_window)
                            .collect(),
                    );
                    listed.limit_provider =
                        row["limit_provider"].as_str().expect("provider").into();
                    listed
                })
                .collect();
            for listed in &accounts {
                for kind in [WindowKind::Rolling5h, WindowKind::Weekly] {
                    let Some(shown) = account_wide(listed, kind.as_str()) else {
                        continue;
                    };
                    let cell = bar_of(listed, kind, now_ms);
                    if rolled_over(shown, now_ms) {
                        rolled_seen += 1;
                        assert_eq!(
                            cell,
                            BarCell::RolledOver {
                                reset_at_ms: shown.reset_at_ms
                            },
                            "{name}: {}",
                            listed.account_id
                        );
                    } else {
                        assert!(
                            matches!(cell, BarCell::Bar(_)),
                            "{name}: {}",
                            listed.account_id
                        );
                    }
                }
            }
            let ids = |order: DenseOrder| -> Vec<String> {
                let mut sorted = accounts.clone();
                sort_accounts(&mut sorted, order, now_ms);
                sorted.into_iter().map(|account| account.account_id).collect()
            };
            let expected: Vec<String> = vector["expected"]["underutilization"]
                .as_array()
                .expect("underutilization")
                .iter()
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(ids(DenseOrder::Underutilization), expected, "{name}");
            let expected: Vec<String> = vector["expected"]["provider"]
                .as_array()
                .expect("provider")
                .iter()
                .flat_map(|group| group["accounts"].as_array().expect("accounts").iter())
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(ids(DenseOrder::Provider), expected, "{name}: provider");
        }
        assert!(rolled_seen > 0, "the vectors lost their rolled-over window");
    }

    /// The vectors of accounts with no 5-hour limit (milestone AL48), read
    /// by the WebUI view model too
    /// (`webui/app/src/viewmodel/__tests__/account-limits-vm.test.ts`).
    const FIVE_HOUR_LIMIT_VECTORS: &str =
        include_str!("../../ah-account-limits/tests/fixtures/pacing/five_hour_limit_vectors.json");

    /// One account of the AL48 vectors as a server serves it: its
    /// `five_hour_limit` (`null` is a server that predates AL48), its `plan`
    /// (the vector's expected plan) and its windows, the superseded 5-hour
    /// row of an absent account included as an older hub would send it.
    fn five_hour_vector_account(row: &serde_json::Value) -> AccountLimits {
        let mut listed = account(
            row["account_id"].as_str().expect("id"),
            row["windows"].as_array().expect("windows").iter().map(vector_window).collect(),
        );
        listed.limit_provider = row["limit_provider"].as_str().expect("provider").into();
        listed.plan_tier = row["plan_tier"].as_str().map(str::to_string);
        let limit = &row["five_hour_limit"];
        listed.five_hour_limit = (!limit.is_null()).then(|| AccountFiveHourLimit {
            state: limit["state"].as_str().expect("state").into(),
            reason: limit["reason"].as_str().map(str::to_string),
            verified: limit["verified"].as_bool(),
            evidence: None,
        });
        let plan = &row["expected"]["plan"];
        listed.plan = (!plan.is_null()).then(|| AccountPlan {
            tier: plan["tier"].as_str().expect("tier").into(),
            label: plan["label"].as_str().map(str::to_string),
            raw_tier: listed.plan_tier.clone(),
        });
        listed
    }

    /// AL48: the shared vectors hold for the dense rules. The orders are
    /// the expected ones (an absent account paced on its weekly window and
    /// never 5h-depleted); the 5h cell is "no 5h cap" exactly for an absent
    /// account; the pace's state, score and basis match; and the plan reads
    /// its renamed label.
    #[test]
    fn test_al48_the_shared_five_hour_limit_vectors_hold_for_the_dense_rules() {
        let fixture: serde_json::Value =
            serde_json::from_str(FIVE_HOUR_LIMIT_VECTORS).expect("vectors");
        let now_ms = fixture["now_ms"].as_i64().expect("now_ms");
        let vectors = fixture["vectors"].as_array().expect("vectors");
        assert!(!vectors.is_empty(), "the fixture lost its vectors");
        let mut absent_seen = 0;
        for vector in vectors {
            let name = vector["name"].as_str().expect("name");
            let rows = vector["accounts"].as_array().expect("accounts");
            let accounts: Vec<AccountLimits> = rows.iter().map(five_hour_vector_account).collect();
            for (row, listed) in rows.iter().zip(&accounts) {
                let id = &listed.account_id;
                let expected = &row["expected"];
                let no_cap = expected["five_hour_cell"].as_str() == Some("no_cap");
                absent_seen += usize::from(no_cap);
                let cell = bar_of(listed, WindowKind::Rolling5h, now_ms);
                assert_eq!(
                    cell == BarCell::NoFiveHourCap,
                    no_cap,
                    "{name}: {id}: the 5h cell, got {cell:?}"
                );
                if no_cap {
                    assert_eq!(account_wide(listed, "rolling_5h"), None, "{name}: {id}");
                    assert!(
                        matches!(
                            bar_of(listed, WindowKind::Weekly, now_ms),
                            BarCell::Bar(_) | BarCell::NoData | BarCell::Absent
                        ),
                        "{name}: {id}: the weekly cell"
                    );
                }

                let pacing = pacing_at(listed, now_ms);
                let served = &expected["pacing"];
                assert_eq!(
                    pacing.state.as_str(),
                    served["state"].as_str().expect("state"),
                    "{name}: {id}: pacing state"
                );
                assert_eq!(
                    pacing.basis.as_str(),
                    served["basis"].as_str().expect("basis"),
                    "{name}: {id}: pacing basis"
                );
                match (pacing.score, served["score"].as_f64()) {
                    (Some(got), Some(want)) => {
                        assert!(
                            (got - want).abs() < 1e-9,
                            "{name}: {id}: score {got} != {want}"
                        );
                    }
                    (got, want) => assert_eq!(got, want, "{name}: {id}: score"),
                }
                assert_eq!(
                    pacing.depleted_window.map(WindowKind::as_str),
                    served["depleted_window"].as_str(),
                    "{name}: {id}: depleted window"
                );

                assert_eq!(
                    plan_label(listed).as_deref(),
                    expected["plan"]["label"].as_str(),
                    "{name}: {id}: plan label"
                );
            }
            let ids = |order: DenseOrder| -> Vec<String> {
                let mut sorted = accounts.clone();
                sort_accounts(&mut sorted, order, now_ms);
                sorted.into_iter().map(|account| account.account_id).collect()
            };
            let expected: Vec<String> = vector["expected"]["underutilization"]
                .as_array()
                .expect("underutilization")
                .iter()
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(
                ids(DenseOrder::Underutilization),
                expected,
                "{name}: underutilization"
            );
            let expected: Vec<String> = vector["expected"]["provider"][0]["accounts"]
                .as_array()
                .expect("provider")
                .iter()
                .map(|id| id.as_str().expect("an id").to_string())
                .collect();
            assert_eq!(ids(DenseOrder::Provider), expected, "{name}: provider");
        }
        assert!(absent_seen > 0, "the fixture lost its absent accounts");
    }

    /// A setup-token probe's reading and the proxy's own both say `proxy` in
    /// the DATA cell: the probe's `source_detail` tag
    /// (`setup-token-probe`) is for counting its calls, not a new source
    /// word, and the readers key on `source`.
    #[test]
    fn test_a_probe_tagged_reading_shows_as_proxy_like_the_proxy_reading() {
        for detail in [
            ah_account_limits::SETUP_TOKEN_PROBE_SOURCE_DETAIL,
            "anthropic-ratelimit-unified",
        ] {
            let mut five = window("rolling_5h", Some(40.0), "ok", Some(NOW + HOUR_MS));
            five.source = "proxy_header".into();
            five.source_detail = Some(detail.into());
            let account = account("claude:probed", vec![five]);
            assert_eq!(
                data_cell(&account, NOW, true),
                "fresh · 2m · proxy",
                "{detail}"
            );
        }
        assert_eq!(
            ah_account_limits::SETUP_TOKEN_PROBE_SOURCE_DETAIL,
            "setup-token-probe"
        );
    }

    /// AL48: the cells of an absent account never read its superseded
    /// 5-hour row: RESETS IN's 5-hour side is `-`, DATA reads the newest
    /// shown reading, the pace says `(weekly)`, and the same rows with the
    /// state `unknown` read as before.
    #[test]
    fn test_al48_an_absent_accounts_cells_skip_the_superseded_five_hour_row() {
        let mut five = window("rolling_5h", Some(90.0), "ok", Some(NOW + 2 * HOUR_MS));
        five.observed_at_ms = NOW - MINUTE_MS;
        five.source = "proxy_header".into();
        let mut weekly = window("weekly", Some(10.0), "ok", Some(NOW + 5 * DAY_MS));
        weekly.window_seconds = Some(604_800);
        weekly.observed_at_ms = NOW - 12 * MINUTE_MS;
        let unknown = account("claude:ultra", vec![five, weekly]);
        let mut absent = unknown.clone();
        absent.five_hour_limit = Some(AccountFiveHourLimit {
            state: "absent".into(),
            reason: None,
            verified: Some(true),
            evidence: None,
        });

        assert!(has_no_five_hour_limit(&absent) && !has_no_five_hour_limit(&unknown));
        assert_eq!(resets_in_cell(&unknown, NOW), "2h · 5d");
        assert_eq!(resets_in_cell(&absent, NOW), "- · 5d");
        assert_eq!(data_cell(&unknown, NOW, true), "fresh · 1m · proxy");
        assert_eq!(data_cell(&absent, NOW, true), "fresh · 12m · api");
        assert_eq!(shown_windows(&absent).count(), 1);
        // Two days into the week, a tenth used: 0.10 / (2/7) = 0.35.
        assert_eq!(
            pace_phrase(&absent, NOW).as_deref(),
            Some("0.35× ideal pace (weekly)")
        );
        let five_hour_pace = pace_phrase(&unknown, NOW).expect("a pace");
        assert!(!five_hour_pace.contains("weekly"), "{five_hour_pace}");
        assert!(matches!(
            bar_of(&unknown, WindowKind::Rolling5h, NOW),
            BarCell::Bar(_)
        ));

        // Signals that disagree read as before.
        let mut disagree = unknown.clone();
        disagree.five_hour_limit = Some(AccountFiveHourLimit {
            state: "unknown".into(),
            reason: Some("signals_disagree".into()),
            verified: None,
            evidence: None,
        });
        assert!(matches!(
            bar_of(&disagree, WindowKind::Rolling5h, NOW),
            BarCell::Bar(_)
        ));
        assert_eq!(resets_in_cell(&disagree, NOW), "2h · 5d");

        // The detail line: the evidence of an absent limit, the
        // disagreement, and nothing for an account read as before.
        let detail = |account: &AccountLimits| {
            five_hour_limit_detail(account, NOW).map(|(key, value)| format!("{key}: {value}"))
        };
        assert_eq!(
            detail(&absent).as_deref(),
            Some("Verified: no 5-hour limit")
        );
        let mut evidenced = absent.clone();
        if let Some(limit) = evidenced.five_hour_limit.as_mut() {
            limit.evidence = Some(ah_rest_api_contract::AccountFiveHourEvidence {
                signal: "usage_api".into(),
                verdict: "absent".into(),
                source: "provider_api".into(),
                source_detail: Some("/api/oauth/usage".into()),
                observed_at_ms: NOW - 12 * MINUTE_MS,
                device_id: "dev-al48-invented".into(),
            });
        }
        assert_eq!(
            detail(&evidenced).as_deref(),
            Some("Verified: no 5-hour limit (usage API, 12m ago)")
        );
        assert_eq!(
            detail(&disagree).as_deref(),
            Some("5-hour limit: signals disagree")
        );
        assert_eq!(
            (pace_key(&absent, NOW), pace_key(&unknown, NOW)),
            ("Pace", "5h pace")
        );
        assert_eq!(five_hour_limit_detail(&unknown, NOW), None);
    }

    /// AL48, the mixed-version case: a hub that predates AL48 serves a
    /// 5-hour-limit marker row as an ordinary `other` window (and no
    /// `five_hour_limit`). No rule here reads it: it is not shown, not the
    /// newest reading, and the account reads exactly as without it.
    #[test]
    fn test_al48_a_marker_served_by_a_pre_al48_hub_is_no_window() {
        let mut weekly = window("weekly", Some(10.0), "ok", Some(NOW + 5 * DAY_MS));
        weekly.observed_at_ms = NOW - 12 * MINUTE_MS;
        let five = window("rolling_5h", Some(40.0), "ok", Some(NOW + 2 * HOUR_MS));
        let plain = account("claude:mixed", vec![five, weekly]);
        let mut marker = window("other", None, "ok", None);
        marker.scope = "five_hour_limit/api".into();
        marker.label = Some("absent".into());
        marker.observed_at_ms = NOW;
        let mut with_marker = plain.clone();
        with_marker.windows.push(marker);

        assert_eq!(shown_windows(&with_marker).count(), 2);
        assert!(
            shown_windows(&with_marker).all(|window| window.window_kind != "other"),
            "the marker is shown"
        );
        assert_eq!(
            data_cell(&with_marker, NOW, true),
            data_cell(&plain, NOW, true)
        );
        assert_eq!(
            resets_in_cell(&with_marker, NOW),
            resets_in_cell(&plain, NOW)
        );
        assert_eq!(pace_phrase(&with_marker, NOW), pace_phrase(&plain, NOW));
        // Without a served state the 5-hour window is read as before.
        assert!(matches!(
            bar_of(&with_marker, WindowKind::Rolling5h, NOW),
            BarCell::Bar(_)
        ));
    }
}
