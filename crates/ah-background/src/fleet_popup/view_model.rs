// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Fleet popup's view model: the reads mapped to rows, top to bottom,
//! as specs/Fleet-Balance/Fleet-Summary.md § Tray presentation orders them
//! (header, saving, the three indicators, the bottleneck and what would
//! help, capacity now, going to waste, the footer). Each row carries its
//! strings, its plot paths and its colours as semantic roles; the Slint
//! window (`ui/fleet_popup.slint`) only draws generic rows, so a design
//! change is an edit here or in the style global, not in the window.

use super::{
    derive::{
        self, CAPACITY_ROWS, CPU_TARGET, CpuStat, Factor, NearLimitState, PracticalLimitInput,
        ProxyInput, ResponseStat, Tone,
    },
    plot::{self, PlotFrame},
    reads::{DaemonState, FleetReads, Gap, PopupInput, parse_time_ms},
};
use crate::tray_activity::{classify_activity, format_rate, format_tooltip};

/// The indicators' window: the last hour.
pub const INDICATOR_WINDOW_MS: i64 = 60 * 60 * 1000;
/// The sessions' step lines are 5-minute steps (`SESSIONS_TILE_STEP_MS`,
/// FleetDialog.tsx).
pub const SESSIONS_STEP_MS: i64 = 300_000;
/// A stretch longer than this without a sample is a gap in the line (three
/// minutes for the CPU, Fleet-Summary.md § Fleet CPU over time; the same for
/// the activity, whose samples come every 15 s).
pub const MAX_GAP_MS: i64 = 180_000;
/// How many remedies the tray lists (Fleet-Summary.md § Remedies).
pub const TRAY_REMEDY_COUNT: usize = 2;

/// The geometry the view model draws at: the plots' size, dashes and ticks,
/// and the scales' headroom. Every value is `FleetPopupStyle`'s
/// (`ui/fleet_popup.slint`), read from the window ([`super::popup_metrics`]),
/// so the style global is the one source of the popup's visual constants.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopupMetrics {
    /// The plots' size in logical pixels.
    pub plot_width: f32,
    pub plot_height: f32,
    /// A dashed plot line's on and off lengths.
    pub plot_dash: (f32, f32),
    /// The ticks where a series leaves the plot above it.
    pub plot_tick: f32,
    /// A plot's top over its highest value.
    pub plot_headroom: f64,
    /// The burn plot's top over its target.
    pub burn_target_headroom: f64,
    /// The capacity bars' scale over the largest capacity.
    pub capacity_headroom: f64,
}

/// A plot line's stroke weight; `FleetPopupStyle.plot-stroke` gives its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineWeight {
    /// The indicator's own series.
    Main,
    /// A second series on the same plot (the waiting sessions).
    Second,
    /// Rules and the CPU's faint high and low loads.
    Thin,
}

impl LineWeight {
    pub fn key(self) -> &'static str {
        match self {
            LineWeight::Main => "main",
            LineWeight::Second => "second",
            LineWeight::Thin => "thin",
        }
    }
}

/// A colour, by meaning; `FleetPopupStyle.role-color` maps it per theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Text,
    Secondary,
    Muted,
    Brand,
    BrandFaint,
    Waiting,
    /// The waiting colour for lines and fills (the text one meets 4.5:1).
    WaitingLine,
    Warning,
    Error,
    Success,
    Active,
    Rule,
}

impl Role {
    pub fn key(self) -> &'static str {
        match self {
            Role::Text => "text",
            Role::Secondary => "secondary",
            Role::Muted => "muted",
            Role::Brand => "brand",
            Role::BrandFaint => "brand-faint",
            Role::Waiting => "waiting",
            Role::WaitingLine => "waiting-line",
            Role::Warning => "warning",
            Role::Error => "error",
            Role::Success => "success",
            Role::Active => "active",
            Role::Rule => "rule",
        }
    }
}

impl From<Tone> for Role {
    fn from(tone: Tone) -> Self {
        match tone {
            Tone::Neutral => Role::Secondary,
            Tone::Error => Role::Error,
            Tone::Warning => Role::Warning,
            Tone::Success => Role::Success,
            Tone::Active => Role::Active,
        }
    }
}

/// The three indicators (`Indicator`, fleet-pulse-vm.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    Sessions,
    Burn,
    Cpu,
}

impl Indicator {
    pub fn key(self) -> &'static str {
        match self {
            Indicator::Sessions => "sessions",
            Indicator::Burn => "burn",
            Indicator::Cpu => "cpu",
        }
    }
}

/// What a control does. Opening it (the app, a URL, accepting a remedy) is
/// the tray's job (STL-M13); the popup only reports which.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PopupTarget {
    /// The app's fleet dialog with this indicator in focus.
    Indicator(Indicator),
    /// The app's fleet dialog at this capacity's node.
    Capacity(Factor),
    /// A remedy: accepted from the popup when it `runs_inline`, then the app
    /// opens its `href` (Fleet-Summary.md § Remedies); with no `href` there
    /// is nothing to open.
    Remedy {
        id: String,
        href: Option<String>,
        runs_inline: bool,
    },
    OpenApp,
    AccountLimits,
    /// The app's Health page (Agent-Harbor-GUI.md § Health Page, proposed:
    /// it has no deep link yet).
    Health,
    /// Start the daemon (Fleet-Popup.md § When the daemon is asleep).
    WakeDaemon,
}

impl PopupTarget {
    /// The `agent-harbor://` link the control opens, where it has one
    /// (Fleet-Summary.md § Tray presentation; Handling-AH-URL-Scheme.md).
    pub fn link(&self) -> Option<String> {
        match self {
            PopupTarget::Indicator(indicator) => {
                Some(format!("agent-harbor://fleet?focus={}", indicator.key()))
            }
            PopupTarget::Capacity(factor) => Some(format!(
                "agent-harbor://fleet/capacity/factor:{}",
                factor.key()
            )),
            PopupTarget::OpenApp => Some("agent-harbor://".to_owned()),
            PopupTarget::AccountLimits => Some("agent-harbor://account-limits".to_owned()),
            PopupTarget::Remedy { .. } | PopupTarget::Health | PopupTarget::WakeDaemon => None,
        }
    }
}

/// The kinds of row the window draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    /// The vital signs in words: `text` the first line, `detail` the second.
    Header,
    /// "as of 2h ago": the reads are older than their sample interval.
    Stale,
    /// The **Wake Agent Harbor** button.
    Wake,
    /// The one money line the spec allows.
    Saving,
    Divider,
    /// An indicator: `text` its name, `detail` its numbers, `value` its
    /// corner, `lines` its plot (or `note` in the plot's place).
    Indicator,
    /// The bottleneck sentence (or the reassurance).
    Verdict,
    /// A secondary line under the verdict.
    VerdictNote,
    /// A section's label.
    Heading,
    /// A remedy's summary line, a button; `strong` highlights the first.
    Remedy,
    /// A plain line (`role` colours it).
    Note,
    /// A read the server does not serve: `text` what, `detail` its need.
    Gap,
    /// The capacities' key above their bars.
    CapacityKey,
    /// A capacity: `text` its name, `fraction` its bar, `rule` the
    /// throughput, `value` its number, or `detail` what it reports today.
    Capacity,
    /// A Going to waste line, with the ⚠ glyph.
    Waste,
    /// The footer's links.
    Footer,
}

impl RowKind {
    pub fn key(self) -> &'static str {
        match self {
            RowKind::Header => "header",
            RowKind::Stale => "stale",
            RowKind::Wake => "wake",
            RowKind::Saving => "saving",
            RowKind::Divider => "divider",
            RowKind::Indicator => "indicator",
            RowKind::Verdict => "verdict",
            RowKind::VerdictNote => "verdict-note",
            RowKind::Heading => "heading",
            RowKind::Remedy => "remedy",
            RowKind::Note => "note",
            RowKind::Gap => "gap",
            RowKind::CapacityKey => "capacity-key",
            RowKind::Capacity => "capacity",
            RowKind::Waste => "waste",
            RowKind::Footer => "footer",
        }
    }
}

/// One line of a plot, as SVG path data in the plot's logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotLine {
    pub commands: String,
    pub role: Role,
    pub weight: LineWeight,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FooterLink {
    pub text: String,
    pub target: PopupTarget,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PopupRow {
    pub kind: RowKind,
    pub text: String,
    pub detail: String,
    pub role: Role,
    pub value: String,
    pub value_role: Role,
    pub fraction: f32,
    pub rule: f32,
    pub strong: bool,
    /// The row stands for a read the server does not serve: the window
    /// draws it in a dashed frame (Fleet-Summary.md § Accessibility).
    pub unavailable: bool,
    pub lines: Vec<PlotLine>,
    pub note: String,
    pub target: Option<PopupTarget>,
    /// The control's accessible name; a plain row's name is its text.
    pub accessible: String,
    pub links: Vec<FooterLink>,
}

impl PopupRow {
    fn new(kind: RowKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            detail: String::new(),
            role: Role::Text,
            value: String::new(),
            value_role: Role::Secondary,
            fraction: 0.0,
            rule: 0.0,
            strong: false,
            unavailable: false,
            lines: Vec::new(),
            note: String::new(),
            target: None,
            accessible: String::new(),
            links: Vec::new(),
        }
    }

    fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }

    /// Marks an indicator whose read is a gap: its note (the gap's words)
    /// is drawn in a dashed frame.
    fn gap_note_if(mut self, gap: bool) -> Self {
        self.unavailable = gap && !self.note.is_empty();
        self
    }
}

/// The popup's rows, top to bottom.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PopupView {
    pub rows: Vec<PopupRow>,
}

impl PopupView {
    /// Every string the popup shows or names, for the money and wording
    /// checks.
    pub fn texts(&self) -> Vec<String> {
        let mut out = Vec::new();
        for row in &self.rows {
            for text in [
                &row.text,
                &row.detail,
                &row.value,
                &row.note,
                &row.accessible,
            ] {
                if !text.is_empty() {
                    out.push(text.clone());
                }
            }
            out.extend(row.links.iter().map(|link| link.text.clone()));
        }
        out
    }

    /// Every control's target, in visual order.
    pub fn targets(&self) -> Vec<PopupTarget> {
        let mut out = Vec::new();
        for row in &self.rows {
            out.extend(row.target.clone());
            out.extend(row.links.iter().map(|link| link.target.clone()));
        }
        out
    }

    pub fn rows_of(&self, kind: RowKind) -> impl Iterator<Item = &PopupRow> {
        self.rows.iter().filter(move |row| row.kind == kind)
    }

    /// The longest capacity name, which the window measures to size the
    /// capacity rows' label column (empty without capacity rows).
    pub fn widest_capacity_label(&self) -> &str {
        self.rows_of(RowKind::Capacity)
            .map(|row| row.text.as_str())
            .max_by_key(|text| text.chars().count())
            .unwrap_or_default()
    }
}

/// The popup for `input`, drawn at `metrics`.
pub fn build_popup_view(input: &PopupInput, metrics: &PopupMetrics) -> PopupView {
    let mut rows = Vec::new();
    let Some(reads) = &input.reads else {
        // Fleet-Popup.md § When the daemon is asleep: with no snapshot at
        // all, the button and the footer.
        if input.daemon == DaemonState::Asleep {
            rows.push(wake_row());
        } else {
            rows.push(PopupRow::new(RowKind::Note, "Reading the fleet…").role(Role::Muted));
        }
        rows.push(PopupRow::new(RowKind::Divider, ""));
        rows.push(footer_row());
        return PopupView { rows };
    };

    let facts = Facts::new(reads);
    header_rows(&mut rows, reads, &facts, input);
    if let Some(saving) = reads.by_model.ready().and_then(derive::subscription_saving) {
        let period = reads.by_model.ready().and_then(saving_period);
        let text = match period {
            Some(period) => format!("Subscriptions saved {} {period}", derive::usd(saving)),
            None => format!("Subscriptions saved {}", derive::usd(saving)),
        };
        rows.push(PopupRow::new(RowKind::Saving, text).role(Role::Success));
    }
    rows.push(PopupRow::new(RowKind::Divider, ""));
    indicator_rows(&mut rows, reads, &facts, metrics);
    rows.push(PopupRow::new(RowKind::Divider, ""));
    verdict_rows(&mut rows, reads);
    rows.push(PopupRow::new(RowKind::Divider, ""));
    capacity_rows(&mut rows, reads, &facts, metrics);
    rows.push(PopupRow::new(RowKind::Divider, ""));
    waste_rows(&mut rows, reads);
    rows.push(PopupRow::new(RowKind::Divider, ""));
    rows.push(footer_row());
    PopupView { rows }
}

/// The saving's period: G10's window (`from` to `to`) in the dialog's words
/// for a span (`SPAN_WORDS`, FleetDialog.tsx), the week as the tray
/// presentation says it (Fleet-Summary.md § Tray presentation: "this
/// week"). `None` when the read carries no window.
fn saving_period(by_model: &super::reads::TokensByModel) -> Option<String> {
    const HOUR_MS: i64 = 3_600_000;
    const DAY_MS: i64 = 24 * HOUR_MS;
    let from = parse_time_ms(by_model.from.as_deref()?).ok()?;
    let to = parse_time_ms(by_model.to.as_deref()?).ok()?;
    let hours = ((to - from) as f64 / HOUR_MS as f64).round() as i64;
    if hours <= 0 {
        return None;
    }
    Some(match hours {
        h if h * HOUR_MS == 7 * DAY_MS => "this week".to_owned(),
        h if h <= 24 => format!("over the last {h} h"),
        h if h % 24 == 0 => format!("over the last {} days", h / 24),
        h => format!("over the last {h} h"),
    })
}

/// The numbers several sections share, derived once.
struct Facts {
    /// Sessions waiting for input: the inbox's distinct sessions.
    waiting: Option<u32>,
    oldest_wait_seconds: Option<f64>,
    response: Option<ResponseStat>,
    /// Machines online and in all (A5, else the CPU read).
    machines: Option<(u32, u32)>,
    cpu_stats: Vec<CpuStat>,
}

impl Facts {
    fn new(reads: &FleetReads) -> Self {
        let at = reads.as_of_ms;
        let (waiting, oldest_wait_seconds) = match reads.inbox.ready() {
            Some(inbox) => {
                let sessions: std::collections::BTreeSet<&str> =
                    inbox.items.iter().map(|i| i.session.id.as_str()).collect();
                let oldest = inbox
                    .items
                    .iter()
                    .filter_map(|i| parse_time_ms(&i.entered_at).ok())
                    .min()
                    .map(|entered| ((at - entered).max(0)) as f64 / 1000.0);
                (Some(sessions.len() as u32), oldest)
            }
            None => (None, None),
        };
        let median = reads.response_times.ready().and_then(|r| r.median_seconds);
        let mut cpu_stats: Vec<CpuStat> = reads
            .cpu_history
            .ready()
            .map(|h| {
                h.steps
                    .iter()
                    .filter_map(|s| {
                        Some(CpuStat {
                            t: parse_time_ms(&s.at).ok()?,
                            online: s.online,
                            total: s.total,
                            mean: s.mean,
                            min: s.min,
                            max: s.max,
                            overloaded: s.overloaded,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(cpu) = reads.cpu.ready() {
            let t = parse_time_ms(&cpu.at).unwrap_or(at);
            cpu_stats.retain(|s| s.t != t);
            cpu_stats.push(derive::cpu_stat(&cpu.executors, t));
            cpu_stats.sort_by_key(|s| s.t);
        }
        let machines = reads.executors.ready().map(|e| (e.available, e.total)).or_else(|| {
            reads
                .cpu
                .ready()
                .map(|c| derive::cpu_stat(&c.executors, at))
                .map(|s| (s.online, s.total))
        });
        Self {
            waiting,
            oldest_wait_seconds,
            response: derive::response_stat(median, oldest_wait_seconds),
            machines,
            cpu_stats,
        }
    }

    fn cpu_now(&self) -> Option<&CpuStat> {
        self.cpu_stats.last()
    }
}

fn wake_row() -> PopupRow {
    let mut row = PopupRow::new(RowKind::Wake, "Wake Agent Harbor");
    row.target = Some(PopupTarget::WakeDaemon);
    row.accessible = "Wake Agent Harbor".to_owned();
    row
}

fn footer_row() -> PopupRow {
    let mut row = PopupRow::new(RowKind::Footer, "");
    row.links = vec![
        FooterLink {
            text: "Open Agent Harbor".to_owned(),
            target: PopupTarget::OpenApp,
        },
        FooterLink {
            text: "Account limits".to_owned(),
            target: PopupTarget::AccountLimits,
        },
        FooterLink {
            text: "Health".to_owned(),
            target: PopupTarget::Health,
        },
    ];
    row
}

/// The header (Fleet-Summary.md § Tray presentation): "12 active · 3
/// waiting · answer 4m", then the tooltip's own words for the burn and the
/// breadth, `degraded` suffix included, so the popup and the icon never
/// disagree.
fn header_rows(rows: &mut Vec<PopupRow>, reads: &FleetReads, facts: &Facts, input: &PopupInput) {
    match reads.frame.ready() {
        Some(frame) => {
            let mut first = vec![format!("{} active", frame.active_agents)];
            if let Some(waiting) = facts.waiting {
                first.push(format!("{waiting} waiting"));
            }
            match &facts.response {
                Some(ResponseStat::Median(text)) => first.push(format!("answer {text}")),
                Some(ResponseStat::Oldest(text)) => first.push(format!("longest wait {text}")),
                None => {}
            }
            rows.push(
                PopupRow::new(RowKind::Header, first.join(" · ")).detail(vitals_line(frame, reads)),
            );
        }
        None => rows.push(
            PopupRow::new(RowKind::Header, "Fleet activity unavailable")
                .detail(derive::gap_need(Gap::Activity)),
        ),
    }

    // Fleet-Popup.md § Data feed: the snapshot's age when it is older than
    // one sample interval; § When the daemon is asleep: always.
    let snapshot_at = reads
        .balance
        .ready()
        .and_then(|b| parse_time_ms(&b.at).ok())
        .unwrap_or(reads.as_of_ms);
    let interval_ms = reads
        .balance
        .ready()
        .map(|b| (b.sample_interval_seconds * 1000.0) as i64)
        .unwrap_or(60_000);
    let age_ms = input.now_ms - snapshot_at;
    if input.daemon == DaemonState::Asleep || age_ms > interval_ms {
        rows.push(
            PopupRow::new(
                RowKind::Stale,
                format!("as of {} ago", derive::fmt_duration(age_ms as f64 / 1000.0)),
            )
            .role(Role::Warning),
        );
    }
    if input.daemon == DaemonState::Asleep {
        rows.push(wake_row());
    }
}

/// The tooltip's words after its "Agent Harbor — " and its count, which the
/// header's first line already gives: "2.8k tok/s · 73% of target · across 6
/// machines" (`format_tooltip`, tray_activity.rs).
fn vitals_line(frame: &super::reads::ActivityFrame, reads: &FleetReads) -> String {
    let activity = frame.to_tray_activity();
    let state = classify_activity(&activity, reads.as_of_ms.max(0) as u64);
    let tooltip = format_tooltip(&activity, state);
    let body = tooltip.strip_prefix("Agent Harbor — ").unwrap_or(&tooltip);
    let count = format!("{} active · ", activity.active_agents);
    body.strip_prefix(&count).unwrap_or(body).to_owned()
}

fn activity_points(
    reads: &FleetReads,
    value: impl Fn(&super::reads::ActivityHistorySample) -> Option<f64>,
    now_value: Option<f64>,
) -> Vec<(i64, Option<f64>)> {
    let mut points: Vec<(i64, Option<f64>)> = reads
        .activity_history
        .ready()
        .map(|h| {
            h.samples
                .iter()
                .filter_map(|s| Some((parse_time_ms(&s.at).ok()?, value(s))))
                .collect()
        })
        .unwrap_or_default();
    if let Some(v) = now_value {
        points.retain(|(t, _)| *t < reads.as_of_ms);
        points.push((reads.as_of_ms, Some(v)));
    }
    points
}

fn covered(points: &[(i64, Option<f64>)]) -> Option<i64> {
    let times: Vec<i64> = points.iter().filter(|p| p.1.is_some()).map(|p| p.0).collect();
    Some(times.iter().max()? - times.iter().min()?)
}

fn max_value(points: &[(i64, Option<f64>)]) -> f64 {
    points.iter().filter_map(|p| p.1).fold(0.0, f64::max)
}

/// An indicator's spoken name in "Show the … details": its title, in the
/// title's own casing but for the common nouns ("sessions", "token burn";
/// "Fleet CPU" stays as written).
fn indicator_name(indicator: Indicator) -> &'static str {
    match indicator {
        Indicator::Sessions => "sessions",
        Indicator::Burn => "token burn",
        Indicator::Cpu => "Fleet CPU",
    }
}

fn indicator_row(
    indicator: Indicator,
    title: &str,
    detail: String,
    role: Role,
    lines: Vec<PlotLine>,
    note: Option<String>,
    spoken: String,
) -> PopupRow {
    let mut row = PopupRow::new(RowKind::Indicator, title).detail(detail).role(role);
    row.note = note.unwrap_or_default();
    row.lines = if row.note.is_empty() {
        lines
    } else {
        Vec::new()
    };
    row.target = Some(PopupTarget::Indicator(indicator));
    row.accessible = format!(
        "{title}, the last hour: {spoken}. Show the {} details",
        indicator_name(indicator)
    );
    row
}

/// The three indicators (Fleet-Summary.md § Tray presentation; the tiles of
/// `IndicatorRow`, FleetDialog.tsx): the numbers above a 24 px plot of the
/// last hour.
fn indicator_rows(
    rows: &mut Vec<PopupRow>,
    reads: &FleetReads,
    facts: &Facts,
    metrics: &PopupMetrics,
) {
    let to = reads.as_of_ms;
    let frame_box = |top: f64| PlotFrame {
        width: metrics.plot_width,
        height: metrics.plot_height,
        dash: metrics.plot_dash,
        tick: metrics.plot_tick,
        from_ms: to - INDICATOR_WINDOW_MS,
        to_ms: to,
        top,
    };
    let frame = reads.frame.ready();
    let stream_down = frame.is_none();

    // Sessions: working and waiting on one scale, 5-minute steps.
    let working = derive::step_series(
        &activity_points(
            reads,
            |s| Some(s.active_agents),
            frame.map(|f| f64::from(f.active_agents)),
        ),
        SESSIONS_STEP_MS,
    );
    let waiting = derive::step_series(
        &activity_points(reads, |s| s.waiting, facts.waiting.map(f64::from)),
        SESSIONS_STEP_MS,
    );
    let raw_working = activity_points(
        reads,
        |s| Some(s.active_agents),
        frame.map(|f| f64::from(f.active_agents)),
    );
    let sessions_box =
        frame_box(max_value(&working).max(max_value(&waiting)).max(1.0) * metrics.plot_headroom);
    let step_gap = 2 * SESSIONS_STEP_MS;
    let mut detail = vec![format!(
        "{} working",
        frame.map_or("–".to_owned(), |f| f.active_agents.to_string())
    )];
    detail.push(format!(
        "{} waiting",
        facts.waiting.map_or("–".to_owned(), |w| w.to_string())
    ));
    match &facts.response {
        Some(ResponseStat::Median(text)) => detail.push(format!("answer {text}")),
        Some(ResponseStat::Oldest(text)) => detail.push(format!("oldest {text}")),
        None => {}
    }
    let sessions_detail = detail.join(" · ");
    rows.push(
        indicator_row(
            Indicator::Sessions,
            "Sessions",
            sessions_detail.clone(),
            Role::Secondary,
            vec![
                PlotLine {
                    commands: plot::step_line(&sessions_box, &working, step_gap),
                    role: Role::Brand,
                    weight: LineWeight::Main,
                },
                PlotLine {
                    commands: plot::dashed_step_line(&sessions_box, &waiting, step_gap),
                    role: Role::WaitingLine,
                    weight: LineWeight::Second,
                },
            ],
            derive::empty_chart(covered(&raw_working), stream_down).map(str::to_owned),
            format!("{sessions_detail}; working sessions and those waiting on you"),
        )
        .gap_note_if(stream_down),
    );

    // Token burn against its target.
    let rate = activity_points(
        reads,
        |s| Some(s.tokens_per_sec),
        frame.map(|f| f.tokens_per_sec),
    );
    let (burn_detail, burn_role, burn_spoken, target) = match frame {
        Some(f) => {
            let activity = f.to_tray_activity();
            let state = classify_activity(&activity, to.max(0) as u64);
            let has_target = f.target_tokens_per_sec > 0.0;
            let position = derive::burn_position(state, has_target);
            let percent =
                has_target.then(|| (f.tokens_per_sec / f.target_tokens_per_sec * 100.0).round());
            let rate_text = format_rate(f.tokens_per_sec);
            let words =
                derive::burn_detail(position, percent, &format_rate(f.target_tokens_per_sec));
            let shown = match percent {
                Some(p)
                    if !matches!(
                        position,
                        derive::BurnPosition::Idle | derive::BurnPosition::Stalled
                    ) =>
                {
                    format!("{rate_text} tok/s · {p}% of target")
                }
                _ => format!("{rate_text} tok/s · {words}"),
            };
            let glyph = derive::burn_glyph(position);
            let detail = if glyph.is_empty() {
                shown
            } else {
                format!("{glyph} {shown}")
            };
            (
                detail,
                Role::from(derive::burn_tone(state)),
                format!("{rate_text} tokens per second, {words}"),
                f.target_tokens_per_sec,
            )
        }
        None => (
            "rate and target not reported".to_owned(),
            Role::Muted,
            "rate and target not reported".to_owned(),
            0.0,
        ),
    };
    let burn_box = frame_box(if target > 0.0 {
        target * metrics.burn_target_headroom
    } else {
        max_value(&rate).max(1.0) * metrics.plot_headroom
    });
    let mut burn_lines = vec![PlotLine {
        commands: plot::monotone(&burn_box, &rate, MAX_GAP_MS),
        role: Role::Brand,
        weight: LineWeight::Main,
    }];
    if target > 0.0 {
        burn_lines.push(PlotLine {
            commands: plot::rule(&burn_box, target, true),
            role: Role::Secondary,
            weight: LineWeight::Thin,
        });
    }
    rows.push(
        indicator_row(
            Indicator::Burn,
            "Token burn",
            burn_detail,
            burn_role,
            burn_lines,
            derive::empty_chart(covered(&rate), stream_down).map(str::to_owned),
            burn_spoken,
        )
        .gap_note_if(stream_down),
    );

    // Fleet CPU: the average, highest and lowest loads against the ideal,
    // the machines' status in the corner.
    let stats = &facts.cpu_stats;
    let cpu_unavailable = reads.cpu.gap().is_some() && reads.cpu_history.gap().is_some();
    let means: Vec<(i64, Option<f64>)> = stats.iter().map(|s| (s.t, s.mean)).collect();
    let highs: Vec<(i64, Option<f64>)> = stats.iter().map(|s| (s.t, s.max)).collect();
    let lows: Vec<(i64, Option<f64>)> = stats.iter().map(|s| (s.t, s.min)).collect();
    let cpu_box = frame_box(derive::cpu_scale(stats.iter().filter_map(|s| s.mean)));
    let (cpu_detail, cpu_role, cpu_spoken) = match facts.cpu_now() {
        Some(CpuStat {
            mean: Some(mean),
            max: Some(max),
            min: Some(min),
            overloaded,
            ..
        }) => (
            format!(
                "{} average · {} highest",
                derive::fmt_load(*mean),
                derive::fmt_load(*max)
            ),
            Role::from(derive::load_tone(*mean)),
            format!(
                "load {} on average, highest {}, lowest {}, against the ideal {}{}",
                derive::fmt_load(*mean),
                derive::fmt_load(*max),
                derive::fmt_load(*min),
                derive::fmt_load(CPU_TARGET),
                if *overloaded > 0 {
                    format!(", {overloaded} overloaded")
                } else {
                    String::new()
                }
            ),
        ),
        _ => (
            "not reported".to_owned(),
            Role::Muted,
            "fleet CPU not reported".to_owned(),
        ),
    };
    let cpu_note = if cpu_unavailable {
        Some(derive::gap_need(Gap::ExecutorCpu).to_owned())
    } else {
        derive::empty_chart(covered(&means), false).map(str::to_owned)
    };
    let mut cpu_row = indicator_row(
        Indicator::Cpu,
        "Fleet CPU",
        cpu_detail,
        cpu_role,
        vec![
            PlotLine {
                commands: plot::rule(&cpu_box, CPU_TARGET, false),
                role: Role::Muted,
                weight: LineWeight::Thin,
            },
            PlotLine {
                commands: plot::dashed_polyline(&cpu_box, &lows, MAX_GAP_MS),
                role: Role::BrandFaint,
                weight: LineWeight::Thin,
            },
            PlotLine {
                commands: plot::polyline(&cpu_box, &highs, MAX_GAP_MS),
                role: Role::BrandFaint,
                weight: LineWeight::Thin,
            },
            PlotLine {
                commands: plot::ticks_above(&cpu_box, &highs),
                role: Role::BrandFaint,
                weight: LineWeight::Thin,
            },
            PlotLine {
                commands: plot::polyline(&cpu_box, &means, MAX_GAP_MS),
                role: Role::Brand,
                weight: LineWeight::Main,
            },
        ],
        cpu_note,
        String::new(),
    )
    .gap_note_if(cpu_unavailable);
    // The machines' corner: their number in green while all are online,
    // else a red count of the offline ones after a dashed circle
    // (Fleet-Summary.md § Fleet CPU over time, The executors' corner).
    let machines_words = match facts.machines {
        Some((online, total)) if online >= total => {
            cpu_row.value = total.to_string();
            cpu_row.value_role = Role::Success;
            format!("{total} machines online")
        }
        Some((online, total)) => {
            cpu_row.value = format!("◌{}", total - online);
            cpu_row.value_role = Role::Error;
            format!(
                "{online} of {total} machines online, {} offline",
                total - online
            )
        }
        None => "machines not reported".to_owned(),
    };
    cpu_row.accessible = format!(
        "Fleet CPU, the last hour: {cpu_spoken}; {machines_words}. Show the {} details",
        indicator_name(Indicator::Cpu)
    );
    rows.push(cpu_row);
}

/// The bottleneck sentence and what would help, in the three states of
/// Fleet-Summary.md § Balance (`Bottleneck`, FleetDialog.tsx), two remedies
/// in the tray; a `release.*` remedy on its own Going to waste line.
fn verdict_rows(rows: &mut Vec<PopupRow>, reads: &FleetReads) {
    let offered: Option<Vec<super::reads::Remedy>> = reads
        .remedies
        .ready()
        .map(|list| list.items.iter().filter(|r| !r.summary.is_empty()).cloned().collect());
    let mut state = NearLimitState::Normal;
    let mut left = Vec::new();
    match reads.balance.ready() {
        Some(snapshot) => match derive::pool_any(snapshot) {
            Some(pool) => {
                let to = reads.as_of_ms + 1;
                let from = to - derive::ACTIVITY_SPAN_MS;
                let (answers, for_you) = reads
                    .operator_history
                    .ready()
                    .map(|h| derive::sum_responses(h, from, to))
                    .unwrap_or((0.0, 0.0));
                let active_seconds = reads
                    .attention
                    .ready()
                    .map(|a| derive::sum_active_seconds(a, from, to))
                    .unwrap_or(0.0);
                let computed = derive::practical_limit(&PracticalLimitInput {
                    operator_binds: derive::binds(&pool.state, Factor::Operator),
                    answers,
                    for_you,
                    active_seconds,
                    span_ms: derive::ACTIVITY_SPAN_MS,
                    remedies: offered.as_deref(),
                });
                let served = snapshot
                    .operator
                    .as_ref()
                    .and_then(|o| o.near_limit.as_deref())
                    .and_then(NearLimitState::from_key);
                let limit = derive::presented_limit(computed, served, offered.as_deref());
                let capped = snapshot.inference.as_ref().is_some_and(|i| i.acquisition == "capped");
                let sentence = derive::bottleneck_sentence(pool, capped);
                if limit.state == NearLimitState::NearPracticalLimit {
                    rows.push(PopupRow::new(RowKind::Verdict, derive::reassurance(&limit)));
                    rows.push(
                        PopupRow::new(
                            RowKind::VerdictNote,
                            format!("{sentence} That is expected at this level of autonomy."),
                        )
                        .role(Role::Secondary),
                    );
                } else {
                    rows.push(PopupRow::new(RowKind::Verdict, sentence));
                }
                state = limit.state;
                left = limit.left;
            }
            None => rows.push(
                PopupRow::new(
                    RowKind::Verdict,
                    "The current bottleneck is not measured: the balance could not be read.",
                )
                .role(Role::Secondary),
            ),
        },
        None => rows.push(
            PopupRow::new(
                RowKind::Verdict,
                format!(
                    "The current bottleneck is not measured: {}",
                    derive::lower_first(derive::gap_need(Gap::Balance))
                ),
            )
            .role(Role::Secondary),
        ),
    }

    let Some(offered) = offered else {
        let mut gap = PopupRow::new(RowKind::Gap, "Remedies: not reported")
            .detail(derive::gap_need(Gap::Remedies));
        gap.unavailable = true;
        rows.push(gap);
        return;
    };
    let items: Vec<super::reads::Remedy> = match state {
        NearLimitState::NearPracticalLimit => Vec::new(),
        NearLimitState::RemediesLeft => left.into_iter().take(TRAY_REMEDY_COUNT).collect(),
        NearLimitState::Normal => offered
            .iter()
            .filter(|r| r.kind != "release")
            .take(TRAY_REMEDY_COUNT)
            .cloned()
            .collect(),
    };
    if state == NearLimitState::NearPracticalLimit {
        rows.push(
            PopupRow::new(RowKind::Note, "✓ Nothing to do: this is a healthy load.")
                .role(Role::Success),
        );
    } else if !items.is_empty() {
        if state == NearLimitState::RemediesLeft {
            rows.push(PopupRow::new(
                RowKind::Heading,
                "What's left before the practical limit",
            ));
        }
        for (index, remedy) in items.iter().enumerate() {
            rows.push(remedy_row(remedy, index == 0));
        }
    }
    // Fleet-Popup.md § Remedies: with no remedy open, the section is absent.
    if let Some(release) = offered.iter().find(|r| r.kind == "release") {
        rows.push(PopupRow::new(RowKind::Heading, "Going to waste"));
        rows.push(remedy_row(release, false));
    }
}

fn remedy_row(remedy: &super::reads::Remedy, first: bool) -> PopupRow {
    let mut row = PopupRow::new(RowKind::Remedy, remedy.summary.clone());
    row.strong = first;
    row.accessible = remedy.summary.clone();
    row.target = Some(PopupTarget::Remedy {
        id: remedy.id.clone(),
        href: remedy.href.clone(),
        runs_inline: remedy.runs_inline,
    });
    row
}

/// Capacity now: the four capacities on one scale with the throughput as a
/// rule, no trends (`Capacities`, FleetDialog.tsx); without the balance,
/// what each reports today (`proxy`).
fn capacity_rows(
    rows: &mut Vec<PopupRow>,
    reads: &FleetReads,
    facts: &Facts,
    metrics: &PopupMetrics,
) {
    rows.push(PopupRow::new(RowKind::Heading, "Capacity now"));
    let pool = reads.balance.ready().and_then(derive::pool_any);
    let proxy_input = ProxyInput {
        waiting: facts.waiting,
        oldest_wait_seconds: facts.oldest_wait_seconds,
        accounts: reads.accounts.ready().map(|a| derive::summarize_accounts(&a.accounts)),
        machines: facts.machines,
        ready_work: reads.balance.ready().map(|b| b.fleet.work.ready),
    };
    if let Some(pool) = pool {
        rows.push(
            PopupRow::new(
                RowKind::CapacityKey,
                format!(
                    "The rule is what runs ({}); a bar past it is spare.",
                    derive::fmt_sessions(pool.throughput)
                ),
            )
            .role(Role::Secondary),
        );
    }
    let scale = pool.map(|p| {
        CAPACITY_ROWS
            .iter()
            .filter_map(|f| derive::supply_of(p, *f))
            .fold(1.0, f64::max)
            * metrics.capacity_headroom
    });
    for factor in CAPACITY_ROWS {
        let name = factor.capacity_name();
        let mut row = PopupRow::new(RowKind::Capacity, name);
        row.target = Some(PopupTarget::Capacity(factor));
        let supply = pool.and_then(|p| derive::supply_of(p, factor));
        let limiting = pool.is_some_and(|p| derive::binds(&p.state, factor));
        let said = match (pool, supply, scale) {
            (Some(p), Some(v), Some(scale)) => {
                row.fraction = (v / scale) as f32;
                row.rule = (p.throughput / scale) as f32;
                row.value = derive::fmt_sessions(v);
                format!("{} sessions", derive::fmt_sessions(v))
            }
            _ => {
                row.detail = derive::proxy(factor, &proxy_input);
                row.detail.clone()
            }
        };
        row.strong = limiting;
        row.role = if limiting {
            Role::Text
        } else {
            Role::Secondary
        };
        // Fleet-Summary.md § Accessibility: "Ready work: 6 sessions, the
        // bottleneck. Show the backlog details".
        row.accessible = format!(
            "{name}: {said}{}. Show the {} details",
            if limiting { ", the bottleneck" } else { "" },
            factor.key()
        );
        rows.push(row);
    }
}

/// Going to waste: the list's first line, a perishable entry before an
/// away-hours one (`firstWaste`, FleetDialog.tsx).
fn waste_rows(rows: &mut Vec<PopupRow>, reads: &FleetReads) {
    rows.push(PopupRow::new(RowKind::Heading, "Going to waste"));
    match reads.balance.ready() {
        Some(snapshot) => match derive::waste_lines(snapshot, reads.as_of_ms).into_iter().next() {
            Some(line) => {
                let mut row = PopupRow::new(RowKind::Waste, line.clone()).role(Role::Waiting);
                row.accessible = format!("Warning: {line}");
                rows.push(row);
            }
            None => rows.push(
                PopupRow::new(RowKind::Note, "Nothing is going to waste.").role(Role::Secondary),
            ),
        },
        None => {
            let mut row = PopupRow::new(
                RowKind::Note,
                format!(
                    "Not measured: {}",
                    derive::lower_first(derive::gap_need(Gap::Balance))
                ),
            )
            .role(Role::Muted);
            row.unavailable = true;
            rows.push(row);
        }
    }
}
