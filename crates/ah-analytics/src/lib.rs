// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-analytics foundation (Session-Analytics **M0**).
//!
//! This crate is the greenfield analytics substrate specified by
//! `specs/Session-Analytics.md` and the M0 section of
//! `milestones/Session-Analytics.milestones.org`. It provides:
//!
//! - [`store`] — a typed sample/counter store mirroring the
//!   `delegated_agent_outbound_counters` precedent, with session/project/global
//!   tiers computed as rollups (never stored twice).
//! - [`processor`] — a **generic** event-stream metric processor that derives
//!   counters/series from recorded [`ah_rest_api_contract::SessionEvent`]s. The
//!   prevented-halts metric (M1) is one derivation on this processor, not a
//!   special case.
//! - [`activity`] — the Session Activity Model (idle/non-idle/turn) built on the
//!   Session-Lifecycle M3 events, treating a Manager-resolved question as
//!   keeping the session non-idle.
//! - [`rollup`] — session → project → global rollups (counters sum, series
//!   re-bucket) and the activity averages (non-idle / turn / idle).
//! - [`cpu_io`] — CPU-time vs. I/O ratio from the anti-halting resource sampler
//!   (`ah_hang_diag::ProgressSample`), CPU-vs-bytes by default and
//!   CPU-vs-wait-seconds where `delayacct` is available.
//! - [`wait_time`] — agent wait time decomposed into model-wait vs proxy-wait
//!   from captured request start/latency + structured proxy wait durations.
//! - [`badge`] — public-telemetry-badge derivations: session-attributed Git
//!   throughput (commits, PRs, LOC, workspace inventory) and deep research. The
//!   per-user badge rollup over the cross-session ledger lives in
//!   [`user_rollup`].
//! - [`feedback`] — human response time to feedback requests (per-request
//!   latency + response rate, excluding Manager-resolved and non-responses).
//!
//! - `otel` (feature `otel`) — the OpenTelemetry bridge: the derivations above exported as
//!   OTLP metrics (`ah.prevented_halts.count`, `gen_ai.client.token.usage`,
//!   `ah.llm.cost.usd`, `ah.session.cpu.utilization`, `ah.session.io.bytes`)
//!   and the session span's cumulative `ah.anti_halting.recoveries`.
//! - [`pipeline`] — the recorder → store plumbing: it decodes the durable
//!   `session_events` log rows back into typed events and replays them through
//!   the processor and the activity model into the store.
//!
//! The SQL projection of the store — the `analytics_counters` /
//! `analytics_samples` tables added by the `20260624000001_add_analytics_store`
//! migration, and the indexed `role` / `project_id` columns added by
//! `20260624000002_add_session_role_project` — lives in `ah-local-db`; this
//! crate is the pure typed model + derivation logic those layers read/write.
//! [`store::Metric::sql_key`] / [`store::Scope::tier`] keep the two in
//! lock-step.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used)]

pub mod activity;
pub mod badge;
pub mod cost;
pub mod cpu_io;
pub mod feedback;
#[cfg(feature = "otel")]
pub mod otel;
pub mod pipeline;
pub mod prevented_halts;
pub mod processor;
pub mod rollup;
pub mod store;
pub mod user_rollup;
pub mod views;
pub mod wait_time;

/// Errors surfaced by the analytics layer.
#[derive(Debug, thiserror::Error)]
pub enum AnalyticsError {
    /// A serialization failure while (de)serializing a stored record.
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

pub use activity::{Interval, SessionActivity, reconstruct};
pub use badge::{
    BadgeObservations, BadgeOpenPullRequest, BadgePullRequestBase, DeepResearchDerivation,
    GitThroughputDerivation, ledger_observations, open_pull_requests,
};
pub use cost::{
    AccountCostReport, AvoidableMiss, RequestCostReport, SessionCostReport, session_cost_report,
};
pub use cpu_io::{CpuIoRatio, IoBasis, ratio_between, ratio_from_delta};
pub use feedback::{FeedbackRecord, FeedbackStatus, HumanResponseSummary, summarize};
#[cfg(feature = "otel")]
pub use otel::{ResourceSample, SessionMetricLabels, SessionMetricsBridge};
pub use pipeline::{
    RecordedEvent, SessionAnalyticsFold, decode_events, ingest_recorded, ingest_session,
    session_analytics_processor,
};
#[cfg(feature = "otel")]
pub use prevented_halts::PreventedHaltsExporter;
pub use prevented_halts::{
    FoldedEpisode, PreventedHaltEpisodes, PreventedHaltsDerivation, SessionPreventedHalts, Sighting,
};
pub use processor::{Derivation, MetricProcessor, SessionContext};
pub use rollup::{
    ActivityAverages, ActivityRollup, ProjectMembership, average_activity, roll_up,
    roll_up_activity,
};
pub use store::{AnalyticsStore, Counter, Metric, SamplePoint, Scope};
pub use user_rollup::{
    BADGE_ROLLUP_BUCKET_SECS, BadgeSessionInput, BadgeSessionRunState, BadgeTestTotal,
    BadgeWindowTotals, CodebaseTotals, GitThroughputTotals, PublicBadgeRollup, PublicBadgeWindow,
    PublicCodebaseTotals, TokenTotals, UserActivityRollup, UserBadgeRollup, UserMembership,
    UserOrgMembership, UserResponseRollup, UserTokenRollup, badge_rollup_bucket_start,
    compute_user_badge_rollup, global_token_totals, public_badge_rollup, roll_up_activity_by_user,
    roll_up_response_time_by_user, roll_up_tokens_by_user, user_token_totals,
};
pub use views::{
    ActivitySection, AnalyticsView, CpuIoSection, DEFAULT_HEATMAP_BUCKET_SECS, HeatmapCell,
    HeatmapSection, HumanResponseSection, LabeledCount, PreventedHaltsSection, ProcessResourceRow,
    SnapshotFootprintInput, TokensSection, WaitTimeSection, build_view, build_view_with_bucket,
};
pub use wait_time::{RequestTiming, WaitBreakdown, decompose, totals};
