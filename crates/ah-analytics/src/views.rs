// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Analytics-screen view derivation (Session-Analytics **M5**).
//!
//! This module is the shared, presentation-agnostic derivation that turns a
//! **rolled-up** [`AnalyticsStore`] (see [`crate::rollup`]) into the metric
//! sections the Analytics screen renders, at any of the three aggregation tiers
//! (`session` / `project` / `global`) defined by
//! `specs/Session-Analytics.md` §"Analytics Screen".
//!
//! It is deliberately free of any TUI/WebUI dependency: the TUI view-model
//! ([`ah-tui`]) consumes [`AnalyticsView`] directly, and the REST server maps it
//! onto the wire DTO the WebUI view-model derives from. Both frontends therefore
//! derive the same series/heatmap buckets from the same rolled-up records — the
//! test seam `test_analytics_views_viewmodel` exercises this layer on each side.
//!
//! The derivation reads only records **at the requested scope**; project/global
//! records are produced upstream by [`crate::rollup::roll_up`] (counters sum,
//! samples union), so `build_view(&rolled, &Scope::Project(p))` sees exactly the
//! union of that project's sessions.

use crate::store::{AnalyticsStore, Metric, Scope};
use std::collections::BTreeMap;

/// Default width (seconds) of a context-heatmap time bucket. Occupancy samples
/// are re-bucketed into fixed-width columns so the heatmap is a dense
/// `role × time` grid rather than one column per raw sample.
pub const DEFAULT_HEATMAP_BUCKET_SECS: u64 = 300;

/// Parse a `key=value;key=value` dimension bucket into its pairs. Returns the
/// value for `key` if present.
fn bucket_value<'a>(bucket: &'a str, key: &str) -> Option<&'a str> {
    bucket.split(';').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

/// A single `metric=value` count row (e.g. tokens by direction, halts by kind).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabeledCount {
    /// The dimension label (e.g. `input`, `proxy`, `claude-opus`).
    pub label: String,
    /// The summed counter value.
    pub value: u64,
}

/// Prevented-halts section: total episodes and a breakdown by leaf
/// (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their names").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreventedHaltsSection {
    /// Total prevented-halt episodes across every leaf.
    pub total: u64,
    /// Episodes broken down by leaf key (sorted by key). A row recorded
    /// before the counter was keyed by leaf carries its old source `kind`
    /// as the label instead.
    pub by_leaf: Vec<LabeledCount>,
}

/// Agent wait-time section: total and per-category (model / proxy / input) ms.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WaitTimeSection {
    /// Total agent wait time in milliseconds across all categories.
    pub total_ms: u64,
    /// Wait time per category (sorted by category).
    pub by_category: Vec<LabeledCount>,
}

/// Per-process CPU / I/O usage row.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessResourceRow {
    /// The command / process label.
    pub command: String,
    /// CPU time consumed, microseconds.
    pub cpu_time_us: u64,
    /// I/O bytes transferred.
    pub io_bytes: u64,
}

/// CPU-time vs. I/O section: totals + the ratio + a per-process distribution.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CpuIoSection {
    /// Total CPU time (microseconds) across processes.
    pub total_cpu_time_us: u64,
    /// Total I/O bytes across processes.
    pub total_io_bytes: u64,
    /// CPU-to-I/O ratio (`cpu_us / io_bytes`) when I/O is non-zero.
    pub cpu_to_io_ratio: Option<f64>,
    /// Per-process breakdown (sorted by command).
    pub by_command: Vec<ProcessResourceRow>,
}

/// One cell of the `role × time` context-occupancy heatmap.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatmapCell {
    /// The agent role axis (e.g. `implementation`, `research`, `unknown`).
    pub role: String,
    /// The project the samples belong to, when the dimension carried one.
    pub project: Option<String>,
    /// The start timestamp (seconds) of the time bucket column.
    pub time_bucket: u64,
    /// Mean occupancy in the bucket (percent as a fraction, or absolute tokens
    /// when the context-window size was unknown — see [`Metric::ContextOccupancy`]).
    pub occupancy: f64,
    /// Number of raw samples folded into this cell.
    pub sample_count: u64,
}

/// Context-size heatmap section, bucketed by agent role and time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HeatmapSection {
    /// The bucket width (seconds) used to re-bucket the time axis.
    pub bucket_secs: u64,
    /// The distinct roles present (sorted) — the heatmap's row axis.
    pub roles: Vec<String>,
    /// The cells, sorted by `(role, project, time_bucket)`.
    pub cells: Vec<HeatmapCell>,
}

impl HeatmapSection {
    /// The cells belonging to one role (the row axis of the per-role heatmap).
    pub fn cells_for_role<'a>(&'a self, role: &'a str) -> impl Iterator<Item = &'a HeatmapCell> {
        self.cells.iter().filter(move |c| c.role == role)
    }
}

/// Token-usage section (input / output / cached) with a total.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TokensSection {
    /// Input (prompt) tokens.
    pub input: u64,
    /// Output (completion) tokens.
    pub output: u64,
    /// Cached (prompt-cache read) tokens.
    pub cached: u64,
}

impl TokensSection {
    /// Total tokens across all directions.
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output).saturating_add(self.cached)
    }
}

/// Session-activity section derived from the activity metrics in the store.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ActivitySection {
    /// Total non-idle (active) wall-clock time, milliseconds.
    pub non_idle_ms: u64,
    /// Mean closed-turn duration, milliseconds, across the tier's turns.
    pub avg_turn_ms: Option<f64>,
    /// Mean idle-interval duration, milliseconds.
    pub avg_idle_ms: Option<f64>,
    /// Number of closed turns contributing to the average.
    pub turn_count: u64,
}

/// Human-response-time section (latency to feedback requests).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HumanResponseSection {
    /// Mean human response latency, milliseconds.
    pub avg_response_ms: Option<f64>,
    /// Number of responses contributing to the average.
    pub response_count: u64,
}

/// Snapshots & disk-footprint section (Session-Analytics M2). Supplied to the
/// derivation as auxiliary input because footprint lives outside the metric
/// store; it is carried through so the Analytics screen can render it uniformly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotFootprintInput {
    /// Number of recorded changes (filesystem snapshots) in scope.
    pub snapshot_count: u64,
    /// Total nominal on-disk bytes the snapshots consume.
    pub total_nominal_bytes: u64,
    /// Bytes reclaimable by deleting the (non-pinned) snapshots.
    pub total_reclaimable_bytes: u64,
}

/// The fully-derived Analytics view for one aggregation tier.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnalyticsView {
    /// The tier discriminator (`session` / `project` / `global`).
    pub scope_tier: String,
    /// The scope identifier (session/project id; empty for global).
    pub scope_id: String,
    /// Prevented halts, total + by leaf.
    pub prevented_halts: PreventedHaltsSection,
    /// Agent wait time, total + by category.
    pub wait_time: WaitTimeSection,
    /// CPU/IO usage + ratio + per-process distribution.
    pub cpu_io: CpuIoSection,
    /// Context-size heatmap bucketed by role × time.
    pub context_heatmap: HeatmapSection,
    /// Models used, by model (sorted).
    pub models: Vec<LabeledCount>,
    /// Token usage (input / output / cached).
    pub tokens: TokensSection,
    /// Session activity (non-idle / turn / idle).
    pub activity: ActivitySection,
    /// Human response time to feedback requests.
    pub human_response: HumanResponseSection,
    /// Snapshots & disk footprint (auxiliary input, carried through).
    pub snapshots: SnapshotFootprintInput,
}

/// Build the Analytics view for `scope` from a rolled-up store, using the
/// default heatmap bucket width.
pub fn build_view(
    store: &AnalyticsStore,
    scope: &Scope,
    snapshots: SnapshotFootprintInput,
) -> AnalyticsView {
    build_view_with_bucket(store, scope, snapshots, DEFAULT_HEATMAP_BUCKET_SECS)
}

/// Build the Analytics view for `scope`, re-bucketing the heatmap time axis into
/// `bucket_secs`-wide columns.
pub fn build_view_with_bucket(
    store: &AnalyticsStore,
    scope: &Scope,
    snapshots: SnapshotFootprintInput,
    bucket_secs: u64,
) -> AnalyticsView {
    AnalyticsView {
        scope_tier: scope.tier().to_string(),
        scope_id: scope.identifier().to_string(),
        prevented_halts: prevented_halts(store, scope),
        wait_time: wait_time(store, scope),
        cpu_io: cpu_io(store, scope),
        context_heatmap: context_heatmap(store, scope, bucket_secs.max(1)),
        models: models(store, scope),
        tokens: tokens(store, scope),
        activity: activity(store, scope),
        human_response: human_response(store, scope),
        snapshots,
    }
}

fn prevented_halts(store: &AnalyticsStore, scope: &Scope) -> PreventedHaltsSection {
    let mut by_leaf: BTreeMap<String, u64> = BTreeMap::new();
    let mut total = 0u64;
    for c in store.counters() {
        if &c.scope == scope && c.metric == Metric::PreventedHalt {
            // `leaf=<key>` (M7 D1). A persisted row written before the
            // leaves carries `kind=<source>`; it is still counted in the
            // total and keeps its old label rather than being guessed into a
            // leaf it may not belong to.
            let label = bucket_value(&c.bucket, crate::prevented_halts::leaf::DIMENSION)
                .or_else(|| bucket_value(&c.bucket, "kind"))
                .unwrap_or(&c.bucket)
                .to_string();
            *by_leaf.entry(label).or_insert(0) += c.value;
            total += c.value;
        }
    }
    PreventedHaltsSection {
        total,
        by_leaf: by_leaf
            .into_iter()
            .map(|(label, value)| LabeledCount { label, value })
            .collect(),
    }
}

fn wait_time(store: &AnalyticsStore, scope: &Scope) -> WaitTimeSection {
    // Wait time is stored as samples (one per request) bucketed by category.
    let mut by_category: BTreeMap<String, u64> = BTreeMap::new();
    let mut total_ms = 0u64;
    for s in store.samples() {
        if &s.scope == scope && s.metric == Metric::AgentWaitMs {
            let category = bucket_value(&s.bucket, "category").unwrap_or(&s.bucket).to_string();
            let ms = s.value.max(0.0).round() as u64;
            *by_category.entry(category).or_insert(0) += ms;
            total_ms += ms;
        }
    }
    WaitTimeSection {
        total_ms,
        by_category: by_category
            .into_iter()
            .map(|(label, value)| LabeledCount { label, value })
            .collect(),
    }
}

fn cpu_io(store: &AnalyticsStore, scope: &Scope) -> CpuIoSection {
    let mut cpu: BTreeMap<String, u64> = BTreeMap::new();
    let mut io: BTreeMap<String, u64> = BTreeMap::new();
    for s in store.samples() {
        if &s.scope != scope {
            continue;
        }
        let command = bucket_value(&s.bucket, "command").unwrap_or(&s.bucket).to_string();
        match s.metric {
            Metric::CpuTimeUs => {
                *cpu.entry(command).or_insert(0) += s.value.max(0.0).round() as u64
            }
            Metric::IoBytes => *io.entry(command).or_insert(0) += s.value.max(0.0).round() as u64,
            _ => {}
        }
    }
    let mut commands: Vec<String> = cpu.keys().chain(io.keys()).cloned().collect();
    commands.sort();
    commands.dedup();
    let by_command: Vec<ProcessResourceRow> = commands
        .into_iter()
        .map(|command| ProcessResourceRow {
            cpu_time_us: cpu.get(&command).copied().unwrap_or(0),
            io_bytes: io.get(&command).copied().unwrap_or(0),
            command,
        })
        .collect();
    let total_cpu_time_us: u64 = by_command.iter().map(|r| r.cpu_time_us).sum();
    let total_io_bytes: u64 = by_command.iter().map(|r| r.io_bytes).sum();
    CpuIoSection {
        total_cpu_time_us,
        total_io_bytes,
        cpu_to_io_ratio: (total_io_bytes > 0)
            .then(|| total_cpu_time_us as f64 / total_io_bytes as f64),
        by_command,
    }
}

fn context_heatmap(store: &AnalyticsStore, scope: &Scope, bucket_secs: u64) -> HeatmapSection {
    // Accumulate (sum, count) per (role, project, time_bucket) so each cell is a
    // mean occupancy over its raw samples.
    let mut cells: BTreeMap<(String, Option<String>, u64), (f64, u64)> = BTreeMap::new();
    let mut roles: BTreeMap<String, ()> = BTreeMap::new();
    for s in store.samples() {
        if &s.scope != scope || s.metric != Metric::ContextOccupancy {
            continue;
        }
        let role = bucket_value(&s.bucket, "role").unwrap_or("unknown").to_string();
        let project = bucket_value(&s.bucket, "project").map(|p| p.to_string());
        let time_bucket = (s.timestamp / bucket_secs) * bucket_secs;
        roles.insert(role.clone(), ());
        let entry = cells.entry((role, project, time_bucket)).or_insert((0.0, 0));
        entry.0 += s.value;
        entry.1 += 1;
    }
    HeatmapSection {
        bucket_secs,
        roles: roles.into_keys().collect(),
        cells: cells
            .into_iter()
            .map(|((role, project, time_bucket), (sum, count))| HeatmapCell {
                role,
                project,
                time_bucket,
                occupancy: if count > 0 { sum / count as f64 } else { 0.0 },
                sample_count: count,
            })
            .collect(),
    }
}

fn models(store: &AnalyticsStore, scope: &Scope) -> Vec<LabeledCount> {
    let mut by_model: BTreeMap<String, u64> = BTreeMap::new();
    for c in store.counters() {
        if &c.scope == scope && c.metric == Metric::ModelRequests {
            let model = bucket_value(&c.bucket, "model").unwrap_or(&c.bucket).to_string();
            *by_model.entry(model).or_insert(0) += c.value;
        }
    }
    by_model
        .into_iter()
        .map(|(label, value)| LabeledCount { label, value })
        .collect()
}

fn tokens(store: &AnalyticsStore, scope: &Scope) -> TokensSection {
    TokensSection {
        input: store.counter(scope, &Metric::Tokens, "input"),
        output: store.counter(scope, &Metric::Tokens, "output"),
        cached: store.counter(scope, &Metric::Tokens, "cached"),
    }
}

fn activity(store: &AnalyticsStore, scope: &Scope) -> ActivitySection {
    let non_idle_ms = store.counter(scope, &Metric::NonIdleMs, "");
    let mut turn_sum = 0.0;
    let mut turn_count = 0u64;
    let mut idle_sum = 0.0;
    let mut idle_count = 0u64;
    for s in store.samples() {
        if &s.scope != scope {
            continue;
        }
        match s.metric {
            Metric::TurnMs => {
                turn_sum += s.value;
                turn_count += 1;
            }
            Metric::IdleMs => {
                idle_sum += s.value;
                idle_count += 1;
            }
            _ => {}
        }
    }
    ActivitySection {
        non_idle_ms,
        avg_turn_ms: (turn_count > 0).then(|| turn_sum / turn_count as f64),
        avg_idle_ms: (idle_count > 0).then(|| idle_sum / idle_count as f64),
        turn_count,
    }
}

fn human_response(store: &AnalyticsStore, scope: &Scope) -> HumanResponseSection {
    let mut sum = 0.0;
    let mut count = 0u64;
    for s in store.samples() {
        if &s.scope == scope && s.metric == Metric::HumanResponseMs {
            sum += s.value;
            count += 1;
        }
    }
    HumanResponseSection {
        avg_response_ms: (count > 0).then(|| sum / count as f64),
        response_count: count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rollup::{ProjectMembership, roll_up};
    use crate::store::SamplePoint;

    fn membership() -> ProjectMembership {
        let mut m = ProjectMembership::new();
        m.insert("s1".into(), Some("proj-a".into()));
        m.insert("s2".into(), Some("proj-a".into()));
        m
    }

    fn seed(store: &mut AnalyticsStore, session: &str, role: &str, ts: u64, occ: f64) {
        store.add_sample(SamplePoint {
            scope: Scope::Session(session.into()),
            metric: Metric::ContextOccupancy,
            bucket: format!("role={role};project=proj-a"),
            timestamp: ts,
            value: occ,
        });
    }

    #[test]
    fn session_view_derives_all_sections() {
        let mut store = AnalyticsStore::new();
        let s1 = Scope::Session("s1".into());
        store.add_counter(
            s1.clone(),
            Metric::PreventedHalt,
            "leaf=proxy.rate_limit",
            2,
        );
        store.add_counter(
            s1.clone(),
            Metric::PreventedHalt,
            "leaf=manager.continue",
            1,
        );
        // A row persisted before the counter was keyed by leaf.
        store.add_counter(s1.clone(), Metric::PreventedHalt, "kind=anti_halting", 4);
        store.add_counter(s1.clone(), Metric::Tokens, "input", 500);
        store.add_counter(s1.clone(), Metric::Tokens, "output", 120);
        store.add_counter(s1.clone(), Metric::ModelRequests, "model=claude-opus", 3);
        store.add_counter(s1.clone(), Metric::NonIdleMs, "", 20_000);
        store.add_sample(SamplePoint {
            scope: s1.clone(),
            metric: Metric::AgentWaitMs,
            bucket: "category=model".into(),
            timestamp: 1,
            value: 1500.0,
        });
        store.add_sample(SamplePoint {
            scope: s1.clone(),
            metric: Metric::CpuTimeUs,
            bucket: "command=agent".into(),
            timestamp: 1,
            value: 4000.0,
        });
        store.add_sample(SamplePoint {
            scope: s1.clone(),
            metric: Metric::IoBytes,
            bucket: "command=agent".into(),
            timestamp: 1,
            value: 2000.0,
        });
        store.add_sample(SamplePoint {
            scope: s1.clone(),
            metric: Metric::TurnMs,
            bucket: String::new(),
            timestamp: 1,
            value: 3000.0,
        });
        store.add_sample(SamplePoint {
            scope: s1.clone(),
            metric: Metric::HumanResponseMs,
            bucket: String::new(),
            timestamp: 1,
            value: 8000.0,
        });
        seed(&mut store, "s1", "implementation", 10, 0.4);

        let view = build_view(
            &store,
            &s1,
            SnapshotFootprintInput {
                snapshot_count: 4,
                total_nominal_bytes: 4096,
                total_reclaimable_bytes: 1024,
            },
        );

        assert_eq!(view.scope_tier, "session");
        assert_eq!(view.prevented_halts.total, 7);
        assert_eq!(
            view.prevented_halts.by_leaf,
            vec![
                LabeledCount {
                    label: "anti_halting".into(),
                    value: 4
                },
                LabeledCount {
                    label: "manager.continue".into(),
                    value: 1
                },
                LabeledCount {
                    label: "proxy.rate_limit".into(),
                    value: 2
                },
            ]
        );
        assert_eq!(view.tokens.input, 500);
        assert_eq!(view.tokens.total(), 620);
        assert_eq!(
            view.models,
            vec![LabeledCount {
                label: "claude-opus".into(),
                value: 3
            }]
        );
        assert_eq!(view.wait_time.total_ms, 1500);
        assert_eq!(view.cpu_io.total_cpu_time_us, 4000);
        assert_eq!(view.cpu_io.total_io_bytes, 2000);
        assert_eq!(view.cpu_io.cpu_to_io_ratio, Some(2.0));
        assert_eq!(view.activity.non_idle_ms, 20_000);
        assert_eq!(view.activity.avg_turn_ms, Some(3000.0));
        assert_eq!(view.human_response.avg_response_ms, Some(8000.0));
        assert_eq!(view.snapshots.snapshot_count, 4);
        assert_eq!(
            view.context_heatmap.roles,
            vec!["implementation".to_string()]
        );
        assert_eq!(view.context_heatmap.cells.len(), 1);
    }

    #[test]
    fn project_view_heatmap_buckets_by_role_and_time() {
        let mut store = AnalyticsStore::new();
        // Two sessions in proj-a, two roles, samples in and across time buckets.
        seed(&mut store, "s1", "implementation", 10, 0.2);
        seed(&mut store, "s1", "implementation", 40, 0.4); // same 300s bucket as ts=10
        seed(&mut store, "s2", "research", 10, 0.6);
        seed(&mut store, "s2", "research", 350, 0.8); // next 300s bucket

        let rolled = roll_up(&store, &membership());
        let view = build_view_with_bucket(
            &rolled,
            &Scope::Project("proj-a".into()),
            SnapshotFootprintInput::default(),
            300,
        );

        // Both roles present as the heatmap row axis.
        assert_eq!(
            view.context_heatmap.roles,
            vec!["implementation".to_string(), "research".to_string()]
        );
        // implementation: ts 10 & 40 fold into one bucket (mean 0.3).
        let impl_cells: Vec<_> = view.context_heatmap.cells_for_role("implementation").collect();
        assert_eq!(impl_cells.len(), 1);
        assert_eq!(impl_cells[0].time_bucket, 0);
        assert!((impl_cells[0].occupancy - 0.3).abs() < 1e-9);
        assert_eq!(impl_cells[0].sample_count, 2);
        // research: ts 10 (bucket 0) & 350 (bucket 300) → two buckets.
        let research_cells: Vec<_> = view.context_heatmap.cells_for_role("research").collect();
        assert_eq!(research_cells.len(), 2);
        assert_eq!(research_cells[0].time_bucket, 0);
        assert_eq!(research_cells[1].time_bucket, 300);
    }

    #[test]
    fn global_view_sums_counters_across_projects() {
        let mut store = AnalyticsStore::new();
        store.add_counter(Scope::Session("s1".into()), Metric::Tokens, "input", 100);
        store.add_counter(Scope::Session("s2".into()), Metric::Tokens, "input", 250);
        let rolled = roll_up(&store, &membership());
        let view = build_view(&rolled, &Scope::Global, SnapshotFootprintInput::default());
        assert_eq!(view.scope_tier, "global");
        assert_eq!(view.tokens.input, 350);
    }
}
