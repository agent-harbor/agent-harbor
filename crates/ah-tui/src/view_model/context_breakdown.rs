// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The context occupancy and its breakdown, as the session viewer shows them
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3, § Context breakdown).
//!
//! One view model feeds every place the figure appears: the status row's
//! `N% ctx`, the native views' breakdown popup and the Agent Activity view's
//! `F2` context sidebar, so they never disagree. It is built from the
//! session's usage ledger (`specs/LLM-Request-Capture.md` LRC-AREQ1) by
//! [`ah_llm_cost::occupancy`]: the occupancy is the last main request
//! (LRC-AREQ3), the compactions are listed with the occupancy before and
//! after each.
//!
//! The rest of the breakdown (the share of each prompt part, the cache
//! lifetime and expiry, the cost if the cache went cold) is computed by the
//! proxy that holds the request's plaintext (LRC-AREQ4) and does not reach
//! the viewer yet; the breakdown says so instead of showing a figure.
//!
//! The same usage source ([`SessionUsage`]) carries the session cost
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ6, SVSB-AREQ10): the cost
//! ledger of [`ah_llm_cost::session_cost`], the status row's cost and
//! spending-rate segments ([`CostSegment`]) and what the cost popup reads
//! (`view_model/cost_popup.rs`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_llm_cost::PriceTable;
use ah_llm_cost::occupancy::{
    CompactionOccupancy, ContextOccupancy, WindowBasis, compactions, context_occupancy,
    measurable_main,
};
use ah_llm_cost::session_cost::{CostChoice, LineagePrior, SessionCost};
use ah_llm_usage::UsageLedger;

/// The built-in price table, whose `context_window` column gives each
/// model's window; parsed once. Should the shipped table fail to parse (its
/// own tests forbid that), an empty table stands in and every model is
/// measured against the default window, as for an unknown model.
pub(crate) fn price_table() -> &'static PriceTable {
    static TABLE: OnceLock<PriceTable> = OnceLock::new();
    TABLE.get_or_init(|| {
        PriceTable::builtin().unwrap_or_else(|_| PriceTable {
            schema_version: ah_llm_cost::prices::PRICE_TABLE_SCHEMA_VERSION,
            version: String::new(),
            currency: String::new(),
            unit: String::new(),
            providers: Vec::new(),
        })
    })
}

/// A view's usage source (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3,
/// SVSB-AREQ6): the session's usage ledger, whether a source is attached,
/// and what the viewer builds from the ledger, the context breakdown and the
/// session cost. The one place a viewer counts a usage record: the Agent
/// Activity model (and through it every switchable view) and the standalone
/// `.ahr` replay viewer both feed records through [`Self::ingest_event`].
///
/// Reading a recording feeds its records one by one, so ingesting a record
/// costs O(1) beyond the ledger's own bookkeeping: `N% ctx` is kept
/// incrementally (the last main request by completion time, LRC-AREQ3),
/// and the breakdown and the cost ledger, which need every record, are
/// rebuilt lazily, at most once between two changes, when a frame first
/// reads them. Reading n records then costs O(n) plus one rebuild per frame
/// drawn, never one per record.
#[derive(Debug, Default)]
pub struct SessionUsage {
    ledger: UsageLedger,
    attached: bool,
    /// When the source was attached before any record arrived (the live
    /// recorder's), Unix ms: the session's start for the spending rate.
    attached_at_ms: Option<u64>,
    /// The last measurable main request (LRC-AREQ3): its completion time and
    /// index in the ledger, and its occupancy.
    last_main: Option<((u64, usize), ContextOccupancy)>,
    breakdown: OnceLock<ContextBreakdownViewModel>,
    cost: OnceLock<SessionCost>,
    /// How many times the breakdown and the cost ledger were built.
    builds: BuildCounts,
    view: CostView,
    /// The agent's own session id, from its last session report.
    native_session_id: Option<String>,
    /// Every native session id the agent reported.
    native_session_ids: std::collections::BTreeSet<String>,
    /// Whether the agent's launch resumed a conversation (its reports say).
    launch_resumed: bool,
}

/// How many times [`SessionUsage`] built its breakdown and its cost ledger,
/// for the tests that guard the lazy rebuild.
#[derive(Debug, Default)]
struct BuildCounts {
    breakdown: AtomicUsize,
    cost: AtomicUsize,
}

impl Clone for BuildCounts {
    fn clone(&self) -> Self {
        Self {
            breakdown: AtomicUsize::new(self.breakdown.load(Ordering::Relaxed)),
            cost: AtomicUsize::new(self.cost.load(Ordering::Relaxed)),
        }
    }
}

impl Clone for SessionUsage {
    fn clone(&self) -> Self {
        Self {
            ledger: self.ledger.clone(),
            attached: self.attached,
            attached_at_ms: self.attached_at_ms,
            last_main: self.last_main.clone(),
            breakdown: self.breakdown.clone(),
            cost: self.cost.clone(),
            builds: self.builds.clone(),
            view: self.view.clone(),
            native_session_id: self.native_session_id.clone(),
            native_session_ids: self.native_session_ids.clone(),
            launch_resumed: self.launch_resumed,
        }
    }
}

/// What a view shows of the session cost beyond the ledger: which figure,
/// over which rate window, and what comes from elsewhere (the lineage of a
/// resumed conversation, the agent's own total).
#[derive(Debug, Clone)]
pub struct CostView {
    /// Which figure the row shows (`tui.status-bar.cost`).
    pub choice: CostChoice,
    /// The spending rate's window, minutes (`tui.status-bar.cost-rate-window`).
    pub rate_window_minutes: u64,
    /// A fixed "now" in Unix ms for renders that must not depend on the
    /// wall clock (tests); `None` reads the system clock.
    pub pinned_now_ms: Option<u64>,
    /// The agent's own total (Claude Code's `total_cost_usd`), a
    /// cross-check, when known.
    pub agent_reported_usd: Option<f64>,
    /// The earlier sessions a resumed conversation continues, when known.
    pub lineage: Option<LineagePrior>,
}

impl Default for CostView {
    fn default() -> Self {
        Self {
            choice: CostChoice::default(),
            rate_window_minutes: ah_llm_cost::session_cost::MAX_RATE_WINDOW_MINUTES,
            pinned_now_ms: None,
            agent_reported_usd: None,
            lineage: None,
        }
    }
}

/// The wall clock in Unix ms.
fn system_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

impl SessionUsage {
    /// Declare that a usage feed serves this view, before any record
    /// arrived (the live recorder's): `N% ctx` reads 0% and the cost $0.00
    /// until the first request completes.
    pub fn attach(&mut self) {
        if !self.attached {
            self.attached_at_ms = Some(self.now_ms());
        }
        self.attached = true;
    }

    /// Whether a usage source is attached (a record arrived, or
    /// [`Self::attach`]).
    pub fn attached(&self) -> bool {
        self.attached
    }

    /// Count `record` once (LRC-AREQ1). Returns whether anything a view
    /// shows changed: a new or better record, or the source being attached
    /// by it.
    pub fn ingest(&mut self, record: &ah_domain_types::LlmUsageRecord) -> bool {
        let attached = !std::mem::replace(&mut self.attached, true);
        let record = ah_llm_usage::UsageRecord::from(record);
        let request_id = record.request_id.clone();
        let changed = self.ledger.ingest(record).changed();
        if changed {
            self.breakdown = OnceLock::new();
            self.cost = OnceLock::new();
            let index = if request_id.is_empty() {
                self.ledger.len().checked_sub(1)
            } else {
                self.ledger.index_of(&request_id)
            };
            if let Some(index) = index {
                self.track_last_main(index);
            }
        }
        changed || attached
    }

    /// Keep [`Self::last_main`] current after the record at `index` was
    /// added or replaced: a later measurable main request takes over; a
    /// replacement of the current one that no longer qualifies, or moved
    /// earlier, makes the ledger be scanned again (a rare case: a
    /// transcript's record replaced by the proxy's).
    fn track_last_main(&mut self, index: usize) {
        let table = price_table();
        let record = &self.ledger.records()[index];
        let key = (record.completed_at_ms, index);
        let current = self.last_main.as_ref().map(|(key, _)| *key);
        if measurable_main(record) && current.is_none_or(|current| key >= current) {
            self.last_main = Some((key, ContextOccupancy::of(record, table)));
        } else if current.is_some_and(|(_, current)| current == index) {
            self.last_main = self
                .ledger
                .records()
                .iter()
                .enumerate()
                .filter(|(_, record)| measurable_main(record))
                .max_by_key(|(index, record)| (record.completed_at_ms, *index))
                .map(|(index, record)| {
                    (
                        (record.completed_at_ms, index),
                        ContextOccupancy::of(record, table),
                    )
                });
        }
    }

    /// [`Self::ingest`] for a session event: `None` when `event` is not a
    /// usage record.
    pub fn ingest_event(&mut self, event: &ah_core::SessionEvent) -> Option<bool> {
        match event {
            ah_core::SessionEvent::LlmUsage { record, .. } => Some(self.ingest(record)),
            ah_core::SessionEvent::AgentSessionReport { report, .. } => {
                Some(self.ingest_agent_report(report))
            }
            ah_core::SessionEvent::CostLineage { lineage, .. } => {
                self.set_lineage(Some(LineagePrior {
                    totals: ah_llm_cost::session_cost::CostPair {
                        api_equivalent: lineage.api_equivalent_usd,
                        real: lineage.real_usd,
                        without_real: lineage.without_real as usize,
                        requests: lineage.requests as usize,
                    },
                    sessions: lineage.sessions as usize,
                    partial: lineage.partial,
                }));
                Some(true)
            }
            _ => None,
        }
    }

    /// Take the agent's report of its own session: its running total
    /// becomes the cost popup's cross-check (never a figure the ledger
    /// counts), and its native session id is remembered, the key the
    /// lineage of a resumed conversation is found by. Returns whether
    /// anything a view shows changed.
    pub fn ingest_agent_report(&mut self, report: &ah_domain_types::AgentSessionReport) -> bool {
        let native = Some(report.native_session_id.clone()).filter(|id| !id.is_empty());
        let mut changed = false;
        self.launch_resumed |= report.resumed;
        if let Some(native) = native {
            if self.native_session_id.as_ref() != Some(&native) {
                self.native_session_id = Some(native.clone());
                changed = true;
            }
            self.native_session_ids.insert(native);
        }
        if report.total_cost_usd.is_some() && report.total_cost_usd != self.view.agent_reported_usd
        {
            self.view.agent_reported_usd = report.total_cost_usd;
            changed = true;
        }
        changed
    }

    /// The agent's own session id, as it last reported it; `None` before a
    /// report.
    pub fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    /// What the lineage of this session is searched by: every native session
    /// id its agent reported (a `/clear` starts a new one) and whether the
    /// launch resumed a conversation. `None` before the agent reported its
    /// session.
    pub fn lineage_query(&self) -> Option<(std::collections::BTreeSet<String>, bool)> {
        (!self.native_session_ids.is_empty())
            .then(|| (self.native_session_ids.clone(), self.launch_resumed))
    }

    /// The records, each provider request once.
    pub fn ledger(&self) -> &UsageLedger {
        &self.ledger
    }

    /// The occupancy and breakdown built from [`Self::ledger`], built when
    /// first read after a change.
    pub fn breakdown(&self) -> &ContextBreakdownViewModel {
        self.breakdown.get_or_init(|| {
            self.builds.breakdown.fetch_add(1, Ordering::Relaxed);
            ContextBreakdownViewModel::from_ledger(&self.ledger)
        })
    }

    /// The `N` of `N% ctx`: the last main request over its window, 0 before
    /// one completed (kept incrementally).
    pub fn percent(&self) -> u8 {
        self.last_main.as_ref().map_or(0, |(_, occupancy)| occupancy.percent)
    }

    /// The `N` of `N% ctx` while a source is attached; `None` hides the
    /// segment.
    pub fn context_percent(&self) -> Option<u8> {
        self.attached.then(|| self.percent())
    }

    /// How many times the breakdown and the cost ledger were built, for the
    /// tests that guard the lazy rebuild.
    pub fn build_counts(&self) -> (usize, usize) {
        (
            self.builds.breakdown.load(Ordering::Relaxed),
            self.builds.cost.load(Ordering::Relaxed),
        )
    }

    // ── The session cost (SVSB-AREQ6, SVSB-AREQ10) ─────────────────────

    /// What the view shows of the cost beyond the ledger.
    pub fn cost_view(&self) -> &CostView {
        &self.view
    }

    /// Choose the figure the row shows.
    pub fn set_cost_choice(&mut self, choice: CostChoice) {
        self.view.choice = choice;
    }

    /// Set the spending rate's window, minutes (clamped to 1..=5 when read).
    pub fn set_cost_rate_window(&mut self, minutes: u64) {
        self.view.rate_window_minutes = minutes;
    }

    /// Read "now" from `now_ms` instead of the wall clock (deterministic
    /// renders), or from the wall clock again with `None`.
    pub fn pin_now_ms(&mut self, now_ms: Option<u64>) {
        self.view.pinned_now_ms = now_ms;
    }

    /// Set the agent's own total (the cross-check), when known.
    pub fn set_agent_reported_usd(&mut self, usd: Option<f64>) {
        self.view.agent_reported_usd = usd;
    }

    /// Set the cost of the earlier sessions a resumed conversation
    /// continues (the lineage total).
    pub fn set_lineage(&mut self, lineage: Option<LineagePrior>) {
        self.view.lineage = lineage;
        self.cost = OnceLock::new();
    }

    /// "Now", Unix ms.
    pub fn now_ms(&self) -> u64 {
        self.view.pinned_now_ms.unwrap_or_else(system_now_ms)
    }

    /// The session's start for the spending rate: when the live source was
    /// attached, else the first request.
    pub fn session_start_ms(&self) -> Option<u64> {
        let first = self.cost().first_request_ms();
        match (self.attached_at_ms, first) {
            (Some(attached), Some(first)) => Some(attached.min(first)),
            (attached, first) => attached.or(first),
        }
    }

    /// The session's cost ledger, built when first read after a change.
    pub fn cost(&self) -> &SessionCost {
        self.cost.get_or_init(|| {
            self.builds.cost.fetch_add(1, Ordering::Relaxed);
            let cost = SessionCost::from_ledger(&self.ledger, price_table());
            match self.view.lineage {
                Some(prior) => cost.with_lineage(prior),
                None => cost,
            }
        })
    }

    /// The spending rate of `choice` now, USD per hour.
    pub fn rate_per_hour(&self, choice: CostChoice) -> f64 {
        self.cost().rate_per_hour(
            choice,
            self.now_ms(),
            self.view.rate_window_minutes,
            self.session_start_ms(),
        )
    }

    /// The cost and spending-rate segments' text while a source is attached
    /// (`specs/Session-Viewer-Status-Bar.md` § Segments); `None` hides both.
    pub fn cost_segment(&self) -> Option<CostSegment> {
        if !self.attached {
            return None;
        }
        let choice = self.view.choice;
        let total = self.cost().total(choice);
        Some(CostSegment {
            approximate: total.approximate,
            total: format_usd(total.usd),
            rate: format!("{}/h", format_usd(self.rate_per_hour(choice))),
        })
    }
}

/// The text of the cost (`$12.34`) and spending-rate (`$4.20/h`) segments;
/// `approximate` puts the muted `~` before both (§ Segments: the
/// API-equivalent figure although the real cost was chosen).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CostSegment {
    pub approximate: bool,
    /// `$12.34`, without the `~`.
    pub total: String,
    /// `$4.20/h`, without the `~`.
    pub rate: String,
}

/// Dollars as the status row and the cost popup write them: `$12.34`, with
/// thousands separators from `$1,000.00`.
pub fn format_usd(usd: f64) -> String {
    let cents = (usd.max(0.0) * 100.0).round();
    let cents = if cents.is_finite() { cents as u128 } else { 0 };
    format!("${}.{:02}", format_tokens_u128(cents / 100), cents % 100)
}

fn format_tokens_u128(value: u128) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The session's context occupancy and what the viewer can say about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextBreakdownViewModel {
    /// The last main request's occupancy; `None` before one completed.
    pub occupancy: Option<ContextOccupancy>,
    /// The session's compactions, in the order they completed.
    pub compactions: Vec<CompactionOccupancy>,
    /// Whether some figure rests on the transcript or a gap in the feed
    /// (`UsageLedger::figures_partial`).
    pub partial: bool,
    /// Whether some request's output was estimated (a cut stream).
    pub estimated: bool,
}

/// What a row of the breakdown is, for styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakdownRowKind {
    /// A section heading.
    Heading,
    /// A label and its figure.
    Figure,
    /// A muted remark: what is not known, and why.
    Note,
}

/// One row of the breakdown as the popup and the sidebar draw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownRow {
    pub kind: BreakdownRowKind,
    pub label: String,
    /// The figure, right of the label; empty for headings and notes.
    pub value: String,
}

impl BreakdownRow {
    pub(crate) fn heading(label: impl Into<String>) -> Self {
        Self {
            kind: BreakdownRowKind::Heading,
            label: label.into(),
            value: String::new(),
        }
    }

    pub(crate) fn figure(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            kind: BreakdownRowKind::Figure,
            label: label.into(),
            value: value.into(),
        }
    }

    pub(crate) fn note(label: impl Into<String>) -> Self {
        Self {
            kind: BreakdownRowKind::Note,
            label: label.into(),
            value: String::new(),
        }
    }
}

/// `count` tokens with thousands separators (`68,000`).
pub fn format_tokens(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// A window size as people say it: `200K`, `1M`.
fn format_window(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        format!("{}K", tokens / 1_000)
    } else {
        format_tokens(tokens)
    }
}

/// `part` as a whole percent of `whole` (0 for an empty whole).
fn share(part: u64, whole: u64) -> u8 {
    ah_llm_cost::occupancy::occupancy_percent(part, whole)
}

impl ContextBreakdownViewModel {
    /// The breakdown of `ledger`'s records.
    pub fn from_ledger(ledger: &UsageLedger) -> Self {
        let table = price_table();
        Self {
            occupancy: context_occupancy(ledger, table),
            compactions: compactions(ledger, table),
            partial: ledger.figures_partial(),
            estimated: ledger.figures_estimated(),
        }
    }

    /// The `N` of `N% ctx`: the last main request over its window, 0 before
    /// one completed.
    pub fn percent(&self) -> u8 {
        self.occupancy.as_ref().map_or(0, |occupancy| occupancy.percent)
    }

    /// The rows the breakdown is drawn as, top to bottom
    /// (`specs/Session-Viewer-Status-Bar.md` § Context breakdown): the
    /// occupancy against the window; the cached, written and uncached
    /// shares; the parts of the prompt, the cache lifetime and the cost if
    /// cold (not available before the proxy reports them, LRC-AREQ4); the
    /// compactions with the occupancy before and after each.
    pub fn rows(&self) -> Vec<BreakdownRow> {
        let mut rows = Vec::new();
        match &self.occupancy {
            Some(occupancy) => {
                let window = match occupancy.window.basis {
                    WindowBasis::Catalog | WindowBasis::OneMillionVariant => {
                        format_window(occupancy.window.tokens)
                    }
                    WindowBasis::Default => {
                        format!("{} (model unknown)", format_window(occupancy.window.tokens))
                    }
                };
                rows.push(BreakdownRow::figure(
                    "Occupancy",
                    format!(
                        "{}% of {window} ({} tokens)",
                        occupancy.percent,
                        format_tokens(occupancy.tokens)
                    ),
                ));
                rows.push(BreakdownRow::figure("Model", occupancy.model.clone()));
                let tokens = occupancy.tokens;
                let breakdown = &occupancy.breakdown;
                for (label, count) in [
                    ("Cached", breakdown.cache_read),
                    ("Written", breakdown.cache_write()),
                    ("Uncached", breakdown.uncached_input),
                    ("Output", breakdown.output),
                ] {
                    rows.push(BreakdownRow::figure(
                        label,
                        format!("{} ({}%)", format_tokens(count), share(count, tokens)),
                    ));
                }
            }
            None => rows.push(BreakdownRow::note("No main-conversation request yet")),
        }
        rows.push(BreakdownRow::heading("Prompt parts"));
        rows.push(BreakdownRow::note("Not reported for this session"));
        rows.push(BreakdownRow::heading("Cache"));
        rows.push(BreakdownRow::note(
            "Lifetime, expiry, cost if cold: not reported",
        ));
        rows.push(BreakdownRow::heading("Compactions"));
        if self.compactions.is_empty() {
            rows.push(BreakdownRow::note("None"));
        }
        let point = |occupancy: &Option<ContextOccupancy>| {
            occupancy
                .as_ref()
                .map_or_else(|| "?".to_string(), |o| format!("{}%", o.percent))
        };
        for (index, compaction) in self.compactions.iter().enumerate() {
            rows.push(BreakdownRow::figure(
                format!("#{}", index + 1),
                format!(
                    "{} \u{2192} {}",
                    point(&compaction.before),
                    point(&compaction.after)
                ),
            ));
        }
        if self.partial {
            rows.push(BreakdownRow::note("Partial: some requests may be missing"));
        }
        if self.estimated {
            rows.push(BreakdownRow::note("Estimated: a response stream was cut"));
        }
        rows
    }
}
