// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Wire shapes of the public telemetry badge endpoints
//! (`specs/Public-Telemetry-Badges.md` § "HTTP Endpoints & Caching Contract").
//!
//! - [`TelemetryBadgeJson`]: `GET /api/v1/users/{handle}/telemetry-badge.json`,
//!   the numbers the SVG badge shows, under the same default-off gate and
//!   per-category redaction. A category the user keeps private is `null`,
//!   never `0`, so a reader can tell "hidden" from "none".
//! - [`TelemetryBadgeConfigResponse`]: `GET` and `PUT
//!   /api/v1/user/telemetry-badge-config`, the signed-in user's settings
//!   with their revision and the included-organizations list.
//! - [`OrgTelemetryBadgeSettings`]: `GET` and `PUT
//!   /api/v1/org/telemetry-badge-settings`, an organization's badge opt-out.
//!
//! **Privacy.** The public shape carries aggregates only: no repository or
//! project name or fingerprint, commit id, message digest, patch id, session
//! id or organization id (§ "Privacy & Redaction Rules", items 3 and 4).
//! Organization ids appear only in the owner's own settings response.

use ah_domain_types::telemetry_badge::{BadgeWindow, TelemetryBadgeConfig};
use serde::{Deserialize, Serialize};

/// The version of the public badge shapes (the JSON and the SVG layout), an
/// input of every badge `ETag`.
pub const TELEMETRY_BADGE_SCHEMA_VERSION: u32 = 1;

/// The public badge numbers (`telemetry-badge.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeJson {
    /// [`TELEMETRY_BADGE_SCHEMA_VERSION`].
    pub schema_version: u32,
    /// The badge's handle.
    pub handle: String,
    /// The window the badge highlights when its URL names none.
    pub default_window: BadgeWindow,
    /// The instant every window ends at (the start of the 5-minute bucket
    /// the rollup was materialized in), Unix seconds.
    pub evaluated_at: u64,
    /// Distinct projects with an attributed commit in 90 days; `null` when
    /// private (`expose_project_and_repo_counts`).
    pub active_projects: Option<u64>,
    /// Distinct repositories active in 90 days; `null` when private.
    pub active_repos: Option<u64>,
    /// The three rolling windows.
    pub windows: TelemetryBadgeWindowsJson,
    /// Tracked size over the 90-day retention window; `null` when private
    /// (`expose_codebase_totals`).
    pub codebase: Option<TelemetryBadgeCodebaseJson>,
}

/// The three rolling windows of a [`TelemetryBadgeJson`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeWindowsJson {
    /// `[now - 7 days, now]`.
    #[serde(rename = "7d")]
    pub days_7: TelemetryBadgeWindowJson,
    /// `[now - 30 days, now]`.
    #[serde(rename = "30d")]
    pub days_30: TelemetryBadgeWindowJson,
    /// `[now - 90 days, now]`.
    #[serde(rename = "90d")]
    pub days_90: TelemetryBadgeWindowJson,
}

/// One window's numbers. Every field is `null` when its category is private.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeWindowJson {
    /// Total LLM tokens (`expose_token_counts`).
    pub tokens_total: Option<u64>,
    /// Cached tokens (`expose_token_breakdown` with `expose_token_counts`).
    pub tokens_cached: Option<u64>,
    /// Input tokens (as `tokens_cached`).
    pub tokens_input: Option<u64>,
    /// Output tokens (as `tokens_cached`).
    pub tokens_output: Option<u64>,
    /// Agent families (`expose_agent_families`).
    pub agent_families: Option<Vec<String>>,
    /// Completed and active session runs (`expose_autonomous_sessions`).
    pub autonomous_sessions: Option<u64>,
    /// Anti-halting recoveries (`expose_prevented_halts`).
    pub prevented_halts: Option<u64>,
    /// Deep-research briefs (`expose_deep_research`).
    pub deep_research_briefs: Option<u64>,
    /// Their providers (`expose_deep_research`).
    pub deep_research_providers: Option<Vec<String>>,
    /// Commits (`expose_git_throughput`).
    pub commits: Option<u64>,
    /// Lines the commits added (`expose_git_throughput`).
    pub lines_added: Option<u64>,
    /// Lines the commits removed (`expose_git_throughput`).
    pub lines_removed: Option<u64>,
    /// Requests opened (`expose_git_throughput`).
    pub pull_requests_opened: Option<u64>,
    /// Requests merged (`expose_git_throughput`).
    pub pull_requests_merged: Option<u64>,
}

/// Tracked code, documentation and tests (Card 8). The test total is the
/// pair `tests` / `tests_partial`; both are absent when it is unknown (no
/// repository reported a count), and `tests` is never `0` for an unknown
/// total (§ "Tracked Code & Tests").
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeCodebaseJson {
    /// Tracked code lines.
    pub code_loc: u64,
    /// Tracked documentation lines.
    pub doc_loc: u64,
    /// The summed test count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<u64>,
    /// `true` when some counted repository reported no count (the total is
    /// a lower bound).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests_partial: Option<bool>,
}

/// The signed-in user's badge settings (`GET` / `PUT
/// /api/v1/user/telemetry-badge-config`). A `PUT` body is a
/// [`TelemetryBadgeConfig`], which this shape flattens; `revision` and
/// `organizations` in a `PUT` body are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeConfigResponse {
    /// The settings.
    #[serde(flatten)]
    pub config: TelemetryBadgeConfig,
    /// The save count: 0 for a user who never saved.
    pub revision: i64,
    /// The included-organizations list (§ "Badge Scope Across
    /// Organizations"), sorted by id. Private to the user.
    pub organizations: Vec<TelemetryBadgeOrganization>,
    /// The server's public origin (`public_base_url`, else the hosted
    /// canonical origin) with its scheme and without a trailing `/`, or
    /// `None` when neither is configured: the origin the embed snippet's
    /// badge URLs name (§ "Embed Snippet"), so a client that reached the
    /// server at another address (a loopback port, a private name) still
    /// prints the address the badge is published at. Absent from an older
    /// server's answer.
    #[serde(default)]
    pub public_origin: Option<String>,
}

/// One organization of the included-organizations list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBadgeOrganization {
    /// The organization.
    pub org_id: String,
    /// Its sessions feed the user's badge (neither hidden nor opted out).
    pub included: bool,
    /// The user hid it (`hidden_org_ids`).
    pub hidden: bool,
    /// The organization opted out of badges; the user cannot show it.
    pub opted_out: bool,
}

/// An organization's badge setting (`GET` / `PUT
/// /api/v1/org/telemetry-badge-settings`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgTelemetryBadgeSettings {
    /// None of the organization's sessions feeds any user's badge.
    pub badges_opt_out: bool,
}
