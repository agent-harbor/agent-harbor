// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OTLP export of a pass's report (`specs/VCS-Activity-Metrics.md`
//! § "Series" and § "Where the series are exported", item 1; milestone
//! VAM-M2).
//!
//! [`OtlpRecorder`] records a [`Report`]'s series as the gauges of § "Series"
//! through the daemon's host [`TelemetryEmitter`] (`DaemonTelemetry`, never a
//! session's table), so every attribute passes the mandatory scrubber:
//!
//! * **Names.** Each instrument is a `const` [`Instrument`] here, an integer
//!   gauge whose OTel name a Prometheus backend receiving OTLP turns into the
//!   report's Prometheus name (`ah.vcs.author.commits` with unit `{commit}`
//!   becomes `ah_vcs_author_commits`;
//!   <https://prometheus.io/docs/guides/opentelemetry/>). The attributes are
//!   the report's label names (`repo`, `author`, `file_type`, `change`,
//!   `window`, `reason`, …), so one PromQL query fits every surface.
//! * **Freshness.** The consumer calls [`OtlpRecorder::record`] after every
//!   pass and again every `refresh-interval`, with the same report: the
//!   exporter sends only series recorded since its last export, and a
//!   Prometheus backend stops returning a series it has had no sample for
//!   in five minutes.
//! * **Retirement.** A per-author series recorded before and absent from
//!   the report now (its pair had nothing in 90 days, or left the export) is
//!   recorded at 0 once and retired: the exporter sends that point and then
//!   forgets the series.
//! * **Budget.** The recorder's series count against a budget of their own
//!   in the pipeline (`max-series` plus the fixed series), so they neither
//!   crowd out the daemon's other metrics nor are crowded out by them.
//! * **Scrubber.** A pair one of whose labels the scrubber would change (a
//!   redaction would merge distinct series and send a mangled label) is not
//!   recorded; its series are added to `ah.vcs.activity.series_dropped`.
//!   The inputs are not secrets, so this is expected never to happen.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use ah_otel::shield::scrub_metric_attributes;
use ah_otel::{Attribute, Instrument, InstrumentKind, RecordOutcome, TelemetryEmitter, ValueType};

use crate::report::{COMMITS, LINES, MERGES, Report, Series, pair_of};

const fn gauge(name: &'static str, description: &'static str, unit: &'static str) -> Instrument {
    Instrument {
        name,
        description,
        unit,
        kind: InstrumentKind::Gauge,
        value_type: ValueType::Int,
    }
}

/// `ah_vcs_author_commits`.
pub const AUTHOR_COMMITS: Instrument = gauge(
    "ah.vcs.author.commits",
    "Changes (non-merge, deduplicated) whose representative is the author's, in repo, authored in the window",
    "{commit}",
);
/// `ah_vcs_author_lines`.
pub const AUTHOR_LINES: Instrument = gauge(
    "ah.vcs.author.lines",
    "Lines of those changes, by file type and change kind",
    "{line}",
);
/// `ah_vcs_author_merges`.
pub const AUTHOR_MERGES: Instrument = gauge(
    "ah.vcs.author.merges",
    "Merge commits authored in the window, deduplicated by commit id",
    "{commit}",
);
/// `ah_vcs_activity_info`. Its unit is the annotation `{info}`, not `1`: a
/// Prometheus backend receiving OTLP appends `_ratio` to a gauge whose unit is
/// `1` (<https://prometheus.io/docs/guides/opentelemetry/>), which would name
/// it `ah_vcs_activity_info_ratio`; an annotation adds no suffix.
pub const ACTIVITY_INFO: Instrument = gauge(
    "ah.vcs.activity.info",
    "The versions of the file-type map and of the counting rules",
    "{info}",
);
/// `ah_vcs_activity_pending_commits`.
pub const PENDING_COMMITS: Instrument = gauge(
    "ah.vcs.activity.pending_commits",
    "Commits in the 90-day window not yet counted; non-zero means the other series are lower bounds",
    "{commit}",
);
/// `ah_vcs_activity_skipped_commits`.
pub const SKIPPED_COMMITS: Instrument = gauge(
    "ah.vcs.activity.skipped_commits",
    "Commits in the window counted without lines (diff_too_large) or not at all (future_date)",
    "{commit}",
);
/// `ah_vcs_activity_identity_conflicts`.
pub const IDENTITY_CONFLICTS: Instrument = gauge(
    "ah.vcs.activity.identity_conflicts",
    "Counted commits whose features named two authors",
    "{commit}",
);
/// `ah_vcs_activity_series_dropped`.
pub const SERIES_DROPPED: Instrument = gauge(
    "ah.vcs.activity.series_dropped",
    "Series not exported at the last pass because of max-series",
    "{series}",
);
/// `ah_vcs_activity_last_pass_timestamp_seconds`.
pub const LAST_PASS_TIMESTAMP: Instrument = gauge(
    "ah.vcs.activity.last_pass_timestamp",
    "Unix time of the last completed pass",
    "s",
);

/// Every instrument, in § "Series" order.
pub const INSTRUMENTS: [Instrument; 9] = [
    AUTHOR_COMMITS,
    AUTHOR_LINES,
    AUTHOR_MERGES,
    ACTIVITY_INFO,
    PENDING_COMMITS,
    SKIPPED_COMMITS,
    IDENTITY_CONFLICTS,
    SERIES_DROPPED,
    LAST_PASS_TIMESTAMP,
];

/// The fixed series (§ "Cardinality": "plus 8 fixed series"): info, two
/// pending reasons, two skip reasons, conflicts, drops, last pass.
pub const FIXED_SERIES: usize = 8;

/// The name of the recorder's series budget in the pipeline.
pub const SERIES_BUDGET: &str = "ah-vcs-activity";

/// The instrument of a per-author series' Prometheus name.
fn instrument_of(name: &str) -> Option<&'static Instrument> {
    match name {
        COMMITS => Some(&AUTHOR_COMMITS),
        LINES => Some(&AUTHOR_LINES),
        MERGES => Some(&AUTHOR_MERGES),
        _ => None,
    }
}

fn attributes(labels: &BTreeMap<String, String>) -> Vec<Attribute> {
    labels
        .iter()
        .map(|(name, value)| Attribute::new(name.clone(), value.clone()))
        .collect()
}

/// What one [`OtlpRecorder::record`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordSummary {
    /// Per-author series recorded.
    pub recorded: usize,
    /// Per-author series retired (recorded at 0 once more).
    pub retired: usize,
    /// Series of pairs the scrubber would have changed, not recorded.
    pub scrubbed: u64,
    /// Measurements the pipeline did not take (its budget full, or
    /// rejected); expected zero.
    pub refused: usize,
}

/// The identity of a recorded per-author series.
type SeriesId = (String, BTreeMap<String, String>);

/// Records reports through the daemon's OTLP exporter (module
/// documentation).
#[derive(Debug)]
pub struct OtlpRecorder {
    emitter: TelemetryEmitter,
    /// The per-author series the last record recorded.
    recorded: Mutex<BTreeSet<SeriesId>>,
}

impl OtlpRecorder {
    /// A recorder over `emitter` (the daemon's host emitter), its series
    /// counted against a budget of `max_series` plus [`FIXED_SERIES`].
    pub fn new(emitter: TelemetryEmitter, max_series: usize) -> Self {
        Self {
            emitter: emitter.with_series_budget(SERIES_BUDGET, max_series + FIXED_SERIES),
            recorded: Mutex::new(BTreeSet::new()),
        }
    }

    /// The emitter.
    pub fn emitter(&self) -> &TelemetryEmitter {
        &self.emitter
    }

    /// Whether the scrubber would change any of `labels`.
    fn scrubber_changes(&self, labels: &BTreeMap<String, String>) -> bool {
        let original = attributes(labels);
        let mut scrubbed = original.clone();
        let redactions = scrub_metric_attributes(&mut scrubbed, self.emitter.shield());
        redactions > 0 || scrubbed != original
    }

    fn measure(&self, instrument: &Instrument, value: u64, labels: Vec<Attribute>) -> bool {
        self.emitter.record_metric(instrument, value as f64, labels) == RecordOutcome::Recorded
    }

    /// Record every series of `report` (module documentation): its
    /// per-author series, the fixed series, and the retirement of what the
    /// last record recorded and `report` no longer holds.
    pub fn record(&self, report: &Report) -> RecordSummary {
        let mut summary = RecordSummary::default();
        // Pairs the scrubber would change are left out whole.
        let mut by_pair: BTreeMap<(&str, &str), Vec<&Series>> = BTreeMap::new();
        for series in &report.series {
            if let Some(pair) = pair_of(series) {
                by_pair.entry(pair).or_default().push(series);
            }
        }
        let mut now: BTreeSet<SeriesId> = BTreeSet::new();
        for series_of_pair in by_pair.values() {
            if series_of_pair.iter().any(|series| self.scrubber_changes(&series.labels)) {
                summary.scrubbed += series_of_pair.len() as u64;
                continue;
            }
            for series in series_of_pair {
                let Some(instrument) = instrument_of(&series.name) else {
                    continue;
                };
                if self.measure(instrument, series.value, attributes(&series.labels)) {
                    summary.recorded += 1;
                } else {
                    summary.refused += 1;
                }
                now.insert((series.name.clone(), series.labels.clone()));
            }
        }
        let mut recorded = self.recorded.lock().unwrap_or_else(|p| p.into_inner());
        for (name, labels) in recorded.difference(&now) {
            let Some(instrument) = instrument_of(name) else {
                continue;
            };
            self.measure(instrument, 0, attributes(labels));
            self.emitter.retire_metric(instrument, attributes(labels));
            summary.retired += 1;
        }
        *recorded = now;
        drop(recorded);

        let one =
            |name: &str, value: &str| vec![Attribute::new(name.to_string(), value.to_string())];
        let fixed: Vec<(&Instrument, u64, Vec<Attribute>)> = [
            (
                &ACTIVITY_INFO,
                1,
                vec![
                    Attribute::new("counting_rules", report.counting_rules.to_string()),
                    Attribute::new("file_type_map", report.file_type_map.to_string()),
                ],
            ),
            (&IDENTITY_CONFLICTS, report.identity_conflicts, Vec::new()),
            (
                &SERIES_DROPPED,
                report.series_dropped + summary.scrubbed,
                Vec::new(),
            ),
            (&LAST_PASS_TIMESTAMP, report.computed_at, Vec::new()),
        ]
        .into_iter()
        .chain(
            report
                .pending
                .iter()
                .map(|(reason, value)| (&PENDING_COMMITS, *value, one("reason", reason))),
        )
        .chain(
            report
                .skipped
                .iter()
                .map(|(reason, value)| (&SKIPPED_COMMITS, *value, one("reason", reason))),
        )
        .collect();
        for (instrument, value, labels) in fixed {
            if !self.measure(instrument, value, labels) {
                summary.refused += 1;
            }
        }
        if summary.refused > 0 {
            tracing::warn!(
                refused = summary.refused,
                "vcs activity: the exporter refused some series"
            );
        }
        summary
    }
}
