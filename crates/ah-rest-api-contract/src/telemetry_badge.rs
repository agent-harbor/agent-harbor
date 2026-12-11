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
//! - [`BadgeObservationsRequest`]: `POST /api/v1/user/badge-observations`
//!   (§ "HTTP Endpoints & Caching Contract", item 4), the session-less merge
//!   observations a daemon's periodic detector delivers to the server that
//!   holds the user's badge ledger ([`BadgeMergeObservation`]).
//!
//! **Privacy.** The public shape carries aggregates only: no repository or
//! project name or fingerprint, commit id, message digest, patch id, session
//! id or organization id (§ "Privacy & Redaction Rules", items 3 and 4).
//! Organization ids appear only in the owner's own settings response.

use crate::{BadgeForgeKind, BadgeMergeEvidence};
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
    /// The user had sessions in it and is no longer a member of it. Its
    /// sessions still feed the badge unless it opted out or the user hid it
    /// (§ "Badge Scope Across Organizations"). Only the hosted plane knows
    /// memberships; elsewhere it is `false`. Absent from an older server's
    /// answer, which reads as `false`.
    #[serde(default)]
    pub former_member: bool,
}

/// An organization's badge setting (`GET` / `PUT
/// /api/v1/org/telemetry-badge-settings`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrgTelemetryBadgeSettings {
    /// None of the organization's sessions feeds any user's badge.
    pub badges_opt_out: bool,
}

/// The most observations one `POST /api/v1/user/badge-observations` carries
/// (§ "HTTP Endpoints & Caching Contract", item 4).
pub const MAX_BADGE_OBSERVATIONS: usize = 256;

/// The largest `POST /api/v1/user/badge-observations` body, in bytes. An
/// observation serializes to about 230 to 275 bytes (a 40 or 64 character
/// head, the request number's digits), so 256 of them do not always fit: a
/// sender splits a list by this limit as well as by
/// [`MAX_BADGE_OBSERVATIONS`].
pub const MAX_BADGE_OBSERVATIONS_BODY_BYTES: usize = 64 * 1024;

/// A merge the periodic detector observed in Git, recorded in no session
/// (`specs/Public-Telemetry-Badges.md` §2 item 2, "Session-less merge
/// observations"): the fields of `SessionPullRequestMergeObserved` without
/// `session_id`. Blinded fields only: no URL, repository, branch or remote
/// name and no patch id. Unknown fields are refused.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct BadgeMergeObservation {
    /// The request's repository fingerprint: 64 lowercase hex characters.
    pub repo_fingerprint: String,
    /// The request's forge.
    pub forge_kind: BadgeForgeKind,
    /// The request's number (never 0).
    pub pr_number: u64,
    /// The head commit checked: 40 or 64 lowercase hex characters.
    pub head_sha: String,
    /// Which check showed the merge.
    pub evidence: BadgeMergeEvidence,
    /// When the fetch round that showed the merge confirmed it, Unix
    /// seconds.
    pub timestamp: u64,
}

impl BadgeMergeObservation {
    /// Why this observation is malformed, `None` when it is well formed: a
    /// fingerprint that is not 64 lowercase hex characters, a head that is
    /// not 40 or 64, or request number 0.
    pub fn malformed(&self) -> Option<&'static str> {
        if !is_lower_hex(&self.repo_fingerprint, &[64]) {
            return Some("repo_fingerprint must be 64 lowercase hex characters");
        }
        if !is_lower_hex(&self.head_sha, &[40, 64]) {
            return Some("head_sha must be 40 or 64 lowercase hex characters");
        }
        if self.pr_number == 0 {
            return Some("pr_number must not be 0");
        }
        None
    }
}

/// Whether `value` is lowercase hex of one of `lengths`.
fn is_lower_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The body of `POST /api/v1/user/badge-observations`: at most
/// [`MAX_BADGE_OBSERVATIONS`] observations in at most
/// [`MAX_BADGE_OBSERVATIONS_BODY_BYTES`]. The answer is `204 No Content`
/// whether or not any of the caller's rows changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct BadgeObservationsRequest {
    /// The observations.
    pub observations: Vec<BadgeMergeObservation>,
}

#[cfg(test)]
mod badge_observation_tests {
    use super::*;

    fn observation() -> BadgeMergeObservation {
        BadgeMergeObservation {
            repo_fingerprint: "a".repeat(64),
            forge_kind: BadgeForgeKind::Github,
            pr_number: 3,
            head_sha: "b".repeat(40),
            evidence: BadgeMergeEvidence::CombinedPatchId,
            timestamp: 1_800_000_000,
        }
    }

    #[test]
    fn observations_are_validated_and_refuse_unknown_fields() {
        assert_eq!(observation().malformed(), None);
        let sha256_head = BadgeMergeObservation {
            head_sha: "c".repeat(64),
            ..observation()
        };
        assert_eq!(sha256_head.malformed(), None);
        for bad in [
            BadgeMergeObservation {
                repo_fingerprint: "A".repeat(64),
                ..observation()
            },
            BadgeMergeObservation {
                repo_fingerprint: "a".repeat(63),
                ..observation()
            },
            BadgeMergeObservation {
                head_sha: "b".repeat(41),
                ..observation()
            },
            BadgeMergeObservation {
                head_sha: "HEAD".into(),
                ..observation()
            },
            BadgeMergeObservation {
                pr_number: 0,
                ..observation()
            },
        ] {
            assert!(bad.malformed().is_some(), "{bad:?}");
        }
        let json = serde_json::to_value(BadgeObservationsRequest {
            observations: vec![observation()],
        })
        .expect("json");
        assert_eq!(
            json["observations"][0]["evidence"], "combined_patch_id",
            "{json}"
        );
        let mut extra = json.clone();
        extra["observations"][0]["branch"] = "main".into();
        assert!(serde_json::from_value::<BadgeObservationsRequest>(extra).is_err());
        let mut outer = json;
        outer["remote"] = "origin".into();
        assert!(serde_json::from_value::<BadgeObservationsRequest>(outer).is_err());
    }
}
