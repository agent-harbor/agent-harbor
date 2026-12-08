// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet summary's derivations, ported from the WebUI so that the tray
//! popup and the WebUI dialog say the same words from the same reads
//! (specs/Fleet-Balance/Fleet-Summary.md, "One algorithm"). Each function
//! names the TypeScript it ports; a change to one is a change to both.
//! Pure functions only: the view model (`view_model.rs`) composes them.

use super::reads::{
    AccountLimits, Attention, BalancePool, BalanceSnapshot, ExecutorCpu, Gap, OperatorHistory,
    PerishableEntry, Remedy, TokensByModel, parse_time_ms,
};
use crate::tray_activity::ActivityState;

/// The four capacities of the balance
/// (`Factor` in `webui/shared/src/lib/fleet-summary/model.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Factor {
    Operator,
    Inference,
    Compute,
    Backlog,
}

/// The capacity rows' order (`CAPACITY_ROWS`,
/// `webui/app/src/components/fleet-pulse/FleetDialog.tsx`).
pub const CAPACITY_ROWS: [Factor; 4] = [
    Factor::Operator,
    Factor::Inference,
    Factor::Compute,
    Factor::Backlog,
];

impl Factor {
    /// The wire name (`operator`, `inference`, `compute`, `backlog`).
    pub fn key(self) -> &'static str {
        match self {
            Factor::Operator => "operator",
            Factor::Inference => "inference",
            Factor::Compute => "compute",
            Factor::Backlog => "backlog",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        CAPACITY_ROWS.into_iter().find(|f| f.key() == key)
    }

    /// The capacity in the operator's words (`CAPACITY_NAME`, model.ts).
    pub fn capacity_name(self) -> &'static str {
        match self {
            Factor::Operator => "You",
            Factor::Inference => "Inference",
            Factor::Compute => "Machines",
            Factor::Backlog => "Ready work",
        }
    }

    /// The capacity as the bottleneck sentence names it
    /// (`BOTTLENECK_PHRASE`, model.ts).
    pub fn bottleneck_phrase(self) -> &'static str {
        match self {
            Factor::Operator => "your answers",
            Factor::Inference => "inference",
            Factor::Compute => "machines",
            Factor::Backlog => "ready work",
        }
    }
}

/// The fleet summary's one duration format: 45s, 4m, 2h, 1h58m, 55h35m
/// (`fmtDuration`, model.ts).
pub fn fmt_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "–".to_owned();
    }
    if seconds < 60.0 {
        return format!("{}s", seconds.round());
    }
    let minutes = (seconds / 60.0).round() as u64;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (h, m) = (minutes / 60, minutes % 60);
    if m > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{h}h")
    }
}

/// A session count: whole numbers, one decimal under 10 (`fmtSessions`,
/// model.ts).
pub fn fmt_sessions(n: f64) -> String {
    if !n.is_finite() {
        return "–".to_owned();
    }
    if n.abs() >= 10.0 || n.fract() == 0.0 {
        return format!("{}", n.round());
    }
    let text = format!("{n:.1}");
    text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
}

/// "12.4k", "830", "1.2M" (`fmtCount`, operator-numbers.ts).
pub fn fmt_count(n: f64) -> String {
    let trim = |text: String| text.strip_suffix(".0").map(str::to_owned).unwrap_or(text);
    if n >= 1_000_000.0 {
        return format!("{}M", trim(format!("{:.1}", n / 1_000_000.0)));
    }
    if n >= 10_000.0 {
        return format!("{}k", (n / 1000.0).round());
    }
    if n >= 1000.0 {
        return format!("{}k", trim(format!("{:.1}", n / 1000.0)));
    }
    format!("{}", n.round())
}

/// Whether `state` names `factor` as binding, alone or joined by `+`
/// (`binds`, model.ts).
pub fn binds(state: &str, factor: Factor) -> bool {
    state.split('+').any(|part| part == factor.key())
}

/// The pool `any`, which every headline reads (`poolAny`, model.ts).
pub fn pool_any(snapshot: &BalanceSnapshot) -> Option<&BalancePool> {
    snapshot.pools.iter().find(|pool| pool.pool == "any")
}

/// A pool's supply of one capacity, `None` when unknown (`supplyOf`,
/// FleetDialog.tsx, and `operatorSupply`, model.ts).
pub fn supply_of(pool: &BalancePool, factor: Factor) -> Option<f64> {
    let value = match factor {
        Factor::Operator => pool.operator?,
        Factor::Inference => pool.inference,
        Factor::Compute => pool.compute,
        Factor::Backlog => pool.backlog?,
    };
    value.is_finite().then_some(value)
}

fn plural(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The balance headline, kept for the unknown state's reasons
/// (`balanceHeadline`, model.ts).
pub fn balance_headline(pool: &BalancePool) -> String {
    let names = |state: &str| state.split('+').collect::<Vec<_>>().join(" and ");
    if pool.throughput == 0.0 && pool.state != "unknown" {
        let named = if pool.state == "balanced" {
            "every capacity".to_owned()
        } else {
            names(&pool.state)
        };
        return format!("Nothing can run: limited by {named}");
    }
    if pool.state == "unknown" {
        let mut parts = Vec::new();
        if pool.operator.is_none() || pool.unknown.operator.unwrap_or(0) > 0 {
            parts.push("operator not measured".to_owned());
        }
        // No source of ready work (decided 2026-11-27): said, not dropped.
        if pool.backlog.is_none() || pool.unknown.backlog.unwrap_or(0) > 0 {
            parts.push("ready work not known".to_owned());
        }
        if pool.unknown.accounts > 0 {
            parts.push(format!(
                "{} not checked",
                plural(pool.unknown.accounts, "account", "accounts")
            ));
        }
        if pool.unknown.executors > 0 {
            parts.push(format!(
                "{} not reporting",
                plural(pool.unknown.executors, "machine", "machines")
            ));
        }
        return if parts.is_empty() {
            "Balance unknown".to_owned()
        } else {
            format!("Balance unknown: {}", parts.join(", "))
        };
    }
    if pool.state == "balanced" {
        return format!("Balanced: {} sessions", fmt_sessions(pool.throughput));
    }
    let next = pool.throughput + pool.deficit_sessions.unwrap_or(0.0);
    format!(
        "Limited by {}: {} of {} sessions",
        names(&pool.state),
        fmt_sessions(pool.throughput),
        fmt_sessions(next)
    )
}

/// The verdict: "The current bottleneck is ready work: 6 sessions can run;
/// 14 could without it." (`bottleneckSentence`, model.ts; Fleet-Summary.md §
/// Balance). While the workspace caps acquisition and inference binds, it
/// ends "Inference is at the workspace's limit."
pub fn bottleneck_sentence(pool: &BalancePool, inference_capped: bool) -> String {
    let phrase = |part: &str| {
        Factor::from_key(part)
            .map(|f| f.bottleneck_phrase().to_owned())
            .unwrap_or_else(|| part.to_owned())
    };
    let names = |state: &str| state.split('+').map(phrase).collect::<Vec<_>>().join(" and ");
    if pool.state == "unknown" {
        let headline = balance_headline(pool);
        let reason = headline
            .strip_prefix("Balance unknown")
            .unwrap_or(&headline)
            .trim_start_matches(':')
            .trim_start();
        return if reason.is_empty() {
            "The current bottleneck is not known.".to_owned()
        } else {
            format!("The current bottleneck is not known: {reason}.")
        };
    }
    if pool.throughput == 0.0 {
        return if pool.state == "balanced" {
            "Nothing can run: every capacity is at zero.".to_owned()
        } else {
            format!(
                "The current bottleneck is {}: nothing can run.",
                names(&pool.state)
            )
        };
    }
    if pool.state == "balanced" {
        return format!(
            "There is no bottleneck: the four capacities are balanced at {} sessions.",
            fmt_sessions(pool.throughput)
        );
    }
    let next = pool.throughput + pool.deficit_sessions.unwrap_or(0.0);
    let them = if pool.state.contains('+') {
        "them"
    } else {
        "it"
    };
    let capped = if inference_capped && binds(&pool.state, Factor::Inference) {
        " Inference is at the workspace's limit."
    } else {
        ""
    };
    format!(
        "The current bottleneck is {}: {} sessions can run; {} could without {them}.{capped}",
        names(&pool.state),
        fmt_sessions(pool.throughput),
        fmt_sessions(next)
    )
}

/// What each gap needs from the server, in the unavailable states' words
/// (`GAP_NEEDS`, model.ts). The inbox and the executor summary have no
/// entry there (every server serves them); their words follow the same form.
pub fn gap_need(gap: Gap) -> &'static str {
    match gap {
        Gap::Activity => "This server does not stream fleet activity yet.",
        Gap::ActivityHistory => {
            "The server does not keep activity from before this page opened yet."
        }
        Gap::Accounts => "The account limits are not available to this browser.",
        Gap::Inbox => "The inbox is not read.",
        Gap::ExecutorSummary => "Machines are not reported.",
        Gap::Balance => "The server does not measure the four capacities yet.",
        Gap::ExecutorCpu => "Machines report their load and free slots, not their CPU use, yet.",
        Gap::ExecutorCpuHistory => "The server does not keep CPU from before this page opened yet.",
        Gap::Remedies => "The server does not suggest remedies.",
        Gap::ResponseTimes => "The server does not record when requests are answered yet.",
        Gap::OperatorHistory => {
            "The server does not record your answer times and who answered yet."
        }
        Gap::Attention => {
            "Your own daemon does not record your active time, input and reading yet."
        }
        Gap::ByModel => "The server does not count tokens per model yet.",
    }
}

/// "The server does …" → "the server does …" (`lowerFirst`, FleetDialog.tsx).
pub fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How far the fleet is from its end state (`NearLimitState`, model.ts;
/// Remedies.md § Near the practical limit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NearLimitState {
    #[default]
    Normal,
    RemediesLeft,
    NearPracticalLimit,
}

impl NearLimitState {
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "normal" => Some(Self::Normal),
            "remedies-left" => Some(Self::RemediesLeft),
            "near-practical-limit" => Some(Self::NearPracticalLimit),
            _ => None,
        }
    }
}

/// "Resolved without you" at or above this share is high autonomy
/// (`NEAR_LIMIT_AUTONOMY`, operator-numbers.ts).
pub const NEAR_LIMIT_AUTONOMY: f64 = 0.8;
/// Fewer answered items say nothing about the share
/// (`NEAR_LIMIT_MIN_ANSWERED`).
pub const NEAR_LIMIT_MIN_ANSWERED: f64 = 20.0;
/// A full load for one person, active hours per week
/// (`HEALTHY_ACTIVE_HOURS_PER_WEEK`).
pub const HEALTHY_ACTIVE_HOURS_PER_WEEK: f64 = 25.0;
/// The operator's activity span the near-limit check reads: the dialog's
/// default, 7 days (`RANGE_MS['7d']`, model.ts).
pub const ACTIVITY_SPAN_MS: i64 = 7 * 86_400_000;
/// The span in words (`SPAN_WORDS['7d']`, FleetDialog.tsx).
pub const ACTIVITY_SPAN_WORDS: &str = "the last 7 days";

/// Whether a remedy keeps the fleet from the practical limit
/// (`keepsFromLimit`, operator-numbers.ts).
pub fn keeps_from_limit(remedy: &Remedy) -> bool {
    if remedy.action == "backlog.unblock" {
        return false;
    }
    let family = remedy.action.split('.').next().unwrap_or_default();
    matches!(family, "inference" | "compute" | "backlog" | "operator")
}

/// The offered remedies that keep the fleet from the limit, the away-hours
/// remedy first, then as ranked (`remediesLeft`, operator-numbers.ts).
pub fn remedies_left(remedies: &[Remedy]) -> Vec<Remedy> {
    let left: Vec<&Remedy> = remedies.iter().filter(|r| keeps_from_limit(r)).collect();
    let away = |r: &&Remedy| r.action == "operator.away_work";
    left.iter()
        .filter(|r| away(r))
        .chain(left.iter().filter(|r| !away(r)))
        .map(|r| (*r).clone())
        .collect()
}

/// The near-limit check's input (`practicalLimit`'s, operator-numbers.ts).
#[derive(Debug, Clone, PartialEq)]
pub struct PracticalLimitInput<'a> {
    pub operator_binds: bool,
    pub answers: f64,
    pub for_you: f64,
    pub active_seconds: f64,
    pub span_ms: i64,
    /// The offered remedies; `None` while not read.
    pub remedies: Option<&'a [Remedy]>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PracticalLimit {
    pub state: NearLimitState,
    /// Resolved without you, 0..1; `None` under the minimum of answers.
    pub share: Option<f64>,
    pub active_hours: f64,
    pub healthy_hours: f64,
    /// The remedies "What's left before the practical limit" lists.
    pub left: Vec<Remedy>,
}

/// How far the fleet is from its end state (`practicalLimit`,
/// operator-numbers.ts; Remedies.md § Near the practical limit).
pub fn practical_limit(input: &PracticalLimitInput<'_>) -> PracticalLimit {
    let answered = input.answers + input.for_you;
    let share = (answered >= NEAR_LIMIT_MIN_ANSWERED).then(|| input.for_you / answered);
    let active_hours = input.active_seconds / 3600.0;
    let healthy_hours = HEALTHY_ACTIVE_HOURS_PER_WEEK * input.span_ms as f64 / (7.0 * 86_400_000.0);
    let loaded = input.operator_binds
        && share.is_some_and(|s| s >= NEAR_LIMIT_AUTONOMY)
        && active_hours >= healthy_hours;
    let left = remedies_left(input.remedies.unwrap_or_default());
    let state = if !loaded {
        NearLimitState::Normal
    } else if input.remedies.is_none() || !left.is_empty() {
        NearLimitState::RemediesLeft
    } else {
        NearLimitState::NearPracticalLimit
    };
    PracticalLimit {
        state,
        share,
        active_hours,
        healthy_hours,
        left: if state == NearLimitState::RemediesLeft {
            left
        } else {
            Vec::new()
        },
    }
}

/// G7 summed over the steps starting in `[from, to)`: the operator's answers
/// and those given for them (`sumResponses`, operator-numbers.ts).
pub fn sum_responses(history: &OperatorHistory, from: i64, to: i64) -> (f64, f64) {
    let mut answers = 0.0;
    let mut for_you = 0.0;
    for step in &history.steps {
        let Ok(t) = parse_time_ms(&step.at) else {
            continue;
        };
        if t < from || t >= to {
            continue;
        }
        answers += step.by_responder.operator;
        for_you += step.by_responder.manager + step.by_responder.auto_answer;
    }
    (answers, for_you)
}

/// G8's active seconds over the steps starting in `[from, to)`
/// (`sumAttention`'s `activeSeconds`, operator-numbers.ts).
pub fn sum_active_seconds(attention: &Attention, from: i64, to: i64) -> f64 {
    attention
        .steps
        .iter()
        .filter(|step| parse_time_ms(&step.at).is_ok_and(|t| t >= from && t < to))
        .flat_map(|step| &step.surfaces)
        .map(|surface| surface.active_seconds)
        .sum()
}

/// The near-limit state the popup presents: the snapshot's
/// `operator.near_limit` when served, else computed; the remedies left are
/// the offered ones either way (`limit` in
/// `webui/app/src/components/fleet-pulse/fleet-pulse-vm.ts`).
pub fn presented_limit(
    computed: PracticalLimit,
    served: Option<NearLimitState>,
    offered: Option<&[Remedy]>,
) -> PracticalLimit {
    match served {
        Some(state) if state != computed.state => PracticalLimit {
            left: match (state, offered) {
                (NearLimitState::RemediesLeft, Some(offered)) => remedies_left(offered),
                _ => Vec::new(),
            },
            state,
            ..computed
        },
        _ => computed,
    }
}

/// The reassuring sentence at `near-practical-limit` (`reassurance` in
/// `Bottleneck`, FleetDialog.tsx; Remedies.md § Near the practical limit).
pub fn reassurance(limit: &PracticalLimit) -> String {
    format!(
        "The fleet is running close to what's practically possible: the manager already resolves {}% of blocked sessions on its own, and you've been active {} over {ACTIVITY_SPAN_WORDS}.",
        (limit.share.unwrap_or(0.0) * 100.0).round(),
        fmt_duration(limit.active_hours * 3600.0)
    )
}

/// Session-hours: one decimal under 10, else compact (`hoursFmt`,
/// FleetDialog.tsx).
pub fn fmt_hours(h: f64) -> String {
    if h < 10.0 {
        let text = format!("{h:.1}");
        text.strip_suffix(".0").map(str::to_owned).unwrap_or(text)
    } else {
        fmt_count(h.round())
    }
}

/// A per-night figure: whole under 10, else to the nearest 5
/// (`aboutSessionHours`, away-capacity.ts).
pub fn about_session_hours(n: f64) -> String {
    let rounded = if n < 10.0 {
        n.round().max(1.0)
    } else {
        (n / 5.0).round() * 5.0
    };
    format!("about {}", fmt_count(rounded))
}

/// What goes to waste, in words, in order: quota resetting unused within
/// 24 h and rented compute idle over an hour, then the machine capacity and
/// the inference quota unused while the operator is away, per night
/// (`wasteLines`, FleetDialog.tsx).
pub fn waste_lines(snapshot: &BalanceSnapshot, now_ms: i64) -> Vec<String> {
    let mut out = Vec::new();
    for entry in &snapshot.perishable {
        match entry {
            PerishableEntry::QuotaResettingUnused {
                account,
                session_hours,
                resets_at,
            } => {
                let Ok(resets) = parse_time_ms(resets_at) else {
                    continue;
                };
                let hours = (resets - now_ms) as f64 / 3_600_000.0;
                if (0.0..=24.0).contains(&hours) {
                    out.push(format!(
                        "{account}'s quota resets in {}, {} session-hours unused",
                        fmt_duration(hours.round().max(1.0) * 3600.0),
                        fmt_hours(*session_hours)
                    ));
                }
            }
            PerishableEntry::RentedComputeIdling {
                executor,
                idle_hours,
            } => {
                if *idle_hours > 1.0 {
                    out.push(format!(
                        "{executor} (rented) idle {}",
                        fmt_duration(idle_hours * 3600.0)
                    ));
                }
            }
        }
    }
    if let Some(away) = &snapshot.away_waste {
        let night = |n: f64| format!("{} session-hours a night", about_session_hours(n));
        if let Some(compute) = away.compute {
            out.push(format!(
                "Machine capacity unused while you're away, {}",
                night(compute)
            ));
        }
        if let Some(inference) = away.inference {
            out.push(format!(
                "Inference quota unused while you're away, {}",
                night(inference)
            ));
        }
    }
    out
}

/// The CPU ideal (`CPU_TARGET`, cpu-profile.ts).
pub const CPU_TARGET: f64 = 0.75;
const OVERLOAD_PSI: f64 = 0.25;
const OVERLOAD_LOAD_PER_CORE: f64 = 1.5;
const OVERLOAD_STEAL: f64 = 0.1;
/// The plot's top in ideal lengths (`MAX_LENGTH`, cpu-profile.ts).
pub const CPU_MAX_LENGTH: f64 = 1.5;

/// One executor's load (util + pressure) and whether it is overloaded
/// (`cpuDemand`, cpu-profile.ts).
pub fn cpu_demand(e: &ExecutorCpu) -> (f64, bool) {
    let clamp01 = |v: f64| v.clamp(0.0, 1.0);
    let util = clamp01(e.cpu_util);
    let mut pressure = 0.0;
    if let Some(psi) = e.psi_cpu_some {
        pressure = clamp01(psi);
    } else if let Some(load1) = e.load1.filter(|_| e.cores > 0.0) {
        pressure = clamp01(load1 / e.cores - 1.0);
    }
    if let Some(steal) = e.steal.filter(|steal| *steal > pressure) {
        pressure = clamp01(steal);
    }
    let overloaded = match e.psi_cpu_some {
        Some(psi) => psi > OVERLOAD_PSI,
        None => e.load1.is_some_and(|l| e.cores > 0.0 && l > OVERLOAD_LOAD_PER_CORE * e.cores),
    } || e.steal.is_some_and(|s| s > OVERLOAD_STEAL);
    (util + pressure, overloaded)
}

/// One sample of the fleet's CPU (`CpuStat`, cpu-series.ts).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CpuStat {
    pub t: i64,
    pub online: u32,
    pub total: u32,
    pub mean: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub overloaded: u32,
}

/// The fleet's CPU at `t` from each executor's latest sample (`cpuStat`,
/// cpu-series.ts).
pub fn cpu_stat(executors: &[ExecutorCpu], t: i64) -> CpuStat {
    let mut stat = CpuStat {
        t,
        online: 0,
        total: executors.len() as u32,
        mean: None,
        min: None,
        max: None,
        overloaded: 0,
    };
    let mut sum = 0.0;
    for e in executors.iter().filter(|e| e.online) {
        let (demand, overloaded) = cpu_demand(e);
        stat.online += 1;
        sum += demand;
        stat.min = Some(stat.min.map_or(demand, |m: f64| m.min(demand)));
        stat.max = Some(stat.max.map_or(demand, |m: f64| m.max(demand)));
        stat.overloaded += u32::from(overloaded);
    }
    if stat.online > 0 {
        stat.mean = Some(sum / f64::from(stat.online));
    }
    stat
}

/// "62%" (`fmtLoad`, cpu-series.ts).
pub fn fmt_load(load: f64) -> String {
    format!("{}%", (load * 100.0).round())
}

/// The CPU plot's top: the hour's highest average (or the ideal) with a
/// quarter's headroom, never below 1.5 ideals (`cpuScale` in `IndicatorRow`,
/// FleetDialog.tsx).
pub fn cpu_scale(means: impl IntoIterator<Item = f64>) -> f64 {
    let highest = means.into_iter().fold(CPU_TARGET, f64::max);
    (CPU_TARGET * CPU_MAX_LENGTH).max(((highest * 1.25) / 0.25).ceil() * 0.25)
}

/// A semantic tone: what colour role a value takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Neutral,
    Error,
    Warning,
    Success,
    Active,
}

/// A load's tone: error when overloaded, warning above the ideal
/// (`loadTone`, FleetDialog.tsx).
pub fn load_tone(load: f64) -> Tone {
    if load > 1.0 {
        Tone::Error
    } else if load > CPU_TARGET {
        Tone::Warning
    } else {
        Tone::Neutral
    }
}

/// Where the rate sits against the target (`BurnPosition`, burn-grade.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BurnPosition {
    #[default]
    Idle,
    Stalled,
    Below,
    On,
    Above,
    Untargeted,
}

/// The grade's position (`burnPosition`, burn-grade.ts), from the tray's own
/// classifier, so the popup and the icon never disagree.
pub fn burn_position(state: ActivityState, has_target: bool) -> BurnPosition {
    match state {
        ActivityState::IdleFresh | ActivityState::IdleSettling | ActivityState::IdleCalm => {
            BurnPosition::Idle
        }
        ActivityState::Stalled => BurnPosition::Stalled,
        ActivityState::Low | ActivityState::BelowTarget => BurnPosition::Below,
        ActivityState::NearTarget if has_target => BurnPosition::On,
        ActivityState::NearTarget => BurnPosition::Untargeted,
        ActivityState::AboveTarget => BurnPosition::Above,
    }
}

/// The grade's tone (`burnTone`, burn-grade.ts).
pub fn burn_tone(state: ActivityState) -> Tone {
    match state {
        ActivityState::IdleCalm => Tone::Neutral,
        ActivityState::IdleFresh | ActivityState::Stalled => Tone::Error,
        ActivityState::IdleSettling | ActivityState::Low | ActivityState::BelowTarget => {
            Tone::Warning
        }
        ActivityState::NearTarget => Tone::Success,
        ActivityState::AboveTarget => Tone::Active,
    }
}

/// The position's glyph (`burnGlyph`, FleetPulseStrip.tsx).
pub fn burn_glyph(position: BurnPosition) -> &'static str {
    match position {
        BurnPosition::Above => "▲",
        BurnPosition::Below => "▼",
        BurnPosition::On => "●",
        BurnPosition::Stalled => "!",
        BurnPosition::Idle => "○",
        BurnPosition::Untargeted => "",
    }
}

/// The burn in words when no percentage applies (`burn`'s `detail`,
/// fleet-pulse-vm.ts).
pub fn burn_detail(position: BurnPosition, percent: Option<f64>, target_text: &str) -> String {
    match (position, percent) {
        (BurnPosition::Idle, _) => "idle: no active sessions".to_owned(),
        (BurnPosition::Stalled, _) => "stalled: sessions active, no tokens".to_owned(),
        (_, None) => "no target set".to_owned(),
        (BurnPosition::Above, Some(p)) => format!("above target: {p}% of {target_text}"),
        (BurnPosition::Below, Some(p)) => format!("below target: {p}% of {target_text}"),
        (_, Some(p)) => format!("on target: {p}% of {target_text}"),
    }
}

/// The accounts' availability counts (`summarizeAccounts`, accounts.ts).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccountsSummary {
    pub total: u32,
    pub usable: u32,
    pub at_limit: u32,
    pub soonest_available_at: Option<i64>,
    pub needs_sign_in: u32,
    pub unknown: u32,
}

pub fn summarize_accounts(accounts: &[AccountLimits]) -> AccountsSummary {
    let mut out = AccountsSummary {
        total: accounts.len() as u32,
        ..AccountsSummary::default()
    };
    for account in accounts {
        let av = &account.availability;
        if av.state == "now" {
            out.usable += 1;
        } else if av.state == "at" {
            out.at_limit += 1;
            if let Some(at) = av.available_at_ms.map(|ms| ms as i64) {
                out.soonest_available_at = Some(out.soonest_available_at.map_or(at, |s| s.min(at)));
            }
        } else if matches!(av.reason.as_deref(), Some("signed_out" | "invalid")) {
            out.needs_sign_in += 1;
        } else {
            out.unknown += 1;
        }
    }
    out
}

/// What each capacity reports today where its supply is not measured
/// (`proxy`, FleetDialog.tsx).
pub struct ProxyInput {
    pub waiting: Option<u32>,
    pub oldest_wait_seconds: Option<f64>,
    pub accounts: Option<AccountsSummary>,
    pub machines: Option<(u32, u32)>,
    /// `None` without the balance read; `Some(None)` when the balance says
    /// the ready work is not known (`fleet.work.ready` is `null`).
    pub ready_work: Option<Option<f64>>,
}

pub fn proxy(factor: Factor, input: &ProxyInput) -> String {
    match factor {
        Factor::Operator => match input.waiting {
            None => "the inbox is not read".to_owned(),
            Some(0) => "nothing waiting on you".to_owned(),
            Some(w) => format!(
                "{w} waiting, the longest {}",
                fmt_duration(input.oldest_wait_seconds.unwrap_or(0.0))
            ),
        },
        Factor::Inference => match input.accounts {
            Some(a) => {
                let mut text = format!("{} of {} accounts usable", a.usable, a.total);
                if a.at_limit > 0 {
                    text.push_str(&format!(", {} at a limit", a.at_limit));
                }
                if a.needs_sign_in > 0 {
                    text.push_str(&format!(", {} signed out", a.needs_sign_in));
                }
                text
            }
            None => "accounts not read".to_owned(),
        },
        Factor::Compute => match input.machines {
            Some((online, total)) => format!("{online} of {total} machines up"),
            None => "machines not reported".to_owned(),
        },
        Factor::Backlog => match input.ready_work {
            Some(Some(ready)) => format!("{} ready to start", fmt_sessions(ready)),
            Some(None) => "ready work not known".to_owned(),
            None => "ready work not reported".to_owned(),
        },
    }
}

/// Dollars as the dialog prints them: "$15.7k", "$184", "$9.50" (`usd`,
/// FleetDialog.tsx).
pub fn usd(v: f64) -> String {
    if v >= 1000.0 {
        let text = format!("{:.1}", v / 1000.0);
        format!("${}k", text.strip_suffix(".0").unwrap_or(&text))
    } else if v >= 100.0 {
        format!("${v:.0}")
    } else {
        format!("${v:.2}")
    }
}

/// What the subscriptions saved against API rates over G10's window: the
/// API-rate equivalent of the subscription-billed models less the
/// subscriptions' prorated cost, never below zero; `None` without a recorded
/// price (`BurnDetail`, FleetDialog.tsx; Fleet-Summary.md § Money).
pub fn subscription_saving(by_model: &TokensByModel) -> Option<f64> {
    let cost = by_model.subscription_cost_usd?;
    let equivalent: f64 = by_model
        .models
        .iter()
        .filter(|m| m.billing == "subscription")
        .filter_map(|m| m.api_rate_equivalent_usd)
        .sum();
    Some((equivalent - cost).max(0.0))
}

/// A series point: a time and a value, `None` for a gap
/// (`SeriesPoint`, webui/shared/src/lib/charts/series-geometry.ts).
pub type SeriesPoint = (i64, Option<f64>);

/// Buckets a series into `step_ms` steps of their rounded mean, the last
/// step holding to the latest sample (`stepSeries`, indicators.ts).
pub fn step_series(points: &[SeriesPoint], step_ms: i64) -> Vec<SeriesPoint> {
    let mut out: Vec<SeriesPoint> = Vec::new();
    let mut key: Option<i64> = None;
    let (mut sum, mut n) = (0.0, 0u32);
    let flush = |out: &mut Vec<SeriesPoint>, key: Option<i64>, sum: f64, n: u32| {
        if let (Some(k), true) = (key, n > 0) {
            out.push((k, Some((sum / f64::from(n)).round())));
        }
    };
    for &(t, v) in points {
        let Some(v) = v else {
            flush(&mut out, key, sum, n);
            (sum, n, key) = (0.0, 0, None);
            out.push((t, None));
            continue;
        };
        let k = t.div_euclid(step_ms) * step_ms;
        if Some(k) != key {
            flush(&mut out, key, sum, n);
            (sum, n, key) = (0.0, 0, Some(k));
        }
        sum += v;
        n += 1;
    }
    flush(&mut out, key, sum, n);
    if let (Some(&(last_t, _)), Some(&(step_t, Some(v)))) = (points.last(), out.last()) {
        if last_t > step_t {
            out.push((last_t, Some(v)));
        }
    }
    out
}

/// The operator response latency the glance prints: the median answer time
/// over 24 h (G6), else the longest wait now (`responseStat`,
/// fleet-pulse-vm.ts).
#[derive(Debug, Clone, PartialEq)]
pub enum ResponseStat {
    Median(String),
    Oldest(String),
}

pub fn response_stat(
    median_seconds: Option<f64>,
    oldest_wait_seconds: Option<f64>,
) -> Option<ResponseStat> {
    if let Some(median) = median_seconds {
        return Some(ResponseStat::Median(fmt_duration(median)));
    }
    oldest_wait_seconds.map(|oldest| ResponseStat::Oldest(fmt_duration(oldest)))
}

/// An empty plot's words: unavailable, or too little covered to draw
/// (`emptyChart`, FleetDialog.tsx; "this page" is the popup here).
pub fn empty_chart(covered_ms: Option<i64>, unavailable: bool) -> Option<&'static str> {
    if unavailable {
        return Some("not reported");
    }
    match covered_ms {
        Some(covered) if covered >= 120_000 => None,
        _ => Some("collecting since this popup opened"),
    }
}
