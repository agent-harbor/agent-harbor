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

use std::sync::OnceLock;

use ah_llm_cost::PriceTable;
use ah_llm_cost::occupancy::{
    CompactionOccupancy, ContextOccupancy, WindowBasis, compactions, context_occupancy,
};
use ah_llm_usage::UsageLedger;

/// The built-in price table, whose `context_window` column gives each
/// model's window; parsed once. Should the shipped table fail to parse (its
/// own tests forbid that), an empty table stands in and every model is
/// measured against the default window, as for an unknown model.
fn price_table() -> &'static PriceTable {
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

/// A view's usage source (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3):
/// the session's usage ledger, whether a source is attached, and the
/// breakdown built from the ledger. The one place a viewer counts a usage
/// record: the Agent Activity model (and through it every switchable view)
/// and the standalone `.ahr` replay viewer both feed records through
/// [`Self::ingest_event`].
#[derive(Debug, Clone, Default)]
pub struct SessionUsage {
    ledger: UsageLedger,
    attached: bool,
    breakdown: ContextBreakdownViewModel,
}

impl SessionUsage {
    /// Declare that a usage feed serves this view, before any record
    /// arrived (the live recorder's): `N% ctx` reads 0% until the first main
    /// request completes.
    pub fn attach(&mut self) {
        self.attached = true;
    }

    /// Whether a usage source is attached (a record arrived, or
    /// [`Self::attach`]).
    pub fn attached(&self) -> bool {
        self.attached
    }

    /// Count `record` once (LRC-AREQ1) and rebuild the breakdown. Returns
    /// whether anything a view shows changed: a new or better record, or
    /// the source being attached by it.
    pub fn ingest(&mut self, record: &ah_domain_types::LlmUsageRecord) -> bool {
        let attached = !std::mem::replace(&mut self.attached, true);
        let changed = self.ledger.ingest(ah_llm_usage::UsageRecord::from(record)).changed();
        if changed {
            self.breakdown = ContextBreakdownViewModel::from_ledger(&self.ledger);
        }
        changed || attached
    }

    /// [`Self::ingest`] for a session event: `None` when `event` is not a
    /// usage record.
    pub fn ingest_event(&mut self, event: &ah_core::SessionEvent) -> Option<bool> {
        match event {
            ah_core::SessionEvent::LlmUsage { record, .. } => Some(self.ingest(record)),
            _ => None,
        }
    }

    /// The records, each provider request once.
    pub fn ledger(&self) -> &UsageLedger {
        &self.ledger
    }

    /// The occupancy and breakdown built from [`Self::ledger`].
    pub fn breakdown(&self) -> &ContextBreakdownViewModel {
        &self.breakdown
    }

    /// The `N` of `N% ctx` while a source is attached; `None` hides the
    /// segment.
    pub fn context_percent(&self) -> Option<u8> {
        self.attached.then(|| self.breakdown.percent())
    }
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
    fn heading(label: impl Into<String>) -> Self {
        Self {
            kind: BreakdownRowKind::Heading,
            label: label.into(),
            value: String::new(),
        }
    }

    fn figure(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            kind: BreakdownRowKind::Figure,
            label: label.into(),
            value: value.into(),
        }
    }

    fn note(label: impl Into<String>) -> Self {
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
