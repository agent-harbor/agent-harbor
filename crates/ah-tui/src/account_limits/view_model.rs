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
            Some(words) => format!("The account limits could not be read: {words}"),
            None => "Reading the account limits…".to_string(),
        })
    } else if accounts.is_empty() {
        Some("No accounts.".to_string())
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
        order_label: format!("Sort: {}", model.order().label()),
        rows,
        selected,
        detail,
        notice,
    }
}

// ---------------------------------------------------------------------------
// The view line
// ---------------------------------------------------------------------------

/// What the hub did, in words, from the view's `reason`: the fixed
/// vocabulary only, never response text (spec § Failure modes).
fn hub_failure_phrase(hub: &str, reason: Option<&str>) -> String {
    match reason {
        Some("unreachable") => format!("{hub} unreachable"),
        Some("timeout") => format!("{hub} not answering"),
        Some("refused") => format!("{hub} refused this device's credential"),
        Some("unavailable") => format!("{hub} unavailable (server error)"),
        Some("unsupported") => format!("{hub} does not serve account limits"),
        Some("all_addresses_unreachable") => format!("{hub} unreachable at every address"),
        Some("all_addresses_timeout") => format!("{hub} not answering at any address"),
        _ => format!("{hub} could not be read"),
    }
}

/// Which copy the page shows in the hub's place (the WebUI's `copyPhrase`).
fn copy_phrase(view: &AccountLimitsView, now_ms: i64, zone: ClockZone) -> String {
    let as_of = view.as_of_ms;
    if view.scope.as_deref() == Some("own_device") {
        let fleet = match as_of {
            None => "this device has no fleet copy".to_string(),
            Some(at) => format!(
                "the fleet copy, as of {}, is too old to show",
                zone.clock(at, now_ms)
            ),
        };
        return format!("showing this device's own readings only ({fleet})");
    }
    match as_of {
        None => "showing this device's local copy".to_string(),
        Some(at) => format!(
            "showing this device's local copy as of {}",
            zone.clock(at, now_ms)
        ),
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
                text: "Showing this device's local copy; the source does not report a hub view"
                    .to_string(),
                warning: true,
            }
        } else {
            ViewLine {
                text: "Reading the account limits…".to_string(),
                warning: false,
            }
        };
    };
    let hub_name = view.hub.as_deref().filter(|name| !name.is_empty());
    match view.origin.as_str() {
        view_origin::HUB => ViewLine {
            text: format!(
                "{} · {}",
                match hub_name {
                    Some(name) => format!("Fleet view from hub {name}"),
                    None => "Fleet view from this hub".to_string(),
                },
                if live { "live" } else { "connecting" }
            ),
            warning: false,
        },
        view_origin::LOCAL_ONLY => ViewLine {
            text: "This device's data only (no hub configured)".to_string(),
            warning: false,
        },
        view_origin::LOCAL_FALLBACK => {
            let hub = match hub_name {
                Some(name) => format!("Hub {name}"),
                None => "The hub".to_string(),
            };
            let since = view
                .hub_unreachable_since_ms
                .map(|since| format!(" since {}", zone.clock(since, now_ms)))
                .unwrap_or_default();
            // A refused credential is the one failure the operator fixes on
            // this device: name the catalog entry and the command.
            let fix = if view.reason.as_deref() == Some("refused") {
                match hub_name {
                    Some(name) => {
                        format!(
                            ". Check its [servers.{name}] entry, or run ah login --server {name}"
                        )
                    }
                    None => ". Check its [servers] entry, or run ah login".to_string(),
                }
            } else {
                String::new()
            };
            ViewLine {
                text: format!(
                    "{}{since}; {}{fix}",
                    hub_failure_phrase(&hub, view.reason.as_deref()),
                    copy_phrase(view, now_ms, zone)
                ),
                warning: true,
            }
        }
        view_origin::LOCAL => {
            let hub = match hub_name {
                Some(name) => format!("hub {name}"),
                None => "the hub".to_string(),
            };
            let copy = copy_phrase(view, now_ms, zone);
            let mut sentence = copy.chars();
            let copy = match sentence.next() {
                Some(first) => first.to_uppercase().chain(sentence).collect::<String>(),
                None => copy,
            };
            ViewLine {
                text: format!("{copy}, as asked; not {hub}'s fleet view"),
                warning: true,
            }
        }
        // An origin this version does not know: say only what is certain.
        _ => ViewLine {
            text: "Showing data that is not the hub's fleet view".to_string(),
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
            reset_in(account, "weekly", "wk", now_ms),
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
pub fn factor_word(kind: &str) -> &'static str {
    match kind {
        "totp" => "TOTP",
        "passkey" => "passkey",
        "email" => "email",
        _ => "other",
    }
}

/// A signed-in state in words, from its fixed vocabulary.
fn signed_in_word(state: &str) -> &'static str {
    match state {
        "signed_in" => "signed in",
        "signed_out" => "signed out",
        "invalid" => "credential refused",
        _ => "unknown",
    }
}

/// `5h`, `Weekly`, or the window's kind and scope.
fn window_name(window: &AccountLimitWindow) -> String {
    match (window.window_kind.as_str(), window.scope.is_empty()) {
        ("rolling_5h", true) => "5h".to_string(),
        ("weekly", true) => "Weekly".to_string(),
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
            Some(used) => format!("{used:.0}% used"),
            None => "share not stated".to_string(),
        });
        parts.push(format!("status {}", window.status));
    }
    match (window.used, window.limit_value) {
        _ if rolled => {}
        (Some(used), Some(limit)) => parts.push(format!(
            "{} / {}{}",
            number(used),
            number(limit),
            window.unit.as_deref().map(|unit| format!(" {unit}")).unwrap_or_default()
        )),
        (None, Some(limit)) => parts.push(format!(
            "limit {}{}",
            number(limit),
            window.unit.as_deref().map(|unit| format!(" {unit}")).unwrap_or_default()
        )),
        _ => {}
    }
    if let Some(reset) = window.reset_at_ms.filter(|_| !rolled) {
        if reset > now_ms {
            parts.push(format!(
                "resets {} (in {})",
                zone.clock(reset, now_ms),
                dense::short_duration(reset - now_ms)
            ));
        } else {
            parts.push(format!("reset {}", zone.clock(reset, now_ms)));
        }
    }
    parts.push(format!(
        "{} {} ago via {} on {}",
        window.freshness,
        dense::short_duration(now_ms.saturating_sub(window.observed_at_ms)),
        dense::source_name(&window.source),
        window.device_id
    ));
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
        "now" if availability.stale => "available now (stale reading)".to_string(),
        "now" => "available now".to_string(),
        "at" => match availability.available_at_ms {
            Some(at) => format!(
                "available in {} ({})",
                dense::short_duration(at.saturating_sub(now_ms)),
                zone.clock(at, now_ms)
            ),
            None => "available later".to_string(),
        },
        _ => match availability.reason.as_deref() {
            Some(reason) => format!("unknown ({})", reason.replace('_', " ")),
            None => "unknown".to_string(),
        },
    };
    format!("Availability: {words}")
}

fn credential_line(account: &AccountLimits, now_ms: i64, zone: ClockZone) -> Option<String> {
    let summary = account.credential_summary.as_ref()?;
    let mut parts = Vec::new();
    let agent = &summary.agent_credential;
    if let Some(kind) = agent.kind.as_deref() {
        let mut part = format!("Credential: {}", agent_credential_label(kind));
        if let Some(device) = agent.device_id.as_deref() {
            part.push_str(&format!(" on {device}"));
        }
        parts.push(part);
    }
    if summary.soft.present {
        parts.push(match summary.soft.expires_at_ms {
            Some(at) if at > now_ms => format!("session until {}", zone.clock(at, now_ms)),
            Some(_) => "session expired".to_string(),
            None => "session".to_string(),
        });
    } else {
        parts.push("no session".to_string());
    }
    if summary.hard.factor_kinds.is_empty() {
        parts.push("no 2FA".to_string());
    } else {
        let kinds: Vec<&str> =
            summary.hard.factor_kinds.iter().map(|kind| factor_word(kind)).collect();
        parts.push(format!("2FA: {}", kinds.join(", ")));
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
        lines.push(line("The provider publishes no usage limits.".to_string()));
    } else if windows.is_empty() {
        lines.push(line(
            "No reading yet: run a prompt with the account to populate it.".to_string(),
        ));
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
        lines.push(line(format!(
            "Resets: {}{}",
            dense::reset_phrase(&banked, &account.limit_provider, now_ms, &clock),
            if banked.confirmed {
                ""
            } else {
                " (unconfirmed)"
            }
        )));
    }
    lines.push(line(availability_line(account, now_ms, zone)));
    lines.push(line(format!(
        "Signed in: {}",
        signed_in_word(&account.signed_in)
    )));
    for collector in &account.collectors {
        let mut parts =
            vec![collector.last_outcome.clone().unwrap_or_else(|| "not run".to_string())];
        if let Some(at) = collector.last_success_at_ms {
            parts.push(format!(
                "last success {} ago",
                dense::short_duration(now_ms.saturating_sub(at))
            ));
        }
        if let Some(until) = collector.backoff_until_ms.filter(|until| *until > now_ms) {
            parts.push(format!("backing off until {}", zone.clock(until, now_ms)));
        } else if let Some(next) = collector.next_due_at_ms {
            parts.push(format!("next {}", zone.clock(next, now_ms)));
        }
        lines.push(line(format!(
            "Collector {}{}: {}",
            collector.collector,
            collector
                .device_id
                .as_deref()
                .map(|device| format!(" on {device}"))
                .unwrap_or_default(),
            parts.join(", ")
        )));
    }
    if let Some(refreshing) = &account.refreshing {
        lines.push(line(format!(
            "Refreshing for {}{} ({})",
            dense::short_duration(now_ms.saturating_sub(refreshing.started_at_ms)),
            refreshing
                .device_id
                .as_deref()
                .map(|device| format!(" on {device}"))
                .unwrap_or_default(),
            refreshing.trigger
        )));
    }
    if let Some(last) = &account.last_refresh {
        lines.push(line(format!(
            "Last refresh {} ago{}{}: {}{}",
            dense::short_duration(now_ms.saturating_sub(last.finished_at_ms)),
            last.device_id
                .as_deref()
                .map(|device| format!(" on {device}"))
                .unwrap_or_default(),
            last.served_by.as_deref().map(|path| format!(" via {path}")).unwrap_or_default(),
            last.outcome,
            if last.fell_back { " (fell back)" } else { "" }
        )));
    }
    if let Some(credentials) = credential_line(account, now_ms, zone) {
        lines.push(line(credentials));
    }
    lines
}
