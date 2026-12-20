// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed analytics sample/counter store.
//!
//! This is the greenfield metric substrate called for by
//! `specs/Session-Analytics.md` §"Current Reality and Feasibility". It
//! mirrors the `delegated_agent_outbound_counters` precedent
//! (`crates/ah-local-db/migrations/20260611000005_add_delegated_agent_quota_state.up.sql`):
//! a **counter** table keyed by `(scope, metric, bucket_key)` and a **sample**
//! (time-series) table keyed by `(scope, metric)` carrying `(timestamp, value)`
//! rows plus optional string dimensions (e.g. `role`, `model`, `command`).
//!
//! The store here is the typed in-memory model the processor writes into and
//! the rollup layer reads from. The SQL projection of these tables ships as the
//! `20260624000001_add_analytics_store` migration in `ah-local-db`; both share
//! the same column shape (scope tier + metric + bucket + value + dimensions),
//! so a `GROUP BY` rollup on the SQL side and the `rollup` module here produce
//! the same numbers.
//!
//! Two record kinds:
//!
//! - [`Counter`] — a monotonic/summable scalar (tokens, request counts,
//!   prevented-halt episodes). Rolls up by **summation**.
//! - [`SamplePoint`] — one point of a time series (context occupancy, CPU/IO,
//!   wait durations). Rolls up by **re-bucketing / union** — a project heatmap
//!   is the union of its sessions' series, per the spec's rollup model.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The aggregation tier a stored record belongs to. The store keeps everything
/// at the [`Scope::Session`] tier; project/global tiers are computed by the
/// [`crate::rollup`] module as `GROUP BY`/replay rollups, never stored twice.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Scope {
    /// A single session, identified by its session id.
    Session(String),
    /// All sessions in a project, identified by the (now indexed) project id.
    Project(String),
    /// Installation-wide.
    Global,
}

impl Scope {
    /// The join key used to attribute a session-tier record to its project when
    /// rolling up. Returns the project id a session belongs to.
    pub fn as_session_id(&self) -> Option<&str> {
        match self {
            Scope::Session(id) => Some(id.as_str()),
            _ => None,
        }
    }

    /// The tier discriminator (`session` / `project` / `global`) — the stable
    /// string a SQL projection would store alongside the scope identifier.
    pub fn tier(&self) -> &'static str {
        match self {
            Scope::Session(_) => "session",
            Scope::Project(_) => "project",
            Scope::Global => "global",
        }
    }

    /// The scope identifier (session id / project id / empty for global).
    pub fn identifier(&self) -> &str {
        match self {
            Scope::Session(id) | Scope::Project(id) => id.as_str(),
            Scope::Global => "",
        }
    }
}

/// The set of generic metrics the M0 foundation collects. The prevented-halts
/// metric (M1) is intentionally *not* an enum variant of its own here beyond a
/// generic counter kind: it is a derivation the processor writes as
/// [`Metric::PreventedHalt`] counters keyed by leaf (`leaf=<key>`), so M1 plugs in
/// without a schema change (see `crates/ah-analytics/src/processor.rs`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Metric {
    /// Tokens consumed (dimension: `direction` = input|output|cached, and the
    /// EP14 cache categories cache_read|cache_write_5m|cache_write_1h|
    /// cache_write_default; `model`).
    Tokens,
    /// Distinct model usage (counter dimension: `model`).
    ModelRequests,
    /// Context-window occupancy percent (sample; dimensions: `role`, `project`).
    ContextOccupancy,
    /// Agent wait time in milliseconds (sample; dimension: `category` =
    /// model|proxy|input).
    AgentWaitMs,
    /// CPU time consumed, microseconds (sample; dimension: `command`).
    CpuTimeUs,
    /// I/O bytes (sample; dimension: `command`).
    IoBytes,
    /// I/O wait time, microseconds — only populated when `delayacct` sampling
    /// is available (see [`crate::cpu_io`]); otherwise absent.
    IoWaitUs,
    /// Non-idle (active) wall-clock duration of the session, milliseconds.
    NonIdleMs,
    /// Duration of a single turn, milliseconds (one sample per closed turn).
    TurnMs,
    /// Duration of a single idle interval, milliseconds.
    IdleMs,
    /// Human response latency to a feedback request, milliseconds.
    HumanResponseMs,
    /// A prevented-halt episode (M1 derivation; dimension: `kind`).
    PreventedHalt,
    /// Commits an Agent Harbor session created, deduplicated per session by
    /// `(repo_fingerprint, commit_sha)` (counter; dimensions:
    /// `repo_fingerprint`, `project_fingerprint`). Public-Telemetry-Badges.
    SessionCommits,
    /// Pull/merge requests a session opened or merged (counter; dimensions:
    /// `repo_fingerprint`, `state` = opened|merged).
    SessionPullRequests,
    /// Lines added by session-attributed commits (counter; dimension:
    /// `repo_fingerprint`).
    LinesAdded,
    /// Lines removed by session-attributed commits (counter; dimension:
    /// `repo_fingerprint`).
    LinesRemoved,
    /// Deep-research briefs a session completed (counter; dimension:
    /// `provider`).
    DeepResearchBriefs,
    /// A repository's tracked size at session end (sample, latest per repo;
    /// dimensions: `repo_fingerprint`, `field` = code_loc|doc_loc|tests).
    WorkspaceInventory,
}

impl Metric {
    /// The stable string discriminator used as the `metric` column value in the
    /// `analytics_counters` / `analytics_samples` SQL tables (see the
    /// `20260624000001_add_analytics_store` migration in `ah-local-db`). Kept in
    /// lock-step with the SQL projection so a `GROUP BY` on the SQL side and the
    /// [`crate::rollup`] module agree on metric identity.
    pub fn sql_key(&self) -> &'static str {
        match self {
            Metric::Tokens => "tokens",
            Metric::ModelRequests => "model_requests",
            Metric::ContextOccupancy => "context_occupancy",
            Metric::AgentWaitMs => "agent_wait_ms",
            Metric::CpuTimeUs => "cpu_time_us",
            Metric::IoBytes => "io_bytes",
            Metric::IoWaitUs => "io_wait_us",
            Metric::NonIdleMs => "non_idle_ms",
            Metric::TurnMs => "turn_ms",
            Metric::IdleMs => "idle_ms",
            Metric::HumanResponseMs => "human_response_ms",
            Metric::PreventedHalt => "prevented_halt",
            Metric::SessionCommits => "session_commits",
            Metric::SessionPullRequests => "session_pull_requests",
            Metric::LinesAdded => "lines_added",
            Metric::LinesRemoved => "lines_removed",
            Metric::DeepResearchBriefs => "deep_research_briefs",
            Metric::WorkspaceInventory => "workspace_inventory",
        }
    }
}

/// A summable scalar record. Rolls up by addition across the contained tier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Counter {
    pub scope: Scope,
    pub metric: Metric,
    /// Free-form dimension bucket, e.g. `model=claude-opus` or `leaf=proxy.rotation_limit`.
    /// Empty string when the metric has no dimension.
    pub bucket: String,
    pub value: u64,
}

/// A single time-series point. Rolls up by union/re-bucketing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplePoint {
    pub scope: Scope,
    pub metric: Metric,
    /// Free-form dimension bucket (e.g. `role=implementation`).
    pub bucket: String,
    /// Unix timestamp (seconds) of the sample.
    pub timestamp: u64,
    /// The observed value (units are metric-dependent; documented on [`Metric`]).
    pub value: f64,
}

/// In-memory typed analytics store. This is the landing pad the processor
/// writes into; it is deliberately backend-agnostic so the same records can be
/// persisted to the SQL tables (`analytics_counters` / `analytics_samples`) or
/// held in memory for a rollup query.
#[derive(Debug, Default, Clone)]
pub struct AnalyticsStore {
    counters: BTreeMap<(Scope, Metric, String), u64>,
    samples: Vec<SamplePoint>,
}

impl AnalyticsStore {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `delta` to the counter identified by `(scope, metric, bucket)`,
    /// upserting a new row when absent — the exact semantics of the
    /// `delegated_agent_outbound_counters` upsert.
    pub fn add_counter(
        &mut self,
        scope: Scope,
        metric: Metric,
        bucket: impl Into<String>,
        delta: u64,
    ) {
        let key = (scope, metric, bucket.into());
        *self.counters.entry(key).or_insert(0) += delta;
    }

    /// Move up to `delta` of the counter `(scope, metric, from_bucket)` to
    /// `(scope, metric, to_bucket)`: the total over the two buckets is
    /// unchanged. A count the source bucket does not hold is not moved (the
    /// counter never goes below zero), and a source bucket left at zero is
    /// removed, as if never counted. The prevented-halts derivation uses it
    /// when a refinement moves an episode it counted to another leaf.
    pub fn move_counter(
        &mut self,
        scope: Scope,
        metric: Metric,
        from_bucket: &str,
        to_bucket: impl Into<String>,
        delta: u64,
    ) {
        let from = (scope.clone(), metric.clone(), from_bucket.to_string());
        let Some(held) = self.counters.get_mut(&from) else {
            return;
        };
        let moved = (*held).min(delta);
        *held -= moved;
        if *held == 0 {
            self.counters.remove(&from);
        }
        if moved > 0 {
            *self.counters.entry((scope, metric, to_bucket.into())).or_insert(0) += moved;
        }
    }

    /// Append a time-series sample.
    pub fn add_sample(&mut self, point: SamplePoint) {
        self.samples.push(point);
    }

    /// Record a "latest value" sample: replace the sample already held for
    /// the same `(scope, metric, bucket)` when `point` is at least as recent,
    /// keep the held one when it is newer, and append when there is none. A
    /// metric written only through this holds one point per bucket — the
    /// current value of a level, such as a repository's tracked size, rather
    /// than a series.
    pub fn set_latest_sample(&mut self, point: SamplePoint) {
        match self.samples.iter_mut().find(|held| {
            held.scope == point.scope && held.metric == point.metric && held.bucket == point.bucket
        }) {
            Some(held) if held.timestamp <= point.timestamp => *held = point,
            Some(_) => {}
            None => self.samples.push(point),
        }
    }

    /// Read a single counter value (0 if absent).
    pub fn counter(&self, scope: &Scope, metric: &Metric, bucket: &str) -> u64 {
        self.counters
            .get(&(scope.clone(), metric.clone(), bucket.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// Iterate over all stored counters.
    pub fn counters(&self) -> impl Iterator<Item = Counter> + '_ {
        self.counters.iter().map(|((scope, metric, bucket), value)| Counter {
            scope: scope.clone(),
            metric: metric.clone(),
            bucket: bucket.clone(),
            value: *value,
        })
    }

    /// Iterate over all stored samples.
    pub fn samples(&self) -> impl Iterator<Item = &SamplePoint> {
        self.samples.iter()
    }

    /// Merge another store into this one (counters sum, samples concatenate).
    /// Used when combining per-session stores before a project/global rollup.
    pub fn merge(&mut self, other: AnalyticsStore) {
        for ((scope, metric, bucket), value) in other.counters {
            *self.counters.entry((scope, metric, bucket)).or_insert(0) += value;
        }
        self.samples.extend(other.samples);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_upsert_sums() {
        let mut store = AnalyticsStore::new();
        let scope = Scope::Session("s1".into());
        store.add_counter(scope.clone(), Metric::Tokens, "input", 100);
        store.add_counter(scope.clone(), Metric::Tokens, "input", 50);
        store.add_counter(scope.clone(), Metric::Tokens, "output", 20);
        assert_eq!(store.counter(&scope, &Metric::Tokens, "input"), 150);
        assert_eq!(store.counter(&scope, &Metric::Tokens, "output"), 20);
        assert_eq!(store.counter(&scope, &Metric::Tokens, "missing"), 0);
    }

    #[test]
    fn move_counter_keeps_the_total_and_never_goes_below_zero() {
        let mut store = AnalyticsStore::new();
        let scope = Scope::Session("s1".into());
        store.add_counter(scope.clone(), Metric::PreventedHalt, "leaf=a", 2);
        store.move_counter(scope.clone(), Metric::PreventedHalt, "leaf=a", "leaf=b", 1);
        assert_eq!(store.counter(&scope, &Metric::PreventedHalt, "leaf=a"), 1);
        assert_eq!(store.counter(&scope, &Metric::PreventedHalt, "leaf=b"), 1);
        // More than the bucket holds moves only what it holds, and the
        // emptied bucket is gone.
        store.move_counter(scope.clone(), Metric::PreventedHalt, "leaf=a", "leaf=b", 5);
        assert_eq!(store.counter(&scope, &Metric::PreventedHalt, "leaf=b"), 2);
        assert_eq!(store.counters().count(), 1);
        // A bucket never counted moves nothing.
        store.move_counter(
            scope.clone(),
            Metric::PreventedHalt,
            "leaf=none",
            "leaf=c",
            1,
        );
        assert_eq!(store.counter(&scope, &Metric::PreventedHalt, "leaf=c"), 0);
    }

    #[test]
    fn merge_sums_counters_and_concats_samples() {
        let mut a = AnalyticsStore::new();
        a.add_counter(Scope::Session("s1".into()), Metric::ModelRequests, "m", 1);
        a.add_sample(SamplePoint {
            scope: Scope::Session("s1".into()),
            metric: Metric::ContextOccupancy,
            bucket: "role=research".into(),
            timestamp: 10,
            value: 0.5,
        });
        let mut b = AnalyticsStore::new();
        b.add_counter(Scope::Session("s1".into()), Metric::ModelRequests, "m", 2);
        a.merge(b);
        assert_eq!(
            a.counter(&Scope::Session("s1".into()), &Metric::ModelRequests, "m"),
            3
        );
        assert_eq!(a.samples().count(), 1);
    }
}
