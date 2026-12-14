// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits page's **ViewModel**: the display projection of the
//! [`AccountLimitsPageModel`] at one moment (`specs/Account-Limits-Dashboard.md`
//! § "TUI limits page"; the WebUI's `toViewLine`, `toLimitBarModel` and
//! `toLimitEtaModel` in `webui/shared/src/viewmodel/account-limits-vm.ts`).
//!
//! Every cell is already in words: the view only lays them out. The
//! projection reads the contract types through
//! [`ah_account_limits_hub::dense`], the rules `ah account-limits` prints
//! with, and adds the page's own: the view line, the bar's geometry, the
//! row detail.
//!
//! **No secret.** Nothing here has a field for a token, cookie or seed, and
//! nothing copies a free-text credential field into one: the credential
//! badges are built from fixed vocabularies (the agent credential's kind
//! through `agent_credential_label`, the factor kinds through
//! [`factor_word`]), times and device ids. A vault credential's id, label or
//! holder, a factor's label and a fact's source never reach a frame.

use ah_account_limits::WindowKind;
use ah_account_limits_hub::dense::{self, BarCell, Pace};
use ah_rest_api_contract::{
    AccountLimitWindow, AccountLimits, AccountLimitsView, agent_credential_label, view_origin,
};

use super::model::AccountLimitsPageModel;
use crate::l10n::tr;
use ah_l10n::{Msg, t};

/// The time zone clock times are shown in: the terminal's, or a fixed one
/// (tests, so frames do not depend on the host).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockZone {
    /// The host's local time zone.
    Local,
    /// A fixed offset from UTC.
    Fixed(chrono::FixedOffset),
}

impl ClockZone {
    /// `at_ms` as a friendly clock time against `now_ms` (AL44's forms,
    /// [`dense::friendly_clock`]).
    pub fn clock(&self, at_ms: i64, now_ms: i64) -> String {
        match self {
            ClockZone::Local => dense::friendly_clock(at_ms, now_ms, &chrono::Local),
            ClockZone::Fixed(zone) => dense::friendly_clock(at_ms, now_ms, zone),
        }
    }
}

/// How a cell is colored. Color always comes with a word or a glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Plain text.
    Normal,
    /// Under the ideal burn.
    Ok,
    /// Over the ideal burn, a limit ahead, a stale reading, the fallback.
    Warning,
    /// Depleted.
    Limited,
    /// Secondary text.
    Muted,
}

/// The header's line: where the rows come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewLine {
    pub text: String,
    /// The warning style (a `⚠` and the warning color): every origin but the
    /// hub's and `local_only`, so a local copy is never mistaken for the
    /// hub's view.
    pub warning: bool,
}

/// A 5h or Weekly cell, ready to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum BarView {
    /// No such window, or no limit source: `-`.
    Absent,
    /// No reading yet: `—`.
    NoData,
    /// No 5-hour limit (milestone AL48; a verified Ultra account): the words
    /// `no 5h cap` in place of the bar, with no fill, marker or ETA.
    NoFiveHourCap,
    /// A window whose reset passed since it was last read (milestone AL51,
    /// Open Question 23, Option B): its reset time only, `reset at 14:05`
    /// ([`dense::rolled_over_cell`]), with no fill, marker, word or ETA.
    RolledOver {
        /// `reset at 14:05`.
        text: String,
    },
    /// A window.
    Bar {
        /// The used share as a fraction of the bar, 0-1; `None` when the
        /// provider stated no share (the bar is then empty and the word `?`).
        fill: Option<f64>,
        /// The ideal-burn marker's position, 0-1; `None` when unknown.
        marker: Option<f64>,
        /// `under`, `over`, `full`, `?` (no share); `None` when the share is
        /// known but the marker is not.
        word: Option<&'static str>,
        tone: Tone,
        /// The ETA under the bar (`limit in ~1h40m`, `ok until reset`,
        /// `limited`, `idle`), and its compact form for a narrow table
        /// (`limit ~1h40m`, `ok`, `limited`, `idle`).
        eta: Option<(String, String)>,
        eta_tone: Tone,
    },
}

/// One account's row.
#[derive(Debug, Clone, PartialEq)]
pub struct RowView {
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The line under the account: the provider and, when known, the plan
    /// (`anthropic · max`). The first to go on a narrow table after Data.
    pub provider_plan: String,
    pub five_hour: BarView,
    pub weekly: BarView,
    /// Resets in: the 5-hour reset (`5h 2h14m`) and, under it, the weekly
    /// one (`wk 3d6h`); `-` for a side with none ahead.
    pub resets_in: (String, String),
    /// Resets: the bankable resets (`3 banked`, `1 available?`).
    pub resets: String,
    /// Data: freshness and age (`fresh · 2m`), `refreshing…`, `no data yet`,
    /// `no limit source`.
    pub data: String,
    /// The newest reading's source (`api`), shown after Data while it fits.
    pub data_source: Option<String>,
    pub data_tone: Tone,
}

/// One line of the open row's detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailLine {
    pub text: String,
    pub tone: Tone,
}

/// What the page shows at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct PageView {
    pub view_line: ViewLine,
    /// `Sort: 5h underutilization`.
    pub order_label: String,
    pub rows: Vec<RowView>,
    /// The selected row's index.
    pub selected: Option<usize>,
    /// The open row's index and its detail.
    pub detail: Option<(usize, Vec<DetailLine>)>,
    /// Shown instead of rows: reading, a failure, or no accounts.
    pub notice: Option<String>,
}

/// The page at `now_ms` (the source's time), clock times in `zone`.
pub fn project(model: &AccountLimitsPageModel, now_ms: i64, zone: ClockZone) -> PageView {
    let accounts = model.accounts_in_order(now_ms);
    let selected_id = model.selected(now_ms);
    let rows: Vec<RowView> = accounts.iter().map(|account| row_of(account, now_ms, zone)).collect();
    let index_of = |id: &str| accounts.iter().position(|account| account.account_id == id);
    let selected = selected_id.as_deref().and_then(index_of);
    let detail = model.open().and_then(|id| {
        let index = index_of(id)?;
        Some((index, detail_of(&accounts[index], now_ms, zone)))
    });
    let notice = if !model.has_list() {
        Some(match model.failure() {
            Some(words) => tr(&t!(
                "The account limits could not be read: {$words}",
                words = words.to_string()
            )),
            None => tr(&reading_words()),
        })
    } else if accounts.is_empty() {
        Some(tr(&t!("No accounts.")))
    } else {
        None
    };
    PageView {
        view_line: view_line(
            model.view(),
            model.has_list(),
            model.is_live(),
            now_ms,
            zone,
        ),
        order_label: tr(&t!(
            "Sort: {$order}",
            order = model.order().label().to_string(),
            comment = "order is the sort order's name."
        )),
        rows,
        selected,
        detail,
        notice,
    }
}

// ---------------------------------------------------------------------------
// The view line
// ---------------------------------------------------------------------------

/// `Reading the account limits…`, shown while the first list is read.
fn reading_words() -> Msg {
    crate::l10n::msg::tui::account_limits_reading()
}

/// `Weekly`, the weekly window's name in the row detail and the narrow
/// table's header.
pub(crate) fn weekly_word() -> String {
    tr(&crate::l10n::msg::tui::account_limits_weekly())
}

/// What the hub did, in words, from the view's `reason`: the fixed
/// vocabulary only, never response text (spec § Failure modes). `hub` is
/// [`hub_subject`]'s phrase.
fn hub_failure_phrase(hub: &str, reason: Option<&str>) -> String {
    tr(&match reason {
        Some("unreachable") => t!(
            "{$hub} unreachable",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
        Some("timeout") => t!(
            "{$hub} not answering",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
        Some("refused") => t!(
            "{$hub} refused this device's credential",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
        Some("unavailable") => t!(
            "{$hub} unavailable (server error)",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
        Some("unsupported") => t!(
            "{$hub} does not serve account limits",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
        Some("all_addresses_unreachable") => {
            t!(
                "{$hub} unreachable at every address",
                comment = "hub is the hub's name with its article (Hub ci, The hub)."
            )
        }
        Some("all_addresses_timeout") => {
            t!(
                "{$hub} not answering at any address",
                comment = "hub is the hub's name with its article (Hub ci, The hub)."
            )
        }
        _ => t!(
            "{$hub} could not be read",
            comment = "hub is the hub's name with its article (Hub ci, The hub)."
        ),
    })
}

/// Which copy the page shows in the hub's place (the WebUI's `copyPhrase`).
fn copy_phrase(view: &AccountLimitsView, now_ms: i64, zone: ClockZone) -> String {
    let as_of = view.as_of_ms;
    if view.scope.as_deref() == Some("own_device") {
        let fleet = match as_of {
            None => tr(&t!("this device has no fleet copy")),
            Some(at) => tr(&t!(
                "the fleet copy, as of {$time}, is too old to show",
                time = zone.clock(at, now_ms),
                comment = "time is a clock time or date."
            )),
        };
        return tr(&t!(
            "showing this device's own readings only ({$fleet})",
            comment = "fleet says why the fleet copy is not shown."
        ));
    }
    match as_of {
        None => tr(&t!("showing this device's local copy")),
        Some(at) => tr(&t!(
            "showing this device's local copy as of {$time}",
            time = zone.clock(at, now_ms),
            comment = "time is a clock time or date."
        )),
    }
}

/// The header's view line (spec § "The local fallback copy"; the WebUI's
/// `toViewLine`): the hub's view quietly, every local copy in the warning
/// style with the words; no line but the hub's says "Fleet view from hub".
pub fn view_line(
    view: Option<&AccountLimitsView>,
    has_list: bool,
    live: bool,
    now_ms: i64,
    zone: ClockZone,
) -> ViewLine {
    let Some(view) = view else {
        return if has_list {
            ViewLine {
                text: tr(&t!(
                    "Showing this device's local copy; the source does not report a hub view"
                )),
                warning: true,
            }
        } else {
            ViewLine {
                text: tr(&reading_words()),
                warning: false,
            }
        };
    };
    let hub_name = view.hub.as_deref().filter(|name| !name.is_empty());
    match view.origin.as_str() {
        view_origin::HUB => ViewLine {
            text: tr(&match (hub_name, live) {
                (Some(name), true) => t!("Fleet view from hub {$name} · live"),
                (Some(name), false) => t!("Fleet view from hub {$name} · connecting"),
                (None, true) => t!("Fleet view from this hub · live"),
                (None, false) => t!("Fleet view from this hub · connecting"),
            }),
            warning: false,
        },
        view_origin::LOCAL_ONLY => ViewLine {
            text: tr(&t!("This device's data only (no hub configured)")),
            warning: false,
        },
        view_origin::LOCAL_FALLBACK => {
            let hub = tr(&match hub_name {
                Some(name) => t!(
                    "Hub {$name}",
                    comment = "Starts a sentence: the hub named name."
                ),
                None => t!("The hub", comment = "Starts a sentence."),
            });
            let failure = hub_failure_phrase(&hub, view.reason.as_deref());
            let copy = copy_phrase(view, now_ms, zone);
            let time = view.hub_unreachable_since_ms.map(|since| zone.clock(since, now_ms));
            // A refused credential is the one failure the operator fixes on
            // this device: the line then names the catalog entry and the
            // command. One message per shape of the line (whether the outage's
            // start is known, which fix it names), so a translation orders the
            // whole line rather than receiving fragments.
            let refused = view.reason.as_deref() == Some("refused");
            let text = tr(&match (time, refused, hub_name) {
                (None, false, _) => t!(
                    "{$failure}; {$copy}",
                    comment = "failure says how the hub failed (Hub ci unreachable); copy says which copy is shown instead."
                ),
                (Some(time), false, _) => t!(
                    "{$failure} since {$time}; {$copy}",
                    comment = "failure says how the hub failed (Hub ci unreachable); time is a clock time or date; copy says which copy is shown instead."
                ),
                (None, true, Some(name)) => t!(
                    "{$failure}; {$copy}. Check its [servers.{$name}] entry, or run ah login --server {$name}",
                    comment = "failure says how the hub failed; copy says which copy is shown instead; [servers.name] is a configuration section and ah login a command, keep them."
                ),
                (Some(time), true, Some(name)) => t!(
                    "{$failure} since {$time}; {$copy}. Check its [servers.{$name}] entry, or run ah login --server {$name}",
                    comment = "failure says how the hub failed; time is a clock time or date; copy says which copy is shown instead; [servers.name] is a configuration section and ah login a command, keep them."
                ),
                (None, true, None) => t!(
                    "{$failure}; {$copy}. Check its [servers] entry, or run ah login",
                    comment = "failure says how the hub failed; copy says which copy is shown instead; [servers] is a configuration section and ah login a command, keep them."
                ),
                (Some(time), true, None) => t!(
                    "{$failure} since {$time}; {$copy}. Check its [servers] entry, or run ah login",
                    comment = "failure says how the hub failed; time is a clock time or date; copy says which copy is shown instead; [servers] is a configuration section and ah login a command, keep them."
                ),
            });
            ViewLine {
                text,
                warning: true,
            }
        }
        view_origin::LOCAL => {
            let hub = tr(&match hub_name {
                Some(name) => t!(
                    "hub {$name}",
                    comment = "Inside a sentence: the hub named name."
                ),
                None => t!("the hub", comment = "Inside a sentence."),
            });
            let copy = copy_phrase(view, now_ms, zone);
            let mut sentence = copy.chars();
            let copy = match sentence.next() {
                Some(first) => first.to_uppercase().chain(sentence).collect::<String>(),
                None => copy,
            };
            ViewLine {
                text: tr(&t!(
                    "{$copy}, as asked; not {$hub}'s fleet view",
                    comment = "copy says which copy is shown; hub is the hub (hub ci, the hub)."
                )),
                warning: true,
            }
        }
        // An origin this version does not know: say only what is certain.
        _ => ViewLine {
            text: tr(&t!("Showing data that is not the hub's fleet view")),
            warning: true,
        },
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

fn bar_view(account: &AccountLimits, kind: WindowKind, now_ms: i64, zone: ClockZone) -> BarView {
    let bar = match dense::bar_of(account, kind, now_ms) {
        BarCell::Absent => return BarView::Absent,
        BarCell::NoData => return BarView::NoData,
        BarCell::NoFiveHourCap => return BarView::NoFiveHourCap,
        BarCell::RolledOver { reset_at_ms } => {
            return BarView::RolledOver {
                text: dense::rolled_over_cell(reset_at_ms, now_ms, &|at, now| zone.clock(at, now)),
            };
        }
        BarCell::Bar(bar) => bar,
    };
    let fill = if bar.depleted {
        Some(1.0)
    } else {
        bar.used_percent.map(|used| (used / 100.0).clamp(0.0, 1.0))
    };
    let (word, tone) = if bar.used_percent.is_none() && !bar.depleted {
        (Some("?"), Tone::Muted)
    } else {
        let tone = match bar.pace {
            Pace::Under => Tone::Ok,
            Pace::Over => Tone::Warning,
            Pace::Full => Tone::Limited,
            Pace::Unknown => Tone::Normal,
        };
        (bar.pace.word(), tone)
    };
    let eta = dense::eta_label(&bar.eta, now_ms).map(|long| {
        let short = match bar.eta.state {
            ah_account_limits::LimitEtaState::ExhaustsAt => long.replace("limit in ~", "limit ~"),
            ah_account_limits::LimitEtaState::NotBeforeReset => "ok".to_string(),
            _ => long.clone(),
        };
        (long, short)
    });
    let eta_tone = match bar.eta.state {
        ah_account_limits::LimitEtaState::ExhaustsAt => Tone::Warning,
        ah_account_limits::LimitEtaState::Limited => Tone::Limited,
        _ => Tone::Muted,
    };
    BarView::Bar {
        fill,
        marker: bar.expected_percent.map(|expected| (expected / 100.0).clamp(0.0, 1.0)),
        word,
        tone,
        eta,
        eta_tone,
    }
}

/// `5h 2h14m`, `wk 3d6h`, or `-` with nothing ahead.
fn reset_in(account: &AccountLimits, kind: &str, label: &str, now_ms: i64) -> String {
    match dense::reset_in(account, kind, now_ms) {
        Some(left) => format!("{label} {left}"),
        None => format!("{label} -"),
    }
}

fn row_of(account: &AccountLimits, now_ms: i64, zone: ClockZone) -> RowView {
    let clock = |at: i64, now: i64| zone.clock(at, now);
    let resets_in = if account.no_limit_source {
        ("-".to_string(), String::new())
    } else if dense::awaits_first_observation(account) {
        (dense::NO_DATA_CELL.to_string(), String::new())
    } else {
        (
            reset_in(account, "rolling_5h", "5h", now_ms),
            reset_in(
                account,
                "weekly",
                &tr(&t!(
                    "wk",
                    comment = "Short for weekly: the weekly usage-limit window, as in wk 3d6h (time left)."
                )),
                now_ms,
            ),
        )
    };
    let reading = account.refreshing.is_none() && !account.no_limit_source;
    // A superseded 5-hour window (AL48) is not the newest reading shown.
    let newest = dense::shown_windows(account).max_by_key(|window| window.observed_at_ms);
    let data_source = newest
        .filter(|_| reading)
        .map(|window| dense::source_name(&window.source).to_string());
    let data = dense::data_cell(account, now_ms, false);
    let data_tone = if data.starts_with("stale") {
        Tone::Warning
    } else {
        Tone::Muted
    };
    RowView {
        account_id: account.account_id.clone(),
        provider_plan: match dense::plan_label(account) {
            Some(plan) => format!("{} · {plan}", account.limit_provider),
            None => account.limit_provider.clone(),
        },
        five_hour: bar_view(account, WindowKind::Rolling5h, now_ms, zone),
        weekly: bar_view(account, WindowKind::Weekly, now_ms, zone),
        resets_in,
        resets: dense::resets_cell(account, now_ms, &clock),
        data,
        data_source,
        data_tone,
    }
}

// ---------------------------------------------------------------------------
// The row detail
// ---------------------------------------------------------------------------

/// A factor kind in a fixed vocabulary; any other kind reads `other`, so a
/// served free-text value is never shown.
pub fn factor_word(kind: &str) -> String {
    match kind {
        // An acronym, the same in every language.
        "totp" => "TOTP".to_string(),
        "passkey" => tr(&t!(
            "passkey",
            comment = "A second-factor method: a passkey."
        )),
        "email" => tr(&t!(
            "email",
            comment = "A second-factor method: a code sent by email."
        )),
        _ => tr(&t!(
            "other",
            comment = "A second-factor method this version does not name."
        )),
    }
}

/// A signed-in state in words, from its fixed vocabulary.
fn signed_in_word(state: &str) -> String {
    tr(&match state {
        "signed_in" => t!("signed in"),
        "signed_out" => t!("signed out"),
        "invalid" => t!("credential refused"),
        _ => unknown_word(),
    })
}

/// `unknown`: a state this version cannot name.
fn unknown_word() -> Msg {
    crate::l10n::msg::tui::account_limits_unknown()
}

/// `5h`, `Weekly`, or the window's kind and scope.
fn window_name(window: &AccountLimitWindow) -> String {
    match (window.window_kind.as_str(), window.scope.is_empty()) {
        ("rolling_5h", true) => "5h".to_string(),
        ("weekly", true) => weekly_word(),
        (kind, true) => kind.replace('_', " "),
        (kind, false) => format!("{} {}", kind.replace('_', " "), window.scope),
    }
}

/// A number without a trailing `.0`.
fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value:.2}")
    }
}

fn window_line(window: &AccountLimitWindow, now_ms: i64, zone: ClockZone) -> DetailLine {
    let mut parts = Vec::new();
    let rolled = dense::rolled_over(window, now_ms);
    if rolled {
        // Milestone AL51: the reset only, with no share and none of the
        // counts of the reading before it.
        parts.push(dense::rolled_over_detail(
            window.reset_at_ms,
            now_ms,
            &|at, now| zone.clock(at, now),
        ));
    } else {
        parts.push(match window.used_percent.filter(|used| used.is_finite()) {
            Some(used) => tr(&t!(
                "{$used}% used",
                used = format!("{used:.0}"),
                comment = "used is a whole percentage."
            )),
            None => tr(&t!("share not stated")),
        });
        parts.push(tr(&t!(
            "status {$status}",
            status = window.status.clone(),
            comment = "status is the provider's word for the window's state."
        )));
    }
    match (window.used, window.limit_value) {
        _ if rolled => {}
        (Some(used), Some(limit)) => parts.push(format!(
            "{} / {}{}",
            number(used),
            number(limit),
            window.unit.as_deref().map(|unit| format!(" {unit}")).unwrap_or_default()
        )),
        (None, Some(limit)) => parts.push(tr(&t!(
            "limit {$limit}",
            limit = format!(
                "{}{}",
                number(limit),
                window.unit.as_deref().map(|unit| format!(" {unit}")).unwrap_or_default()
            ),
            comment = "limit is a number with its unit."
        ))),
        _ => {}
    }
    if let Some(reset) = window.reset_at_ms.filter(|_| !rolled) {
        if reset > now_ms {
            parts.push(tr(&t!(
                "resets {$time} (in {$left})",
                time = zone.clock(reset, now_ms),
                left = dense::short_duration(reset - now_ms),
                comment = "time is a clock time or date; left a short duration (2h14m)."
            )));
        } else {
            parts.push(tr(&t!(
                "reset {$time}",
                time = zone.clock(reset, now_ms),
                comment = "The window was reset at time, a clock time or date."
            )));
        }
    }
    parts.push(tr(&t!(
        "{$freshness} {$ago} ago via {$source} on {$device}",
        freshness = window.freshness.to_string(),
        ago = dense::short_duration(now_ms.saturating_sub(window.observed_at_ms)),
        source = dense::source_name(&window.source).to_string(),
        device = window.device_id.clone(),
        comment = "freshness is the reading's freshness (fresh, stale); ago a short duration; source how it was read; device a device id."
    )));
    DetailLine {
        text: format!("{}: {}", window_name(window), parts.join(" · ")),
        tone: if window.status == "limited" && !rolled {
            Tone::Limited
        } else {
            Tone::Normal
        },
    }
}

fn availability_line(account: &AccountLimits, now_ms: i64, zone: ClockZone) -> String {
    let availability = dense::availability_at(account, now_ms);
    let words = match availability.state.as_str() {
        "now" if availability.stale => tr(&t!("available now (stale reading)")),
        "now" => tr(&t!("available now")),
        "at" => match availability.available_at_ms {
            Some(at) => tr(&t!(
                "available in {$left} ({$time})",
                left = dense::short_duration(at.saturating_sub(now_ms)),
                time = zone.clock(at, now_ms),
                comment = "left is a short duration (2h14m); time a clock time or date."
            )),
            None => tr(&t!("available later")),
        },
        _ => match availability.reason.as_deref() {
            Some(reason) => tr(&t!(
                "unknown ({$reason})",
                reason = reason.replace('_', " "),
                comment = "reason is the provider's word for why availability is not known."
            )),
            None => tr(&unknown_word()),
        },
    };
    tr(&t!("Availability: {$words}"))
}

fn credential_line(account: &AccountLimits, now_ms: i64, zone: ClockZone) -> Option<String> {
    let summary = account.credential_summary.as_ref()?;
    let mut parts = Vec::new();
    let agent = &summary.agent_credential;
    if let Some(kind) = agent.kind.as_deref() {
        let label = agent_credential_label(kind).to_string();
        parts.push(tr(&match agent.device_id.as_deref() {
            Some(device) => t!(
                "Credential: {$label} on {$device}",
                comment = "label is the credential's kind; device a device id."
            ),
            None => t!(
                "Credential: {$label}",
                comment = "label is the credential's kind."
            ),
        }));
    }
    if summary.soft.present {
        parts.push(match summary.soft.expires_at_ms {
            Some(at) if at > now_ms => tr(&t!(
                "session until {$time}",
                time = zone.clock(at, now_ms),
                comment = "A signed-in session that lasts until time, a clock time or date."
            )),
            Some(_) => tr(&t!("session expired")),
            None => tr(&t!("session", comment = "A signed-in session is present.")),
        });
    } else {
        parts.push(tr(&t!("no session")));
    }
    if summary.hard.factor_kinds.is_empty() {
        parts.push(tr(&t!("no 2FA")));
    } else {
        let methods = summary
            .hard
            .factor_kinds
            .iter()
            .map(|kind| factor_word(kind))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(tr(&t!(
            "2FA: {$methods}",
            comment = "methods lists the account's second-factor methods (TOTP, passkey)."
        )));
    }
    Some(parts.join(" · "))
}

/// The open row's detail (spec § "TUI limits page", "Row detail"): every
/// window with its status and absolute reset, the raw numbers, the pace, the
/// banked resets, the availability, every device's collector state and last
/// refresh, and the credential badges.
fn detail_of(account: &AccountLimits, now_ms: i64, zone: ClockZone) -> Vec<DetailLine> {
    let line = |text: String| DetailLine {
        text,
        tone: Tone::Normal,
    };
    let mut lines = Vec::new();
    // A superseded 5-hour window (AL48) is not listed.
    let mut windows: Vec<&AccountLimitWindow> = dense::shown_windows(account).collect();
    // The account-wide 5-hour and weekly windows first, then the rest.
    let rank = |window: &AccountLimitWindow| match (
        window.window_kind.as_str(),
        window.scope.is_empty(),
    ) {
        ("rolling_5h", true) => 0,
        ("weekly", true) => 1,
        _ => 2,
    };
    windows.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.window_kind.cmp(&b.window_kind))
            .then_with(|| a.scope.cmp(&b.scope))
    });
    if account.no_limit_source {
        lines.push(line(tr(&t!("The provider publishes no usage limits."))));
    } else if windows.is_empty() {
        lines.push(line(tr(&t!(
            "No reading yet: run a prompt with the account to populate it."
        ))));
    }
    for window in windows {
        lines.push(window_line(window, now_ms, zone));
    }
    // Milestone AL48: an absent 5-hour limit with its evidence, or signals
    // that disagree; nothing for an account read as before.
    if let Some((key, value)) = dense::five_hour_limit_detail(account, now_ms) {
        lines.push(line(format!("{key}: {value}")));
    }
    if let Some(pace) = dense::pace_phrase(account, now_ms) {
        // An account with no 5-hour limit is paced on its weekly window.
        lines.push(line(format!(
            "{}: {pace}",
            dense::pace_key(account, now_ms)
        )));
    }
    if let Some(banked) = dense::banked_resets(account) {
        let clock = |at: i64, now: i64| zone.clock(at, now);
        let phrase = dense::reset_phrase(&banked, &account.limit_provider, now_ms, &clock);
        lines.push(line(tr(&if banked.confirmed {
            t!(
                "Resets: {$phrase}",
                comment = "phrase lists the banked limit resets."
            )
        } else {
            t!(
                "Resets: {$phrase} (unconfirmed)",
                comment = "phrase lists the banked limit resets."
            )
        })));
    }
    lines.push(line(availability_line(account, now_ms, zone)));
    lines.push(line(tr(&t!(
        "Signed in: {$state}",
        state = signed_in_word(&account.signed_in)
    ))));
    for collector in &account.collectors {
        let mut parts = vec![collector.last_outcome.clone().unwrap_or_else(|| tr(&t!("not run")))];
        if let Some(at) = collector.last_success_at_ms {
            parts.push(tr(&t!(
                "last success {$ago} ago",
                ago = dense::short_duration(now_ms.saturating_sub(at)),
                comment = "ago is a short duration (2h14m)."
            )));
        }
        if let Some(until) = collector.backoff_until_ms.filter(|until| *until > now_ms) {
            parts.push(tr(&t!(
                "backing off until {$time}",
                time = zone.clock(until, now_ms),
                comment = "time is a clock time or date."
            )));
        } else if let Some(next) = collector.next_due_at_ms {
            parts.push(tr(&t!(
                "next {$time}",
                time = zone.clock(next, now_ms),
                comment = "The collector's next run, at time (a clock time or date)."
            )));
        }
        let name = collector.collector.clone();
        let state = parts.join(", ");
        lines.push(line(tr(&match collector.device_id.as_deref() {
            Some(device) => t!(
                "Collector {$name} on {$device}: {$state}",
                comment = "name is a usage collector; device a device id; state its last outcome and schedule."
            ),
            None => t!(
                "Collector {$name}: {$state}",
                comment = "name is a usage collector; state its last outcome and schedule."
            ),
        })));
    }
    if let Some(refreshing) = &account.refreshing {
        let elapsed = dense::short_duration(now_ms.saturating_sub(refreshing.started_at_ms));
        let trigger = refreshing.trigger.to_string();
        lines.push(line(tr(&match refreshing.device_id.as_deref() {
            Some(device) => t!(
                "Refreshing for {$elapsed} on {$device} ({$trigger})",
                comment = "elapsed is a short duration (2m); device a device id; trigger what started the refresh."
            ),
            None => t!(
                "Refreshing for {$elapsed} ({$trigger})",
                comment = "elapsed is a short duration (2m); trigger what started the refresh."
            ),
        })));
    }
    if let Some(last) = &account.last_refresh {
        // The refresh's facts: how long ago, then where it ran and the path
        // that served it, each only when known.
        let ago = dense::short_duration(now_ms.saturating_sub(last.finished_at_ms));
        let mut text = tr(&t!(
            "Last refresh {$ago} ago",
            comment = "ago is a short duration (2h14m)."
        ));
        if let Some(device) = last.device_id.as_deref() {
            text.push(' ');
            text.push_str(&tr(&t!(
                "on {$device}",
                comment = "Where a refresh ran: a device id."
            )));
        }
        if let Some(path) = last.served_by.as_deref() {
            text.push(' ');
            text.push_str(&tr(&t!(
                "via {$path}",
                comment = "How a refresh was served: the path's name."
            )));
        }
        text.push_str(": ");
        text.push_str(&last.outcome);
        if last.fell_back {
            text.push(' ');
            text.push_str(&tr(&t!(
                "(fell back)",
                comment = "The refresh fell back to another path."
            )));
        }
        lines.push(line(text));
    }
    if let Some(credentials) = credential_line(account, now_ms, zone) {
        lines.push(line(credentials));
    }
    lines
}
