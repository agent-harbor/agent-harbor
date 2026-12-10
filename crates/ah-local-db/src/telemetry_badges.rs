// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public telemetry badge storage (`specs/Public-Telemetry-Badges.md`).
//!
//! Backs the four tables of the `20261105000100_telemetry_badges` migration:
//!
//! - [`TelemetryBadgeConfigStore`] — `user_telemetry_badge_configs`, a user's
//!   badge settings. A user without a row has
//!   [`TelemetryBadgeConfig::default`]: disabled, every category hidden.
//!   Saving settings drops the user's materialized rollup in the same
//!   transaction, so a change is never served under the old settings
//!   (§ "Rate Limiting & Pre-Computed Materialization": "invalidated when the
//!   user updates `TelemetryBadgeConfig`").
//! - [`BadgeLedgerStore`] — `badge_attributed_commits` and
//!   `badge_attributed_prs`, the per-user deduplication ledger (§ "Commit & PR
//!   Deduplication Ledger"). However many sessions record a commit, the user's
//!   ledger counts it once: by commit id, and by blinded patch id, so a
//!   commit rebased or cherry-picked within its repository moves its row to
//!   the new id instead of adding a second one, and its lines are never
//!   counted twice. Each row also keeps the private digest of its commit's
//!   message (migration `20261113000300_telemetry_badge_message_digest`), by
//!   which the rollup counts a row without a patch id once with another row
//!   of its repository ([`ah_domain_types::telemetry_badge::fold_message_duplicates`]).
//! - [`BadgeUserRollupStore`] — `badge_user_rollups`, the materialized rollup
//!   one 5-minute bucket serves.
//! - [`BadgeOrgSettingsStore`] — `org_telemetry_badge_settings`, whether an
//!   organization opted out of badges (§ "Badge Scope Across
//!   Organizations"). Changing it drops every materialized rollup in the same
//!   transaction.
//!
//! A badge is one user's across every organization their sessions ran in.
//! Beside each deduplicated row the ledger keeps one observation per
//! observing organization (`badge_commit_org_observations`,
//! `badge_pr_org_observations`, migration
//! `20261204000200_telemetry_badge_org_observations`): when that organization
//! first observed the row and, for a commit, the line counts it observed.
//! The ledger writes never decide which organization a row counts under;
//! [`BadgeLedgerStore::counted_commits`] and
//! [`BadgeLedgerStore::counted_pull_requests`] choose it at materialization,
//! from the organizations that currently feed the badge (§2 "Organization of
//! a row"). A row's own `org_id` (migration
//! `20261107000400_telemetry_badge_orgs`) is the organization of its first
//! recorded observation, kept for the builds that predate the observations.
//!
//! [`BadgeOwnerOrgStore`] — `badge_owner_orgs` (migration
//! `20261204000300_telemetry_badge_owner_orgs`), the owner-scoped projection
//! of the organizations an owner has had a session in while a member of
//! them. The hosted badge service reads the owner's sessions in each of them,
//! so a former member's sessions keep feeding their badge (§ "Badge Scope
//! Across Organizations"). Its rows are never deleted.
//!
//! **Hosted posture.** On the hosted plane these eight relations are class B
//! of `specs/Hosted-Tenant-Isolation.md`: the request login holds nothing on
//! them, and only the badge service role ([`hosted_badge_service_role`])
//! reaches them, through a pool whose connections assume that role
//! ([`connect_badge_service_pool`]).
//!
//! Every write is a single statement whose own predicate decides the
//! outcome, so two replicas ingesting the same sessions at once still leave
//! one row per commit; a write that loses a uniqueness race is retried from
//! the top, where it then finds the row the winner wrote.
//!
//! The queries are portable across SQLite and PostgreSQL
//! ([`crate::dialect::portable`]). Fingerprints stored here are private
//! ([`ah_domain_types::telemetry_badge`]).

use ah_domain_types::telemetry_badge::{
    BadgeCommitObservation, BadgeForgeMerge, BadgeLedgerCommit, BadgeLedgerPullRequest,
    BadgeOrgExclusions, BadgePullRequestAction, BadgePullRequestObservation,
    BadgePullRequestStatus, BadgeSessionLessMerge, BadgeTheme, BadgeWindow, TelemetryBadgeConfig,
    TelemetryBadgeVisibility,
};
use sha2::{Digest, Sha256};
use sqlx::{AnyPool, Row};
use std::collections::HashMap;

use crate::branch_workspaces::is_unique_violation;
use crate::db_time::{db_now, db_now_conn};
use crate::dialect::{portable, portable_conn};
use crate::{Error, Result};

/// How many times a ledger write that lost a uniqueness race is retried.
/// The loser's retry finds the winner's row, so one retry suffices; the
/// bound only stops a defect from looping.
const LEDGER_WRITE_ATTEMPTS: usize = 3;

/// Encode a count for an INTEGER / bigint column.
fn to_i64(value: u64, what: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::generic(format!("{what} {value} exceeds i64")))
}

/// Decode a non-negative INTEGER / bigint column.
fn to_u64(value: i64, what: &str) -> Result<u64> {
    u64::try_from(value).map_err(|_| Error::generic(format!("negative {what} {value}")))
}

/// The hosted badge service role (`specs/Hosted-Tenant-Isolation.md`, class
/// B) of the deployment whose request role is `request_role`: the only
/// principal that reaches the badge relations ([`HOSTED_BADGE_RELATIONS`]).
/// It is a NOLOGIN role the request login may `SET ROLE` to but does not
/// inherit, so a request statement that does not assume it explicitly holds
/// nothing on those relations. Production (`ah_request`) uses
/// `ah_badge_service`; an isolated test fixture's request role gets its own
/// derived name, as the delivery worker's and the gateway's do.
pub fn hosted_badge_service_role(request_role: &str) -> Result<String> {
    if request_role.is_empty()
        || !request_role.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(Error::generic(
            "request role must be a non-empty ASCII SQL identifier",
        ));
    }
    if request_role == "ah_request" {
        return Ok("ah_badge_service".to_string());
    }
    let digest = format!("{:x}", Sha256::digest(request_role.as_bytes()));
    Ok(format!("ah_badge_service_{}", &digest[..16]))
}

/// The badge service role's policy on every badge relation: all commands,
/// scoped to that role, `USING (true) WITH CHECK (true)`. The service reads
/// across users (a public badge names a handle, not a signed user) and across
/// organizations (one user's badge spans them), so no signed context can
/// bound it; the role is the boundary.
pub const HOSTED_BADGE_SERVICE_POLICY: &str = "ah_badge_service";

/// How a badge relation is scoped, which decides the forced floor it carries
/// under the badge service's policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostedBadgeScope {
    /// Keyed by user alone: the forced user floor (`ah_user_isolation`).
    User,
    /// Carries `org_id`: the forced tenant floor (`ah_tenant_isolation`).
    Org,
}

/// One relation the badge service owns on the hosted plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostedBadgeRelation {
    /// The relation.
    pub table: &'static str,
    /// Its floor.
    pub scope: HostedBadgeScope,
    /// The badge service role's exact table privileges.
    pub service_privileges: &'static str,
}

/// The badge relations (class B): the four of the badge milestone M2, the
/// organization opt-out, the per-organization observations behind each
/// ledger row (badge milestone M8), and the organizations each owner has had
/// a session in (badge milestone M9). The request login holds nothing on any
/// of them.
pub const HOSTED_BADGE_RELATIONS: [HostedBadgeRelation; 8] = [
    HostedBadgeRelation {
        table: "badge_attributed_commits",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT, UPDATE, DELETE",
    },
    HostedBadgeRelation {
        table: "badge_attributed_prs",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT, UPDATE",
    },
    HostedBadgeRelation {
        table: "badge_commit_org_observations",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT, UPDATE",
    },
    HostedBadgeRelation {
        table: "badge_pr_org_observations",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT, UPDATE",
    },
    // Insert-only: a row records when the organization was first seen and is
    // never changed or deleted, so a former member keeps it.
    HostedBadgeRelation {
        table: "badge_owner_orgs",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT",
    },
    HostedBadgeRelation {
        table: "badge_user_rollups",
        scope: HostedBadgeScope::User,
        service_privileges: "SELECT, INSERT, UPDATE, DELETE",
    },
    HostedBadgeRelation {
        table: "org_telemetry_badge_settings",
        scope: HostedBadgeScope::Org,
        service_privileges: "SELECT, INSERT, UPDATE",
    },
    HostedBadgeRelation {
        table: "user_telemetry_badge_configs",
        scope: HostedBadgeScope::User,
        service_privileges: "SELECT, INSERT, UPDATE",
    },
];

/// Open the badge service's own pool on the hosted plane: connections of the
/// request login (`database_url`) that assume `badge_role`
/// ([`hosted_badge_service_role`]) as soon as they connect, so every badge
/// store opened over the pool runs as the badge service and nothing else in
/// the process does. The stores in this module take the returned pool where
/// a local deployment passes its one database pool.
pub async fn connect_badge_service_pool(
    database_url: &str,
    badge_role: &str,
    max_connections: u32,
) -> Result<AnyPool> {
    // The role is interpolated into `SET ROLE`: accept a plain identifier
    // only, as every derived role name is.
    if badge_role.is_empty()
        || !badge_role.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(Error::generic(
            "badge service role must be a non-empty ASCII SQL identifier",
        ));
    }
    crate::connection::ensure_drivers_installed();
    let set_role = format!("SET ROLE {badge_role}");
    let pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(max_connections.max(1))
        .after_connect(move |connection, _meta| {
            let set_role = set_role.clone();
            Box::pin(async move {
                sqlx::query(&set_role).execute(connection).await?;
                Ok(())
            })
        })
        .connect(database_url)
        .await?;
    Ok(pool)
}

/// A user's saved settings and the revision they were saved under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTelemetryBadgeConfig {
    /// The settings ([`TelemetryBadgeConfig::default`] when never saved).
    pub config: TelemetryBadgeConfig,
    /// The save count: 0 for a user who never saved, then 1, 2, …
    pub revision: i64,
}

const CONFIG_COLUMNS: &str = "enabled, handle, default_window, default_theme, \
     require_forge_verified_commits, expose_project_and_repo_counts, expose_token_counts, \
     expose_token_breakdown, expose_agent_families, expose_autonomous_sessions, \
     expose_prevented_halts, expose_deep_research, expose_git_throughput, \
     expose_codebase_totals, hidden_org_ids, revision";

/// Read / save operations over `user_telemetry_badge_configs`.
pub struct TelemetryBadgeConfigStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> TelemetryBadgeConfigStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// The settings of `user_id`: the saved ones, or the default (disabled,
    /// everything hidden, revision 0) when the user never saved any.
    pub async fn get(&self, user_id: &str) -> Result<StoredTelemetryBadgeConfig> {
        let sql = portable(
            self.pool,
            &format!("SELECT {CONFIG_COLUMNS} FROM user_telemetry_badge_configs WHERE user_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(user_id).fetch_optional(self.pool).await?;
        match row {
            Some(row) => decode_config(&row),
            None => Ok(StoredTelemetryBadgeConfig {
                config: TelemetryBadgeConfig::default(),
                revision: 0,
            }),
        }
    }

    /// The user whose saved settings name `handle`, if any. A handle matches
    /// exactly; whether the badge is enabled is the caller's to check.
    pub async fn user_for_handle(&self, handle: &str) -> Result<Option<String>> {
        let sql = portable(
            self.pool,
            "SELECT user_id FROM user_telemetry_badge_configs WHERE handle = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(handle).fetch_optional(self.pool).await?;
        Ok(row.map(|row| row.try_get("user_id")).transpose()?)
    }

    /// Save `config` as `user_id`'s settings and drop the user's materialized
    /// rollup, in one transaction: the next read recomputes the rollup under
    /// the new settings. Returns the new revision.
    ///
    /// A handle another user already holds is refused with
    /// [`Error::Conflict`], and nothing is written.
    pub async fn save(&self, user_id: &str, config: &TelemetryBadgeConfig) -> Result<i64> {
        if user_id.trim().is_empty() {
            return Err(Error::generic("telemetry badge settings need a user"));
        }
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let visibility = &config.visibility;
        // The upsert is the transaction's first write, so a SQLite writer
        // holds the write lock before the invalidation below.
        let sql = portable_conn(
            &mut tx,
            r#"
            INSERT INTO user_telemetry_badge_configs (
                user_id, enabled, handle, default_window, default_theme,
                require_forge_verified_commits, expose_project_and_repo_counts,
                expose_token_counts, expose_token_breakdown, expose_agent_families,
                expose_autonomous_sessions, expose_prevented_halts, expose_deep_research,
                expose_git_throughput, expose_codebase_totals, hidden_org_ids, revision,
                updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
            ON CONFLICT (user_id) DO UPDATE SET
                enabled = excluded.enabled,
                handle = excluded.handle,
                default_window = excluded.default_window,
                default_theme = excluded.default_theme,
                require_forge_verified_commits = excluded.require_forge_verified_commits,
                expose_project_and_repo_counts = excluded.expose_project_and_repo_counts,
                expose_token_counts = excluded.expose_token_counts,
                expose_token_breakdown = excluded.expose_token_breakdown,
                expose_agent_families = excluded.expose_agent_families,
                expose_autonomous_sessions = excluded.expose_autonomous_sessions,
                expose_prevented_halts = excluded.expose_prevented_halts,
                expose_deep_research = excluded.expose_deep_research,
                expose_git_throughput = excluded.expose_git_throughput,
                expose_codebase_totals = excluded.expose_codebase_totals,
                hidden_org_ids = excluded.hidden_org_ids,
                revision = user_telemetry_badge_configs.revision + 1,
                updated_at = excluded.updated_at
            RETURNING revision
            "#,
        );
        let flag = |value: bool| i64::from(value);
        let hidden_org_ids = serde_json::to_string(&config.normalized_hidden_org_ids())
            .map_err(|error| Error::generic(format!("hidden organizations: {error}")))?;
        let saved = sqlx::query(&sql)
            .bind(user_id)
            .bind(flag(config.enabled))
            .bind(config.handle.as_deref())
            .bind(config.default_window.as_str())
            .bind(config.default_theme.as_str())
            .bind(flag(config.require_forge_verified_commits))
            .bind(flag(visibility.expose_project_and_repo_counts))
            .bind(flag(visibility.expose_token_counts))
            .bind(flag(visibility.expose_token_breakdown))
            .bind(flag(visibility.expose_agent_families))
            .bind(flag(visibility.expose_autonomous_sessions))
            .bind(flag(visibility.expose_prevented_halts))
            .bind(flag(visibility.expose_deep_research))
            .bind(flag(visibility.expose_git_throughput))
            .bind(flag(visibility.expose_codebase_totals))
            .bind(&hidden_org_ids)
            .bind(&now)
            .fetch_one(&mut *tx)
            .await;
        let revision: i64 = match saved {
            Ok(row) => row.try_get("revision")?,
            Err(error) if is_unique_violation(&error) => {
                return Err(Error::Conflict(
                    "that telemetry badge handle is taken".to_string(),
                ));
            }
            Err(error) => return Err(error.into()),
        };
        BadgeUserRollupStore::invalidate_on(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(revision)
    }
}

fn decode_config(row: &sqlx::any::AnyRow) -> Result<StoredTelemetryBadgeConfig> {
    let flag = |column: &str| -> Result<bool> { Ok(row.try_get::<i64, _>(column)? != 0) };
    let window: String = row.try_get("default_window")?;
    let theme: String = row.try_get("default_theme")?;
    let hidden: String = row.try_get("hidden_org_ids")?;
    let hidden_org_ids: Vec<String> = serde_json::from_str(&hidden)
        .map_err(|error| Error::generic(format!("hidden organizations {hidden}: {error}")))?;
    Ok(StoredTelemetryBadgeConfig {
        config: TelemetryBadgeConfig {
            enabled: flag("enabled")?,
            handle: row.try_get("handle")?,
            default_window: BadgeWindow::parse(&window)
                .ok_or_else(|| Error::generic(format!("unknown badge window {window}")))?,
            default_theme: BadgeTheme::parse(&theme)
                .ok_or_else(|| Error::generic(format!("unknown badge theme {theme}")))?,
            require_forge_verified_commits: flag("require_forge_verified_commits")?,
            visibility: TelemetryBadgeVisibility {
                expose_project_and_repo_counts: flag("expose_project_and_repo_counts")?,
                expose_token_counts: flag("expose_token_counts")?,
                expose_token_breakdown: flag("expose_token_breakdown")?,
                expose_agent_families: flag("expose_agent_families")?,
                expose_autonomous_sessions: flag("expose_autonomous_sessions")?,
                expose_prevented_halts: flag("expose_prevented_halts")?,
                expose_deep_research: flag("expose_deep_research")?,
                expose_git_throughput: flag("expose_git_throughput")?,
                expose_codebase_totals: flag("expose_codebase_totals")?,
            },
            hidden_org_ids,
        },
        revision: row.try_get("revision")?,
    })
}

/// What recording one commit observation did to the user's ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitLedgerOutcome {
    /// A new commit: it now counts, with its lines.
    Counted,
    /// The ledger already had this commit id; nothing more counts.
    SameCommit,
    /// The ledger already had this change under another commit id (a rebase
    /// or cherry-pick in the same repository); nothing more counts, and the
    /// row now names the more recently observed id.
    SameChange,
}

/// What recording one request observation did to the user's ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestLedgerOutcome {
    /// The request was opened or merged: its row exists and carries the
    /// observation (a repeat changes nothing that counts).
    Recorded,
    /// An `updated` observation refreshed the head of a request the ledger
    /// already has.
    HeadUpdated,
    /// A merge observed in Git marked the observer's row of the request
    /// merged (or moved its merge time earlier).
    MergeObserved,
    /// An `updated` observation of a request no session opened or merged:
    /// the ledger admits no request on an update alone. Likewise a merge
    /// observed in Git that changes nothing: the observer has no row of the
    /// request, the observed head is not one their sessions produced or saw
    /// on it, or the row already says merged no later than the observation.
    Ignored,
}

const COMMIT_COLUMNS: &str = "org_id, repo_fingerprint, project_fingerprint, commit_sha, \
     patch_id_sha256, message_digest_sha256, first_session_id, first_observed_at, \
     last_observed_at, lines_added, lines_removed, doc_lines_delta";

const PULL_REQUEST_COLUMNS: &str = "org_id, repo_fingerprint, forge_kind, pr_number, \
     first_session_id, latest_head_sha, status, forge_verified, opened_at, merged_at";

/// Who observed a commit or request: the badge owner, and the organization
/// of the observing session.
///
/// Every observation is recorded as that organization's
/// (§2 "Organization of a row"), whether or not the organization feeds the
/// owner's badge now: a session of an organization that opted out or that
/// the owner hid is recorded at recording ingest so that opting back in or
/// showing it again counts it. Which organization a row counts under is
/// decided only when the badge is materialized
/// ([`BadgeLedgerStore::counted_commits`]).
#[derive(Debug, Clone, Copy)]
pub struct BadgeObserver<'a> {
    /// The badge owner's user id.
    pub user_id: &'a str,
    /// The organization of the observing session.
    pub org_id: &'a str,
}

/// One session of a badge owner, and its organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeOwnedSession {
    /// The session.
    pub session_id: String,
    /// The organization the session ran in (`sessions.org_id`).
    pub org_id: String,
}

/// The durable kinds (`session_events.kind`, the `type` tag of a stored
/// session event) of the events a badge owner's open requests are folded
/// from (`specs/Public-Telemetry-Badges.md` §1 item 5, "Merges observed in
/// Git"): a request opened, updated or merged
/// (`session_pull_request_attributed`), a merge observed in Git
/// (`session_pull_request_merge_observed`), and the base (target) branch a
/// command named for a request (`session_pull_request_base_branch`), which
/// decides which branch the merge check reads.
///
/// [`BadgeLedgerStore::owned_request_event_payloads`] reads these alone,
/// through the partial index `idx_session_events_badge_requests_v2`
/// (migration `20261119000200_session_events_badge_request_index_base_kind`),
/// whose predicate spells the same list in the same order: the two must
/// change together. A change to the list is a new migration that creates a
/// new, separately named index (an index already in the freeze set is never
/// dropped or altered outside a flatten, docs/Database-Migrations.md rule 8).
/// The two-kind `idx_session_events_badge_requests` of
/// `20261119000100_session_events_badge_request_index` is kept for builds that
/// predate the base-branch kind; this build's read does not use it, and a
/// future flatten can remove it.
pub const BADGE_REQUEST_EVENT_KINDS: [&str; 3] = [
    "session_pull_request_attributed",
    "session_pull_request_merge_observed",
    "session_pull_request_base_branch",
];

/// The statement [`BadgeLedgerStore::owned_request_event_payloads`] runs,
/// with `?` placeholders (the owner's user id, then `1` when the owner also
/// owns the sessions of tasks with no recorded creator, else `0`). Public so
/// a plan test can show it is answered by
/// `idx_session_events_badge_requests_v2`.
///
/// The kinds are spelled as literals, exactly as the partial index predicate
/// spells them, so both backends can prove the index applies (a bound
/// parameter would hide the kinds from SQLite's planner).
pub fn badge_owned_request_events_sql() -> String {
    let kinds = BADGE_REQUEST_EVENT_KINDS
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT e.session_id AS session_id, e.payload AS payload \
         FROM session_events e \
         WHERE e.kind IN ({kinds}) AND e.payload IS NOT NULL \
           AND e.session_id IN ( \
             SELECT s.id FROM sessions s JOIN tasks t ON t.id = s.task_id \
             WHERE t.created_by_user_id = ? \
                OR (? = 1 AND (t.created_by_user_id IS NULL \
                               OR TRIM(t.created_by_user_id) = ''))) \
         ORDER BY e.session_id, e.seq"
    )
}

/// One stored request event of a badge owner's session, as
/// [`BadgeLedgerStore::owned_request_event_payloads`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeRequestEventPayload {
    /// The session the event was stored under.
    pub session_id: String,
    /// The event's JSON payload; decoding is the caller's.
    pub payload: String,
}

/// One session of a badge owner as [`BadgeLedgerStore::owned_session_rows_on`]
/// reads it: what the badge materialization needs of the session row itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeOwnedSessionRow {
    /// The session.
    pub session_id: String,
    /// The organization the session ran in (`sessions.org_id`).
    pub org_id: String,
    /// The stored session status (`sessions.status`), as the session store
    /// writes it.
    pub status: String,
    /// The stored agent choice JSON (`sessions.agent_config`), if any.
    pub agent_config: Option<String>,
}

/// Whose task one session belongs to: what the ledger write at recording
/// ingest reads to find the session's badge owner (§ "Who the user is").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeSessionOwnership {
    /// The organization the session ran in (`sessions.org_id`).
    pub org_id: String,
    /// The user who created the session's task (`tasks.created_by_user_id`),
    /// `None` when the task records no creator (absent or blank).
    pub created_by_user_id: Option<String>,
}

/// The per-user attribution ledger (`badge_attributed_commits`,
/// `badge_attributed_prs`).
pub struct BadgeLedgerStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> BadgeLedgerStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record that a session of `observer.user_id` in `observer.org_id`
    /// attributed `commit`.
    ///
    /// In order: the same commit id already in the ledger only widens the
    /// row's first/last observation times (and gains the patch id it lacked);
    /// otherwise the same patch id in the same repository is the same change
    /// under a new id, whose row moves to whichever id was observed last (an
    /// observation without a patch id matches by the one an earlier
    /// observation of its commit id carried, [`Self::observed_patch_id`]);
    /// otherwise the commit is new and counts. Lines are never re-read from a
    /// later observation, so a rebase never changes what the commit counted.
    ///
    /// A row recorded without a patch id that this observation gives one
    /// already held by another row of the repository is the same change
    /// counted twice (a commit recorded before patch ids existed, and its
    /// rebase); the two rows merge into one ([`Self::merge_into_patch_holder`]).
    ///
    /// A row without a message digest gains the observation's, whichever
    /// step matched it; a row's digest, once known, is never replaced. The
    /// digest decides nothing here: the rollup matches rows without a patch
    /// id by it ([`ah_domain_types::telemetry_badge::fold_message_duplicates`]).
    ///
    /// The row keeps the organization of its first recorded observation;
    /// beside it, the observation is recorded as `observer.org_id`'s
    /// ([`Self::record_commit_observation`]), from which the materialization
    /// chooses the organization the row counts under
    /// ([`Self::counted_commits`]).
    pub async fn record_commit(
        &self,
        observer: &BadgeObserver<'_>,
        commit: &BadgeCommitObservation,
    ) -> Result<CommitLedgerOutcome> {
        let outcome = self.record_commit_row(observer, commit).await?;
        // After the row, so a failure here fails the whole write and the
        // caller's retry (the client's resend at recording ingest) redoes
        // both; each is idempotent.
        self.record_commit_observation(observer, commit).await?;
        Ok(outcome)
    }

    /// The deduplicated row of [`Self::record_commit`].
    async fn record_commit_row(
        &self,
        observer: &BadgeObserver<'_>,
        commit: &BadgeCommitObservation,
    ) -> Result<CommitLedgerOutcome> {
        let observed_at = to_i64(commit.observed_at, "observation time")?;
        let user_id = observer.user_id;
        for _ in 0..LEDGER_WRITE_ATTEMPTS {
            // 1. The same commit id. A row recorded before its patch id was
            // known gains it here: the patch id arrives in an event of its
            // own after the commit event (`specs/Live-Upgrades.md` LU-AREQ7),
            // so a replay can see the commit first. It is not copied onto this
            // row when another row of the repository already holds it, which
            // the unique index would refuse; the merge below handles that.
            let sql = portable(
                self.pool,
                r#"
                UPDATE badge_attributed_commits SET
                    first_observed_at = CASE WHEN first_observed_at > ? THEN ?
                                             ELSE first_observed_at END,
                    last_observed_at = CASE WHEN last_observed_at < ? THEN ?
                                            ELSE last_observed_at END,
                    patch_id_sha256 = CASE
                        WHEN patch_id_sha256 IS NULL AND ? IS NOT NULL AND NOT EXISTS (
                            SELECT 1 FROM badge_attributed_commits AS holder
                            WHERE holder.user_id = ? AND holder.repo_fingerprint = ?
                              AND holder.patch_id_sha256 = ?
                        ) THEN ?
                        ELSE patch_id_sha256 END,
                    message_digest_sha256 = COALESCE(message_digest_sha256, ?)
                WHERE user_id = ? AND repo_fingerprint = ? AND commit_sha = ?
                "#,
            )
            .await?;
            let patch_id = commit.patch_id_sha256.as_deref();
            let message_digest = commit.message_digest_sha256.as_deref();
            let touched = sqlx::query(&sql)
                .bind(observed_at)
                .bind(observed_at)
                .bind(observed_at)
                .bind(observed_at)
                .bind(patch_id)
                .bind(user_id)
                .bind(&commit.repo_fingerprint)
                .bind(patch_id)
                .bind(patch_id)
                .bind(message_digest)
                .bind(user_id)
                .bind(&commit.repo_fingerprint)
                .bind(&commit.commit_sha)
                .execute(self.pool)
                .await;
            match touched {
                Ok(done) if done.rows_affected() > 0 => {
                    if let Some(patch_id) = patch_id {
                        match self.merge_into_patch_holder(observer, commit, patch_id).await? {
                            MergeOutcome::Merged => return Ok(CommitLedgerOutcome::SameChange),
                            MergeOutcome::NothingToMerge => {}
                            MergeOutcome::Raced => continue,
                        }
                    }
                    return Ok(CommitLedgerOutcome::SameCommit);
                }
                Ok(_) => {}
                // Another writer gave a row of the repository this patch id
                // meanwhile: start over, where the check sees it and leaves
                // this row's patch id alone.
                Err(error) if is_unique_violation(&error) => continue,
                Err(error) => return Err(error.into()),
            }

            // 2. The same change under another id. Every right-hand side
            // reads the row's old values, so the id moves only when this
            // observation is at least as recent as the last one.
            //
            // An observation without a patch id matches by the one an
            // earlier observation of its commit id carried (one commit id
            // has one patch id, §2 "Joining a commit's observations to its
            // row"): the commit event can reach the server before its patch
            // id event (`specs/Live-Upgrades.md` LU-AREQ7) after a rebase
            // moved the row away from this id, and without it step 3 would
            // count the change a second time.
            let observed_patch_id = match patch_id {
                Some(_) => None,
                None => self.observed_patch_id(user_id, commit).await?,
            };
            if let Some(patch_id) = patch_id.or(observed_patch_id.as_deref()) {
                let sql = portable(
                    self.pool,
                    r#"
                    UPDATE badge_attributed_commits SET
                        commit_sha = CASE WHEN last_observed_at <= ? THEN ?
                                          ELSE commit_sha END,
                        first_observed_at = CASE WHEN first_observed_at > ? THEN ?
                                                 ELSE first_observed_at END,
                        last_observed_at = CASE WHEN last_observed_at < ? THEN ?
                                                ELSE last_observed_at END,
                        message_digest_sha256 = COALESCE(message_digest_sha256, ?)
                    WHERE user_id = ? AND repo_fingerprint = ? AND patch_id_sha256 = ?
                    "#,
                )
                .await?;
                let moved = sqlx::query(&sql)
                    .bind(observed_at)
                    .bind(&commit.commit_sha)
                    .bind(observed_at)
                    .bind(observed_at)
                    .bind(observed_at)
                    .bind(observed_at)
                    .bind(message_digest)
                    .bind(user_id)
                    .bind(&commit.repo_fingerprint)
                    .bind(patch_id)
                    .execute(self.pool)
                    .await;
                match moved {
                    Ok(done) if done.rows_affected() > 0 => {
                        return Ok(CommitLedgerOutcome::SameChange);
                    }
                    Ok(_) => {}
                    // Another writer inserted the new id meanwhile: start
                    // over, where step 1 now finds it.
                    Err(error) if is_unique_violation(&error) => continue,
                    Err(error) => return Err(error.into()),
                }
            }

            // 3. A new commit. DO NOTHING on either key: a writer that lost
            // the race starts over and finds the winner's row.
            let sql = portable(
                self.pool,
                r#"
                INSERT INTO badge_attributed_commits (
                    user_id, repo_fingerprint, commit_sha, patch_id_sha256,
                    project_fingerprint, first_session_id, first_observed_at,
                    last_observed_at, lines_added, lines_removed, doc_lines_delta, org_id,
                    message_digest_sha256
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT DO NOTHING
                "#,
            )
            .await?;
            let inserted = sqlx::query(&sql)
                .bind(user_id)
                .bind(&commit.repo_fingerprint)
                .bind(&commit.commit_sha)
                .bind(commit.patch_id_sha256.as_deref())
                .bind(&commit.project_fingerprint)
                .bind(&commit.session_id)
                .bind(observed_at)
                .bind(observed_at)
                .bind(to_i64(commit.lines_added, "lines added")?)
                .bind(to_i64(commit.lines_removed, "lines removed")?)
                .bind(commit.doc_lines_delta)
                .bind(observer.org_id)
                .bind(message_digest)
                .execute(self.pool)
                .await?;
            if inserted.rows_affected() > 0 {
                return Ok(CommitLedgerOutcome::Counted);
            }
        }
        Err(Error::generic(format!(
            "badge ledger: commit write still conflicting after {LEDGER_WRITE_ATTEMPTS} attempts"
        )))
    }

    /// The patch id that an earlier observation of `commit.commit_sha` in
    /// `commit.repo_fingerprint` by `user_id` carried, from the
    /// organizations' observations ([`Self::record_commit_observation`]
    /// gives every observation of a commit id the patch id any of them
    /// carries); `None` when no observation of the id carried one.
    async fn observed_patch_id(
        &self,
        user_id: &str,
        commit: &BadgeCommitObservation,
    ) -> Result<Option<String>> {
        // MAX: one commit id has one patch id, so any carrier's is the one,
        // and an aggregate always returns a row (NULL when none carries it).
        let sql = portable(
            self.pool,
            "SELECT MAX(patch_id_sha256) AS patch_id_sha256 \
             FROM badge_commit_org_observations \
             WHERE user_id = ? AND repo_fingerprint = ? AND commit_sha = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(user_id)
            .bind(&commit.repo_fingerprint)
            .bind(&commit.commit_sha)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get("patch_id_sha256")?)
    }

    /// Fold the row of `commit.commit_sha` into the row of the repository
    /// that holds `patch_id`, when the former still has no patch id (step 1
    /// could not give it one, because the latter holds it): both rows are
    /// the same change, recorded once before patch ids existed and once
    /// after (a rebase or cherry-pick), and must count once.
    ///
    /// The merged row follows the ledger rules as if one row had seen every
    /// observation: it keeps the lines, first session and organization of
    /// whichever form was observed first (the holder's organization when the
    /// unpatched row recorded none), the earliest first and latest last
    /// observation times, and the id observed most recently. The
    /// organizations' observations need no move: they name the commit ids
    /// they observed, and this observation gives the unpatched id's
    /// observations its patch id ([`Self::record_commit_observation`]), by
    /// which they join the holder ([`Self::counted_commits`]). One transaction
    /// deletes the unpatched row and rewrites the holder, so a concurrent
    /// reader sees either two rows or one, never none.
    async fn merge_into_patch_holder(
        &self,
        observer: &BadgeObserver<'_>,
        commit: &BadgeCommitObservation,
        patch_id: &str,
    ) -> Result<MergeOutcome> {
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            &mut tx,
            r#"
            DELETE FROM badge_attributed_commits
            WHERE user_id = ? AND repo_fingerprint = ? AND commit_sha = ?
              AND patch_id_sha256 IS NULL
              AND EXISTS (
                  SELECT 1 FROM badge_attributed_commits AS holder
                  WHERE holder.user_id = ? AND holder.repo_fingerprint = ?
                    AND holder.patch_id_sha256 = ?)
            RETURNING first_session_id, first_observed_at, last_observed_at,
                      lines_added, lines_removed, doc_lines_delta, org_id,
                      message_digest_sha256
            "#,
        );
        let removed = sqlx::query(&sql)
            .bind(observer.user_id)
            .bind(&commit.repo_fingerprint)
            .bind(&commit.commit_sha)
            .bind(observer.user_id)
            .bind(&commit.repo_fingerprint)
            .bind(patch_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(removed) = removed else {
            return Ok(MergeOutcome::NothingToMerge);
        };
        let first: i64 = removed.try_get("first_observed_at")?;
        let last: i64 = removed.try_get("last_observed_at")?;
        let first_session: String = removed.try_get("first_session_id")?;
        let lines_added: i64 = removed.try_get("lines_added")?;
        let lines_removed: i64 = removed.try_get("lines_removed")?;
        let doc_lines_delta: i64 = removed.try_get("doc_lines_delta")?;
        let removed_org: Option<String> = removed.try_get("org_id")?;
        let removed_digest: Option<String> = removed.try_get("message_digest_sha256")?;
        // Every right-hand side reads the holder's old values.
        let sql = portable_conn(
            &mut tx,
            r#"
            UPDATE badge_attributed_commits SET
                lines_added = CASE WHEN ? < first_observed_at THEN ? ELSE lines_added END,
                lines_removed = CASE WHEN ? < first_observed_at THEN ? ELSE lines_removed END,
                doc_lines_delta = CASE WHEN ? < first_observed_at THEN ?
                                       ELSE doc_lines_delta END,
                first_session_id = CASE WHEN ? < first_observed_at THEN ?
                                        ELSE first_session_id END,
                org_id = CASE
                    WHEN ? < first_observed_at AND ? IS NOT NULL THEN ?
                    ELSE COALESCE(org_id, ?) END,
                commit_sha = CASE WHEN last_observed_at <= ? THEN ? ELSE commit_sha END,
                first_observed_at = CASE WHEN first_observed_at > ? THEN ?
                                         ELSE first_observed_at END,
                last_observed_at = CASE WHEN last_observed_at < ? THEN ?
                                        ELSE last_observed_at END,
                message_digest_sha256 = COALESCE(message_digest_sha256, ?)
            WHERE user_id = ? AND repo_fingerprint = ? AND patch_id_sha256 = ?
            "#,
        );
        let merged = sqlx::query(&sql)
            .bind(first)
            .bind(lines_added)
            .bind(first)
            .bind(lines_removed)
            .bind(first)
            .bind(doc_lines_delta)
            .bind(first)
            .bind(&first_session)
            .bind(first)
            .bind(removed_org.as_deref())
            .bind(removed_org.as_deref())
            .bind(removed_org.as_deref())
            .bind(last)
            .bind(&commit.commit_sha)
            .bind(first)
            .bind(first)
            .bind(last)
            .bind(last)
            .bind(removed_digest.as_deref())
            .bind(observer.user_id)
            .bind(&commit.repo_fingerprint)
            .bind(patch_id)
            .execute(&mut *tx)
            .await?;
        if merged.rows_affected() == 0 {
            // The holder disappeared between the two statements (it was
            // itself merged away): undo the delete and start over.
            tx.rollback().await?;
            return Ok(MergeOutcome::Raced);
        }
        tx.commit().await?;
        Ok(MergeOutcome::Merged)
    }

    /// Record that a session of `observer.user_id` in `observer.org_id`
    /// acted on a request.
    ///
    /// `opened` and `merged` create the row or fold into it: the earliest
    /// opening and merge times are kept, `merged` is final, and the head
    /// moves to the most recently observed one. `updated` only refreshes the
    /// head of a request the ledger already has (§ "Commit & PR
    /// Deduplication Ledger": the ledger's states are `opened` and
    /// `merged`). The row keeps the organization of its first recorded
    /// observation; each of these observations is also recorded as
    /// `observer.org_id`'s ([`Self::record_request_observation`]), from which
    /// the materialization chooses the organization the row counts under
    /// ([`Self::counted_pull_requests`]). An `updated` observation of a
    /// request the ledger does not have records nothing.
    ///
    /// `merge_observed` (§ "Merges observed in Git") is update-only too: it
    /// marks the observer's own row of the request (same user, repository,
    /// forge and number) `merged` when the observed head is the row's
    /// `latest_head_sha` or a commit of that user's commit ledger in the
    /// repository, keeping the earliest merge time. It leaves
    /// `forge_verified`, the head and the organization as they are, inserts
    /// nothing, and a repeat changes nothing.
    pub async fn record_pull_request(
        &self,
        observer: &BadgeObserver<'_>,
        request: &BadgePullRequestObservation,
    ) -> Result<PullRequestLedgerOutcome> {
        let user_id = observer.user_id;
        let observed_at = to_i64(request.observed_at, "observation time")?;
        let number = to_i64(request.pr_number, "request number")?;
        let head = request.head_sha.as_deref().filter(|head| !head.is_empty());
        let head_at = head.map(|_| observed_at);
        let status = match request.action {
            BadgePullRequestAction::Opened => BadgePullRequestStatus::Opened,
            BadgePullRequestAction::Merged => BadgePullRequestStatus::Merged,
            BadgePullRequestAction::MergeObserved => {
                let Some(head) = head else {
                    return Ok(PullRequestLedgerOutcome::Ignored);
                };
                return self
                    .record_merge_observation(user_id, request, number, head, observed_at)
                    .await;
            }
            BadgePullRequestAction::Updated => {
                let Some(head) = head else {
                    return Ok(PullRequestLedgerOutcome::Ignored);
                };
                let sql = portable(
                    self.pool,
                    r#"
                    UPDATE badge_attributed_prs SET
                        latest_head_sha = CASE
                            WHEN latest_head_observed_at IS NULL
                              OR latest_head_observed_at <= ? THEN ?
                            ELSE latest_head_sha END,
                        latest_head_observed_at = CASE
                            WHEN latest_head_observed_at IS NULL
                              OR latest_head_observed_at <= ? THEN ?
                            ELSE latest_head_observed_at END
                    WHERE user_id = ? AND repo_fingerprint = ? AND forge_kind = ?
                      AND pr_number = ?
                    "#,
                )
                .await?;
                let updated = sqlx::query(&sql)
                    .bind(observed_at)
                    .bind(head)
                    .bind(observed_at)
                    .bind(observed_at)
                    .bind(user_id)
                    .bind(&request.repo_fingerprint)
                    .bind(&request.forge_kind)
                    .bind(number)
                    .execute(self.pool)
                    .await?;
                if updated.rows_affected() == 0 {
                    return Ok(PullRequestLedgerOutcome::Ignored);
                }
                self.record_request_observation(observer, request, number, observed_at).await?;
                return Ok(PullRequestLedgerOutcome::HeadUpdated);
            }
        };
        let (opened_at, merged_at) = match status {
            BadgePullRequestStatus::Opened => (Some(observed_at), None),
            BadgePullRequestStatus::Merged => (None, Some(observed_at)),
        };
        // The DO UPDATE right-hand sides name the stored row by its table
        // name and the new values by `excluded`, the spelling SQLite and
        // PostgreSQL share. The row's organization stays the first recorded
        // one (`org_id` is not updated).
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO badge_attributed_prs (
                user_id, repo_fingerprint, forge_kind, pr_number, first_session_id,
                latest_head_sha, latest_head_observed_at, status, forge_verified,
                opened_at, merged_at, org_id
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?, ?)
            ON CONFLICT (user_id, repo_fingerprint, forge_kind, pr_number) DO UPDATE SET
                status = CASE WHEN excluded.status = 'merged' THEN 'merged'
                              ELSE badge_attributed_prs.status END,
                opened_at = CASE
                    WHEN excluded.opened_at IS NULL THEN badge_attributed_prs.opened_at
                    WHEN badge_attributed_prs.opened_at IS NULL THEN excluded.opened_at
                    WHEN excluded.opened_at < badge_attributed_prs.opened_at
                        THEN excluded.opened_at
                    ELSE badge_attributed_prs.opened_at END,
                merged_at = CASE
                    WHEN excluded.merged_at IS NULL THEN badge_attributed_prs.merged_at
                    WHEN badge_attributed_prs.merged_at IS NULL THEN excluded.merged_at
                    WHEN excluded.merged_at < badge_attributed_prs.merged_at
                        THEN excluded.merged_at
                    ELSE badge_attributed_prs.merged_at END,
                latest_head_sha = CASE
                    WHEN excluded.latest_head_sha IS NULL THEN badge_attributed_prs.latest_head_sha
                    WHEN badge_attributed_prs.latest_head_observed_at IS NULL
                      OR badge_attributed_prs.latest_head_observed_at
                         <= excluded.latest_head_observed_at
                        THEN excluded.latest_head_sha
                    ELSE badge_attributed_prs.latest_head_sha END,
                latest_head_observed_at = CASE
                    WHEN excluded.latest_head_sha IS NULL
                        THEN badge_attributed_prs.latest_head_observed_at
                    WHEN badge_attributed_prs.latest_head_observed_at IS NULL
                      OR badge_attributed_prs.latest_head_observed_at
                         <= excluded.latest_head_observed_at
                        THEN excluded.latest_head_observed_at
                    ELSE badge_attributed_prs.latest_head_observed_at END
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(user_id)
            .bind(&request.repo_fingerprint)
            .bind(&request.forge_kind)
            .bind(number)
            .bind(&request.session_id)
            .bind(head)
            .bind(head_at)
            .bind(status.as_str())
            .bind(opened_at)
            .bind(merged_at)
            .bind(observer.org_id)
            .execute(self.pool)
            .await?;
        self.record_request_observation(observer, request, number, observed_at).await?;
        Ok(PullRequestLedgerOutcome::Recorded)
    }

    /// Record `observer.org_id`'s observation of `commit` beside the ledger
    /// row (§2 "Organization of a row"): one row per organization and
    /// observed commit id, which keeps the organization's earliest
    /// observation time and the line counts that observation carried, and
    /// gains the commit's patch id once an observation carries it. A repeat
    /// changes nothing.
    ///
    /// Every organization's observation of the same commit id that lacks a
    /// patch id then takes the one any observation of that id carries: the
    /// materialization joins an observation to the row of a rebased form of
    /// the commit by its patch id ([`Self::counted_commits`]), and a commit
    /// whose patch id arrived in a later batch than the commit itself
    /// (`specs/Live-Upgrades.md` LU-AREQ7) is observed without one, before or
    /// after another organization's observation carried it.
    async fn record_commit_observation(
        &self,
        observer: &BadgeObserver<'_>,
        commit: &BadgeCommitObservation,
    ) -> Result<()> {
        // The DO UPDATE right-hand sides read the stored observation's old
        // values (`badge_commit_org_observations.*`) and the new one's
        // (`excluded.*`), so the counts follow the earliest time.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO badge_commit_org_observations (
                user_id, repo_fingerprint, commit_sha, org_id, patch_id_sha256,
                first_observed_at, lines_added, lines_removed, doc_lines_delta
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT (user_id, repo_fingerprint, commit_sha, org_id) DO UPDATE SET
                lines_added = CASE
                    WHEN excluded.first_observed_at < badge_commit_org_observations.first_observed_at
                        THEN excluded.lines_added
                    ELSE badge_commit_org_observations.lines_added END,
                lines_removed = CASE
                    WHEN excluded.first_observed_at < badge_commit_org_observations.first_observed_at
                        THEN excluded.lines_removed
                    ELSE badge_commit_org_observations.lines_removed END,
                doc_lines_delta = CASE
                    WHEN excluded.first_observed_at < badge_commit_org_observations.first_observed_at
                        THEN excluded.doc_lines_delta
                    ELSE badge_commit_org_observations.doc_lines_delta END,
                first_observed_at = CASE
                    WHEN excluded.first_observed_at < badge_commit_org_observations.first_observed_at
                        THEN excluded.first_observed_at
                    ELSE badge_commit_org_observations.first_observed_at END,
                patch_id_sha256 = COALESCE(
                    badge_commit_org_observations.patch_id_sha256, excluded.patch_id_sha256)
            "#,
        )
        .await?;
        let patch_id = commit.patch_id_sha256.as_deref();
        sqlx::query(&sql)
            .bind(observer.user_id)
            .bind(&commit.repo_fingerprint)
            .bind(&commit.commit_sha)
            .bind(observer.org_id)
            .bind(patch_id)
            .bind(to_i64(commit.observed_at, "observation time")?)
            .bind(to_i64(commit.lines_added, "lines added")?)
            .bind(to_i64(commit.lines_removed, "lines removed")?)
            .bind(commit.doc_lines_delta)
            .execute(self.pool)
            .await?;
        // One commit id has one patch id, so any carrier's is the one.
        let sql = portable(
            self.pool,
            "UPDATE badge_commit_org_observations SET patch_id_sha256 = ( \
                 SELECT MAX(carrier.patch_id_sha256) FROM badge_commit_org_observations AS carrier \
                 WHERE carrier.user_id = badge_commit_org_observations.user_id \
                   AND carrier.repo_fingerprint = badge_commit_org_observations.repo_fingerprint \
                   AND carrier.commit_sha = badge_commit_org_observations.commit_sha) \
             WHERE user_id = ? AND repo_fingerprint = ? AND commit_sha = ? \
               AND patch_id_sha256 IS NULL",
        )
        .await?;
        sqlx::query(&sql)
            .bind(observer.user_id)
            .bind(&commit.repo_fingerprint)
            .bind(&commit.commit_sha)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Record `observer.org_id`'s observation of a request the ledger has
    /// (§2 "Organization of a row"): one row per organization and request,
    /// which keeps the organization's earliest observation time. A repeat
    /// changes nothing. `number` and `observed_at` are the request's, already
    /// encoded.
    async fn record_request_observation(
        &self,
        observer: &BadgeObserver<'_>,
        request: &BadgePullRequestObservation,
        number: i64,
        observed_at: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO badge_pr_org_observations (
                user_id, repo_fingerprint, forge_kind, pr_number, org_id, first_observed_at
            ) VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT (user_id, repo_fingerprint, forge_kind, pr_number, org_id) DO UPDATE SET
                first_observed_at = CASE
                    WHEN excluded.first_observed_at < badge_pr_org_observations.first_observed_at
                        THEN excluded.first_observed_at
                    ELSE badge_pr_org_observations.first_observed_at END
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(observer.user_id)
            .bind(&request.repo_fingerprint)
            .bind(&request.forge_kind)
            .bind(number)
            .bind(observer.org_id)
            .bind(observed_at)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// The `merge_observed` branch of [`Self::record_pull_request`]: one
    /// guarded `UPDATE` of `user_id`'s row of the request
    /// ([`Self::merge_observation_on`]).
    async fn record_merge_observation(
        &self,
        user_id: &str,
        request: &BadgePullRequestObservation,
        number: i64,
        head: &str,
        observed_at: i64,
    ) -> Result<PullRequestLedgerOutcome> {
        let mut conn = self.pool.acquire().await?;
        let changed = Self::merge_observation_on(
            &mut conn,
            user_id,
            &request.repo_fingerprint,
            &request.forge_kind,
            number,
            head,
            observed_at,
        )
        .await?;
        Ok(if changed {
            PullRequestLedgerOutcome::MergeObserved
        } else {
            PullRequestLedgerOutcome::Ignored
        })
    }

    /// The update-only merge-observation rule (§2 item 2, "Merge
    /// observations"), on `conn`: one guarded `UPDATE` of `user_id`'s row of
    /// the request, so the guard on the current state makes a repeat a no-op
    /// and the row count says whether anything changed. The head must be one
    /// the user's sessions produced or last saw on the request, as for a
    /// forge confirmation ([`Self::confirm_forge_merge`]), so an observation
    /// of another head (another request reusing the number, a head no session
    /// of the user saw) changes nothing. It sets `merged` and keeps the
    /// earlier merge time; it leaves `forge_verified`, the head and the
    /// organization as they are, and never inserts. Answers whether the row
    /// changed.
    async fn merge_observation_on(
        conn: &mut sqlx::AnyConnection,
        user_id: &str,
        repo_fingerprint: &str,
        forge_kind: &str,
        number: i64,
        head: &str,
        observed_at: i64,
    ) -> Result<bool> {
        let sql = portable_conn(
            conn,
            r#"
            UPDATE badge_attributed_prs SET
                status = 'merged',
                merged_at = CASE
                    WHEN merged_at IS NULL OR merged_at > ? THEN ?
                    ELSE merged_at END
            WHERE user_id = ? AND repo_fingerprint = ? AND forge_kind = ? AND pr_number = ?
              AND (status <> 'merged' OR merged_at IS NULL OR merged_at > ?)
              AND (latest_head_sha = ?
                   OR EXISTS (
                       SELECT 1 FROM badge_attributed_commits AS commits
                       WHERE commits.user_id = badge_attributed_prs.user_id
                         AND commits.repo_fingerprint = badge_attributed_prs.repo_fingerprint
                         AND commits.commit_sha = ?))
            "#,
        );
        let updated = sqlx::query(&sql)
            .bind(observed_at)
            .bind(observed_at)
            .bind(user_id)
            .bind(repo_fingerprint)
            .bind(forge_kind)
            .bind(number)
            .bind(observed_at)
            .bind(head)
            .bind(head)
            .execute(&mut *conn)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// Apply session-less merge observations (§2 item 2, "Session-less merge
    /// observations": the periodic detector's, on the daemon's own ledger or
    /// delivered to a server's with `POST /api/v1/user/badge-observations`)
    /// to `user_id`'s own rows, through the update-only rule of
    /// [`Self::record_pull_request`]'s `merge_observed`
    /// ([`Self::merge_observation_on`]): never another user's row, never an
    /// insert, the earlier merge time kept, `forge_verified`, the head and
    /// the organization left as they are; a repeat changes nothing.
    ///
    /// All in one transaction, which also drops `user_id`'s materialized
    /// rollup when a row changed, so the next read counts the merges.
    /// Answers how many rows changed.
    pub async fn record_session_less_merges(
        &self,
        user_id: &str,
        merges: &[BadgeSessionLessMerge],
    ) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        let mut changed = 0;
        for merge in merges {
            let number = to_i64(merge.pr_number, "request number")?;
            let observed_at = to_i64(merge.observed_at, "observation time")?;
            if merge.head_sha.is_empty() {
                continue;
            }
            if Self::merge_observation_on(
                &mut tx,
                user_id,
                &merge.repo_fingerprint,
                &merge.forge_kind,
                number,
                &merge.head_sha,
                observed_at,
            )
            .await?
            {
                changed += 1;
            }
        }
        if changed > 0 {
            BadgeUserRollupStore::invalidate_on(&mut tx, user_id).await?;
        }
        tx.commit().await?;
        Ok(changed)
    }

    /// The badge owners of the sessions this database records (§2 item 2,
    /// "Who the user is"): the distinct non-blank creators of the tasks that
    /// have a session, sorted, and whether a session's task records no
    /// creator (whose sessions are the local owner's on a single-user
    /// installation). What the periodic detector's candidates are folded
    /// for (§1 item 5, "Periodic detection"). It reads `sessions` and
    /// `tasks`: a local deployment's one database, never the hosted badge
    /// service pool.
    pub async fn session_owner_ids(&self) -> Result<(Vec<String>, bool)> {
        let rows = sqlx::query(
            "SELECT DISTINCT TRIM(t.created_by_user_id) AS user_id \
             FROM sessions s JOIN tasks t ON t.id = s.task_id",
        )
        .fetch_all(self.pool)
        .await?;
        let mut owners = Vec::new();
        let mut unattributed = false;
        for row in rows {
            match row.try_get::<Option<String>, _>("user_id")? {
                Some(user) if !user.is_empty() => owners.push(user),
                _ => unattributed = true,
            }
        }
        owners.sort();
        owners.dedup();
        Ok((owners, unattributed))
    }

    /// Apply a forge's signed merge confirmation (§ "Optional Forge Webhook
    /// Verification") to every user's ledger, and return the users whose
    /// rows it changed.
    ///
    /// A request row matches when its repository, forge and number are the
    /// merge's and the merged head is a commit an Agent Harbor session of the
    /// row's user produced or last saw on the request: the row's
    /// `latest_head_sha`, or a commit of the user's commit ledger in that
    /// repository (§ "Forge Webhooks Confirm Merge State Only": matching
    /// `(repo_fingerprint, pr_number, head_sha)`). A matching row becomes
    /// `forge_verified`, `merged`, and keeps the earliest merge time. Nothing
    /// else is written: a merge that matches no row inserts nothing and
    /// returns no user, so the ledger never admits a request it did not
    /// already hold. A repeat of the same confirmation changes no row and
    /// returns no user.
    ///
    /// The materialized rollups of the returned users are dropped in the
    /// same transaction, so their next read counts the confirmation.
    ///
    /// The forge statement concerns the request itself, not one user, so
    /// it confirms every user's row of that request (two users' sessions
    /// may both have worked on it).
    pub async fn confirm_forge_merge(&self, merge: &BadgeForgeMerge) -> Result<Vec<String>> {
        let number = to_i64(merge.pr_number, "request number")?;
        let merged_at = to_i64(merge.merged_at, "merge time")?;
        let mut tx = self.pool.begin().await?;
        // One self-deciding statement: the guard on the current state makes
        // a repeat a no-op, and `RETURNING` names exactly the rows changed.
        let sql = portable_conn(
            &mut tx,
            r#"
            UPDATE badge_attributed_prs SET
                forge_verified = 1,
                status = 'merged',
                merged_at = CASE
                    WHEN merged_at IS NULL OR merged_at > ? THEN ?
                    ELSE merged_at END
            WHERE repo_fingerprint = ? AND forge_kind = ? AND pr_number = ?
              AND (forge_verified = 0 OR status <> 'merged' OR merged_at IS NULL
                   OR merged_at > ?)
              AND (latest_head_sha = ?
                   OR EXISTS (
                       SELECT 1 FROM badge_attributed_commits AS commits
                       WHERE commits.user_id = badge_attributed_prs.user_id
                         AND commits.repo_fingerprint = badge_attributed_prs.repo_fingerprint
                         AND commits.commit_sha = ?))
            RETURNING user_id
            "#,
        );
        let rows = sqlx::query(&sql)
            .bind(merged_at)
            .bind(merged_at)
            .bind(&merge.repo_fingerprint)
            .bind(&merge.forge_kind)
            .bind(number)
            .bind(merged_at)
            .bind(&merge.head_sha)
            .bind(&merge.head_sha)
            .fetch_all(&mut *tx)
            .await?;
        let mut users = rows
            .iter()
            .map(|row| row.try_get::<String, _>("user_id"))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        users.sort();
        users.dedup();
        for user_id in &users {
            BadgeUserRollupStore::invalidate_on(&mut tx, user_id).await?;
        }
        tx.commit().await?;
        Ok(users)
    }

    /// Every commit in `user_id`'s ledger, oldest first, as stored: each
    /// row's `org_id` is the organization of its first recorded observation,
    /// and its time and counts are the row's own. What a badge counts is
    /// [`Self::counted_commits`].
    pub async fn commits(&self, user_id: &str) -> Result<Vec<BadgeLedgerCommit>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COMMIT_COLUMNS} FROM badge_attributed_commits WHERE user_id = ? \
                 ORDER BY first_observed_at, repo_fingerprint, commit_sha"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(BadgeLedgerCommit {
                    org_id: row.try_get("org_id")?,
                    repo_fingerprint: row.try_get("repo_fingerprint")?,
                    project_fingerprint: row.try_get("project_fingerprint")?,
                    commit_sha: row.try_get("commit_sha")?,
                    patch_id_sha256: row.try_get("patch_id_sha256")?,
                    message_digest_sha256: row.try_get("message_digest_sha256")?,
                    first_session_id: row.try_get("first_session_id")?,
                    first_observed_at: to_u64(row.try_get("first_observed_at")?, "time")?,
                    last_observed_at: to_u64(row.try_get("last_observed_at")?, "time")?,
                    lines_added: to_u64(row.try_get("lines_added")?, "lines added")?,
                    lines_removed: to_u64(row.try_get("lines_removed")?, "lines removed")?,
                    doc_lines_delta: row.try_get("doc_lines_delta")?,
                })
            })
            .collect()
    }

    /// Every request in `user_id`'s ledger, as stored (see [`Self::commits`]).
    /// What a badge counts is [`Self::counted_pull_requests`].
    pub async fn pull_requests(&self, user_id: &str) -> Result<Vec<BadgeLedgerPullRequest>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {PULL_REQUEST_COLUMNS} FROM badge_attributed_prs WHERE user_id = ? \
                 ORDER BY repo_fingerprint, forge_kind, pr_number"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        let time = |value: Option<i64>| value.map(|at| to_u64(at, "time")).transpose();
        rows.iter()
            .map(|row| {
                let status: String = row.try_get("status")?;
                Ok(BadgeLedgerPullRequest {
                    org_id: row.try_get("org_id")?,
                    repo_fingerprint: row.try_get("repo_fingerprint")?,
                    forge_kind: row.try_get("forge_kind")?,
                    pr_number: to_u64(row.try_get("pr_number")?, "request number")?,
                    first_session_id: row.try_get("first_session_id")?,
                    latest_head_sha: row.try_get("latest_head_sha")?,
                    status: BadgePullRequestStatus::parse(&status).ok_or_else(|| {
                        Error::generic(format!("unknown request status {status}"))
                    })?,
                    forge_verified: row.try_get::<i64, _>("forge_verified")? != 0,
                    opened_at: time(row.try_get("opened_at")?)?,
                    merged_at: time(row.try_get("merged_at")?)?,
                })
            })
            .collect()
    }

    /// The commits of `user_id`'s ledger that count toward their badge
    /// while the organizations of `exclusions` do not feed it, each under the
    /// organization it counts under (§2 "Organization of a row"), oldest
    /// first.
    ///
    /// A row counts when at least one organization that observed it feeds
    /// the badge, under the earliest such observation (the smaller
    /// organization id on a tie): the row's `org_id`, `first_observed_at`
    /// and line counts become that observation's. A row no feeding
    /// organization observed is left out. The choice is made here, from the
    /// exclusions the caller read for this materialization, so an opt-out,
    /// a hide or their reversal changes it with no further session activity.
    ///
    /// An organization's observation belongs to the row whose commit id it
    /// names, or whose patch id it carries (the row of a rebased form). A
    /// row's own `org_id` stands for an observation of that organization,
    /// with the row's time and counts, when no observation of it was
    /// recorded: a row an older build wrote, or one the migration's seed
    /// could not read.
    pub async fn counted_commits(
        &self,
        user_id: &str,
        exclusions: &BadgeOrgExclusions,
    ) -> Result<Vec<BadgeLedgerCommit>> {
        let rows = self.commits(user_id).await?;
        let observations = self.commit_org_observations(user_id).await?;
        // Index the observations by what joins them to a row.
        let mut by_commit: HashMap<(&str, &str), Vec<&CommitOrgObservation>> = HashMap::new();
        let mut by_patch: HashMap<(&str, &str), Vec<&CommitOrgObservation>> = HashMap::new();
        for observation in &observations {
            by_commit
                .entry((
                    observation.repo_fingerprint.as_str(),
                    observation.commit_sha.as_str(),
                ))
                .or_default()
                .push(observation);
            if let Some(patch_id) = observation.patch_id_sha256.as_deref() {
                by_patch
                    .entry((observation.repo_fingerprint.as_str(), patch_id))
                    .or_default()
                    .push(observation);
            }
        }
        let mut counted = Vec::with_capacity(rows.len());
        for mut row in rows {
            let repo = row.repo_fingerprint.as_str();
            let mut candidates: Vec<OrgCandidate<(u64, u64, i64)>> = by_commit
                .get(&(repo, row.commit_sha.as_str()))
                .into_iter()
                .flatten()
                .chain(
                    row.patch_id_sha256
                        .as_deref()
                        .and_then(|patch_id| by_patch.get(&(repo, patch_id)))
                        .into_iter()
                        .flatten(),
                )
                .map(|observation| OrgCandidate {
                    org_id: observation.org_id.clone(),
                    observed_at: observation.first_observed_at,
                    detail: (
                        observation.lines_added,
                        observation.lines_removed,
                        observation.doc_lines_delta,
                    ),
                })
                .collect();
            // The row's own time is the earliest of every organization's, so
            // it stands in only for an organization with no recorded
            // observation of the row.
            if let Some(org_id) = &row.org_id {
                if !candidates.iter().any(|candidate| &candidate.org_id == org_id) {
                    candidates.push(OrgCandidate {
                        org_id: org_id.clone(),
                        observed_at: row.first_observed_at,
                        detail: (row.lines_added, row.lines_removed, row.doc_lines_delta),
                    });
                }
            }
            let Some(chosen) = earliest_feeding(candidates, exclusions) else {
                continue;
            };
            row.org_id = Some(chosen.org_id);
            row.first_observed_at = chosen.observed_at;
            (row.lines_added, row.lines_removed, row.doc_lines_delta) = chosen.detail;
            counted.push(row);
        }
        // The rows were read oldest first by their own time; keep that order
        // by the chosen time.
        counted.sort_by(|a, b| {
            (a.first_observed_at, &a.repo_fingerprint, &a.commit_sha).cmp(&(
                b.first_observed_at,
                &b.repo_fingerprint,
                &b.commit_sha,
            ))
        });
        Ok(counted)
    }

    /// The requests of `user_id`'s ledger that count toward their badge
    /// while the organizations of `exclusions` do not feed it, each under the
    /// organization it counts under, by the rule of [`Self::counted_commits`]:
    /// the earliest observation of a feeding organization, the row's own
    /// `org_id` standing for one when none of it was recorded. A request
    /// carries no line counts, and its opening and merge times are the
    /// request's own, so the observation chooses only whether and under which
    /// organization the row counts.
    pub async fn counted_pull_requests(
        &self,
        user_id: &str,
        exclusions: &BadgeOrgExclusions,
    ) -> Result<Vec<BadgeLedgerPullRequest>> {
        let rows = self.pull_requests(user_id).await?;
        let sql = portable(
            self.pool,
            "SELECT repo_fingerprint, forge_kind, pr_number, org_id, first_observed_at \
             FROM badge_pr_org_observations WHERE user_id = ?",
        )
        .await?;
        let stored = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        let mut by_request: HashMap<(String, String, u64), Vec<OrgCandidate<()>>> = HashMap::new();
        for row in &stored {
            by_request
                .entry((
                    row.try_get("repo_fingerprint")?,
                    row.try_get("forge_kind")?,
                    to_u64(row.try_get("pr_number")?, "request number")?,
                ))
                .or_default()
                .push(OrgCandidate {
                    org_id: row.try_get("org_id")?,
                    observed_at: to_u64(row.try_get("first_observed_at")?, "time")?,
                    detail: (),
                });
        }
        let mut counted = Vec::with_capacity(rows.len());
        for mut row in rows {
            let mut candidates = by_request
                .remove(&(
                    row.repo_fingerprint.clone(),
                    row.forge_kind.clone(),
                    row.pr_number,
                ))
                .unwrap_or_default();
            if let Some(org_id) = &row.org_id {
                if !candidates.iter().any(|candidate| &candidate.org_id == org_id) {
                    candidates.push(OrgCandidate {
                        org_id: org_id.clone(),
                        observed_at: row.opened_at.or(row.merged_at).unwrap_or(0),
                        detail: (),
                    });
                }
            }
            let Some(chosen) = earliest_feeding(candidates, exclusions) else {
                continue;
            };
            row.org_id = Some(chosen.org_id);
            counted.push(row);
        }
        Ok(counted)
    }

    /// Every organization's observation of `user_id`'s commits
    /// (`badge_commit_org_observations`).
    async fn commit_org_observations(&self, user_id: &str) -> Result<Vec<CommitOrgObservation>> {
        let sql = portable(
            self.pool,
            "SELECT repo_fingerprint, commit_sha, org_id, patch_id_sha256, first_observed_at, \
                    lines_added, lines_removed, doc_lines_delta \
             FROM badge_commit_org_observations WHERE user_id = ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(CommitOrgObservation {
                    repo_fingerprint: row.try_get("repo_fingerprint")?,
                    commit_sha: row.try_get("commit_sha")?,
                    org_id: row.try_get("org_id")?,
                    patch_id_sha256: row.try_get("patch_id_sha256")?,
                    first_observed_at: to_u64(row.try_get("first_observed_at")?, "time")?,
                    lines_added: to_u64(row.try_get("lines_added")?, "lines added")?,
                    lines_removed: to_u64(row.try_get("lines_removed")?, "lines removed")?,
                    doc_lines_delta: row.try_get("doc_lines_delta")?,
                })
            })
            .collect()
    }

    /// The sessions `user_id` owns, with their organizations, in id order:
    /// those of the tasks they created (`tasks.created_by_user_id`, the
    /// per-user attribution key), and, when `owns_unattributed` (the local
    /// owner of a single-user installation, § "Who the user is"), those of
    /// the tasks with no recorded creator as well.
    ///
    /// This reads `sessions` and `tasks` through the pool it was given: a
    /// local deployment's one database. The hosted badge service role holds
    /// nothing on them; the hosted badge path lists a user's sessions per
    /// organization in that organization's signed transaction (badge
    /// milestone M4).
    pub async fn owned_sessions(
        &self,
        user_id: &str,
        owns_unattributed: bool,
    ) -> Result<Vec<BadgeOwnedSession>> {
        let sql = portable(
            self.pool,
            "SELECT s.id AS id, CAST(s.org_id AS TEXT) AS org_id \
             FROM sessions s JOIN tasks t ON t.id = s.task_id \
             WHERE t.created_by_user_id = ? \
                OR (? = 1 AND (t.created_by_user_id IS NULL OR TRIM(t.created_by_user_id) = '')) \
             ORDER BY s.id",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(user_id)
            .bind(i64::from(owns_unattributed))
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(BadgeOwnedSession {
                    session_id: row.try_get("id")?,
                    org_id: row.try_get("org_id")?,
                })
            })
            .collect()
    }

    /// The stored request events ([`BADGE_REQUEST_EVENT_KINDS`]) of every
    /// session `user_id` owns (the ownership rule of [`Self::owned_sessions`]),
    /// in session id order and, within a session, in sequence order: what a
    /// session's finalization folds into the owner's still-open requests
    /// (`specs/Public-Telemetry-Badges.md` §1 item 5, "Merges observed in
    /// Git"). Rows without a payload are skipped.
    ///
    /// Only these events are read, never the rest of a session's log, so the
    /// cost follows the owner's request events rather than everything their
    /// sessions recorded: the kind filter is answered by the partial index
    /// `idx_session_events_badge_requests_v2`, which holds the request events
    /// alone ([`badge_owned_request_events_sql`]).
    ///
    /// Like [`Self::owned_sessions`] it reads `sessions`, `tasks` and
    /// `session_events` through the pool it was given: a local deployment's
    /// one database, never the hosted badge service pool.
    pub async fn owned_request_event_payloads(
        &self,
        user_id: &str,
        owns_unattributed: bool,
    ) -> Result<Vec<BadgeRequestEventPayload>> {
        let sql = portable(self.pool, &badge_owned_request_events_sql()).await?;
        let rows = sqlx::query(&sql)
            .bind(user_id)
            .bind(i64::from(owns_unattributed))
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(BadgeRequestEventPayload {
                    session_id: row.try_get("session_id")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    /// The organization of `session_id` and the creator of its task, read on
    /// `conn`; `None` for a session that has no row, or whose task has none
    /// (such a session belongs to no badge, as in [`Self::owned_sessions`]).
    ///
    /// It reads `sessions` and `tasks`, which the hosted badge service role
    /// holds nothing on: the caller passes a connection that may read them —
    /// on the hosted plane, the session organization's signed request
    /// transaction — and writes the ledger on the badge pool.
    pub async fn session_owner_on(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> Result<Option<BadgeSessionOwnership>> {
        let sql = portable_conn(
            conn,
            "SELECT CAST(s.org_id AS TEXT) AS org_id, t.created_by_user_id AS created_by \
             FROM sessions s JOIN tasks t ON t.id = s.task_id WHERE s.id = ?",
        );
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(&mut *conn).await?;
        row.map(|row| {
            let created_by: Option<String> = row.try_get("created_by")?;
            Ok(BadgeSessionOwnership {
                org_id: row.try_get("org_id")?,
                created_by_user_id: created_by
                    .map(|user| user.trim().to_string())
                    .filter(|user| !user.is_empty()),
            })
        })
        .transpose()
    }

    /// The sessions `user_id` owns that `conn` can see, with their
    /// organization, status and agent choice, in id order: the same
    /// ownership rule as [`Self::owned_sessions`], read on a connection the
    /// caller chose.
    ///
    /// On the hosted plane the badge service role holds nothing on `sessions`
    /// or `tasks`, and the request login sees one organization's rows at a
    /// time: the caller passes that organization's signed request
    /// transaction, so the rows returned are the owner's sessions in that
    /// organization alone (badge milestone M4, hosted serving).
    pub async fn owned_session_rows_on(
        conn: &mut sqlx::AnyConnection,
        user_id: &str,
        owns_unattributed: bool,
    ) -> Result<Vec<BadgeOwnedSessionRow>> {
        let sql = portable_conn(
            conn,
            "SELECT s.id AS id, CAST(s.org_id AS TEXT) AS org_id, s.status AS status, \
                    s.agent_config AS agent_config \
             FROM sessions s JOIN tasks t ON t.id = s.task_id \
             WHERE t.created_by_user_id = ? \
                OR (? = 1 AND (t.created_by_user_id IS NULL OR TRIM(t.created_by_user_id) = '')) \
             ORDER BY s.id",
        );
        let rows = sqlx::query(&sql)
            .bind(user_id)
            .bind(i64::from(owns_unattributed))
            .fetch_all(&mut *conn)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(BadgeOwnedSessionRow {
                    session_id: row.try_get("id")?,
                    org_id: row.try_get("org_id")?,
                    status: row.try_get("status")?,
                    agent_config: row.try_get("agent_config")?,
                })
            })
            .collect()
    }

    /// The JSON payloads of `session_id`'s durable events (`session_events`),
    /// in sequence order, read on `conn` (on the hosted plane, the session
    /// organization's signed request transaction, as
    /// [`Self::owned_session_rows_on`] reads the session). Rows without a
    /// payload are skipped; decoding is the caller's.
    pub async fn session_event_payloads_on(
        conn: &mut sqlx::AnyConnection,
        session_id: &str,
    ) -> Result<Vec<String>> {
        let sql = portable_conn(
            conn,
            "SELECT payload FROM session_events WHERE session_id = ? AND payload IS NOT NULL \
             ORDER BY seq ASC",
        );
        let rows = sqlx::query(&sql).bind(session_id).fetch_all(&mut *conn).await?;
        rows.iter().map(|row| Ok(row.try_get("payload")?)).collect()
    }

    /// The organizations `user_id`'s ledger rows can count under, sorted:
    /// each row's own organization and every organization that observed one
    /// (§2 "Organization of a row"). Unlike [`Self::owner_org_ids`] it reads
    /// the badge relations alone, so it runs on the hosted badge service pool.
    pub async fn ledger_org_ids(&self, user_id: &str) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            "SELECT org_id FROM badge_attributed_commits WHERE user_id = ? AND org_id IS NOT NULL \
             UNION SELECT org_id FROM badge_attributed_prs WHERE user_id = ? AND org_id IS NOT NULL \
             UNION SELECT org_id FROM badge_commit_org_observations WHERE user_id = ? \
             UNION SELECT org_id FROM badge_pr_org_observations WHERE user_id = ?",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .bind(user_id)
            .fetch_all(self.pool)
            .await?;
        let mut orgs = rows
            .iter()
            .map(|row| Ok(row.try_get("org_id")?))
            .collect::<Result<Vec<String>>>()?;
        orgs.sort();
        orgs.dedup();
        Ok(orgs)
    }

    /// The organizations `user_id`'s badge could include: those of the
    /// sessions they own ([`Self::owned_sessions`]) and those their ledger
    /// rows are counted under, sorted. The badge settings list each with
    /// whether it feeds the badge ([`ah_domain_types::telemetry_badge::BadgeOrgInclusion`]).
    pub async fn owner_org_ids(
        &self,
        user_id: &str,
        owns_unattributed: bool,
    ) -> Result<Vec<String>> {
        let mut orgs: std::collections::BTreeSet<String> = self
            .owned_sessions(user_id, owns_unattributed)
            .await?
            .into_iter()
            .map(|session| session.org_id)
            .collect();
        orgs.extend(self.ledger_org_ids(user_id).await?);
        Ok(orgs.into_iter().collect())
    }
}

/// One organization's observation of a commit
/// (`badge_commit_org_observations`), as [`BadgeLedgerStore::counted_commits`]
/// reads it.
#[derive(Debug, Clone)]
struct CommitOrgObservation {
    repo_fingerprint: String,
    /// The commit id the organization observed.
    commit_sha: String,
    org_id: String,
    patch_id_sha256: Option<String>,
    first_observed_at: u64,
    lines_added: u64,
    lines_removed: u64,
    doc_lines_delta: i64,
}

/// An organization's observation of one ledger row, as the choice of
/// [`earliest_feeding`] weighs it: the organization, its first observation
/// time, and what the row takes from it when chosen (`detail`: a commit's
/// line counts; nothing for a request).
#[derive(Debug, Clone)]
struct OrgCandidate<D> {
    org_id: String,
    observed_at: u64,
    detail: D,
}

/// The observation a ledger row counts under (§2 "Organization of a row"):
/// the earliest of `candidates` whose organization feeds the badge, the
/// smaller organization id breaking a tie so the choice does not depend on
/// read order; `None` when no feeding organization observed the row.
fn earliest_feeding<D>(
    candidates: Vec<OrgCandidate<D>>,
    exclusions: &BadgeOrgExclusions,
) -> Option<OrgCandidate<D>> {
    candidates
        .into_iter()
        .filter(|candidate| exclusions.feeds(Some(&candidate.org_id)))
        .min_by(|a, b| (a.observed_at, &a.org_id).cmp(&(b.observed_at, &b.org_id)))
}

/// What [`BadgeLedgerStore::merge_into_patch_holder`] did.
enum MergeOutcome {
    /// Two rows of one change became one.
    Merged,
    /// The commit's row already has a patch id, or no other row holds it.
    NothingToMerge,
    /// The holder vanished meanwhile; the caller starts over.
    Raced,
}

/// The owner-scoped projection of the organizations a badge owner has had a
/// session in (`badge_owner_orgs`, § "Badge Scope Across Organizations").
///
/// The hosted badge service records an organization here when it reads or
/// records one of the owner's sessions there while the owner is a member of
/// it, and reads the owner's sessions in every organization listed here
/// whether or not the membership is still live. A row is never changed or
/// deleted: leaving an organization keeps it, and only the organization's
/// opt-out or the owner's hide stops its sessions from feeding the badge.
/// A single-database deployment reads the owner's sessions without a
/// membership gate and does not use this store.
pub struct BadgeOwnerOrgStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> BadgeOwnerOrgStore<'a> {
    /// A store over `pool` (on the hosted plane, the badge service pool).
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Record that `user_id` had a session in `org_id` while a member of it,
    /// first seen at `seen_at` (Unix seconds). Idempotent: an organization
    /// already recorded keeps its first time, so concurrent or repeated
    /// writes leave one unchanged row.
    pub async fn record(&self, user_id: &str, org_id: &str, seen_at: u64) -> Result<()> {
        if user_id.trim().is_empty() || org_id.trim().is_empty() {
            return Err(Error::generic(
                "a badge owner's organization needs a user and an organization",
            ));
        }
        let sql = portable(
            self.pool,
            "INSERT INTO badge_owner_orgs (user_id, org_id, first_recorded_at) VALUES (?, ?, ?) \
             ON CONFLICT (user_id, org_id) DO NOTHING",
        )
        .await?;
        sqlx::query(&sql)
            .bind(user_id)
            .bind(org_id)
            .bind(to_i64(seen_at, "first_recorded_at")?)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// The organizations recorded for `user_id`, sorted.
    pub async fn org_ids(&self, user_id: &str) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            "SELECT org_id FROM badge_owner_orgs WHERE user_id = ? ORDER BY org_id",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        rows.iter().map(|row| Ok(row.try_get("org_id")?)).collect()
    }
}

/// Read / save operations over `org_telemetry_badge_settings`, an
/// organization's badge opt-out (§ "Badge Scope Across Organizations").
pub struct BadgeOrgSettingsStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> BadgeOrgSettingsStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Whether `org_id` opted out of badges; `false` for an organization that
    /// never set it.
    pub async fn opted_out(&self, org_id: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "SELECT badges_opt_out FROM org_telemetry_badge_settings WHERE org_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(self.pool).await?;
        Ok(match row {
            Some(row) => row.try_get::<i64, _>("badges_opt_out")? != 0,
            None => false,
        })
    }

    /// Every organization that opted out, sorted.
    pub async fn opted_out_org_ids(&self) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            "SELECT org_id FROM org_telemetry_badge_settings WHERE badges_opt_out = 1 \
             ORDER BY org_id",
        )
        .await?;
        let rows = sqlx::query(&sql).fetch_all(self.pool).await?;
        rows.iter().map(|row| Ok(row.try_get("org_id")?)).collect()
    }

    /// Set whether `org_id` opts out of badges, and drop every materialized
    /// rollup in the same transaction: any user's badge may include the
    /// organization, so the next read of each recomputes it under the new
    /// setting (§ "Rate Limiting & Pre-Computed Materialization").
    pub async fn save(&self, org_id: &str, opted_out: bool) -> Result<()> {
        if org_id.trim().is_empty() {
            return Err(Error::generic("a badge opt-out needs an organization"));
        }
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let sql = portable_conn(
            &mut tx,
            r#"
            INSERT INTO org_telemetry_badge_settings (org_id, badges_opt_out, updated_at)
            VALUES (?, ?, ?)
            ON CONFLICT (org_id) DO UPDATE SET
                badges_opt_out = excluded.badges_opt_out,
                updated_at = excluded.updated_at
            "#,
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(i64::from(opted_out))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        let sql = portable_conn(&mut tx, "DELETE FROM badge_user_rollups");
        sqlx::query(&sql).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

/// A user's materialized rollup (`badge_user_rollups`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterializedBadgeRollup {
    /// The start of the 5-minute bucket it was computed for, Unix seconds.
    pub bucket_start: u64,
    /// The settings revision it was computed under.
    pub config_revision: i64,
    /// The JSON of the rollup (aggregate counts only).
    pub rollup: String,
}

/// Read / write / invalidate operations over `badge_user_rollups`.
pub struct BadgeUserRollupStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> BadgeUserRollupStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// `user_id`'s materialized rollup, if one is stored.
    pub async fn get(&self, user_id: &str) -> Result<Option<MaterializedBadgeRollup>> {
        let sql = portable(
            self.pool,
            "SELECT bucket_start, config_revision, rollup FROM badge_user_rollups \
             WHERE user_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(user_id).fetch_optional(self.pool).await?;
        row.map(|row| {
            Ok(MaterializedBadgeRollup {
                bucket_start: to_u64(row.try_get("bucket_start")?, "bucket start")?,
                config_revision: row.try_get("config_revision")?,
                rollup: row.try_get("rollup")?,
            })
        })
        .transpose()
    }

    /// Store `rollup` as `user_id`'s materialized rollup, replacing any
    /// earlier one.
    pub async fn put(&self, user_id: &str, rollup: &MaterializedBadgeRollup) -> Result<()> {
        let now = db_now(self.pool).await?;
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO badge_user_rollups
                (user_id, bucket_start, config_revision, rollup, computed_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (user_id) DO UPDATE SET
                bucket_start = excluded.bucket_start,
                config_revision = excluded.config_revision,
                rollup = excluded.rollup,
                computed_at = excluded.computed_at
            "#,
        )
        .await?;
        sqlx::query(&sql)
            .bind(user_id)
            .bind(to_i64(rollup.bucket_start, "bucket start")?)
            .bind(rollup.config_revision)
            .bind(&rollup.rollup)
            .bind(now)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Drop `user_id`'s materialized rollup, so the next read recomputes it.
    /// Returns whether one was stored.
    pub async fn invalidate(&self, user_id: &str) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::invalidate_on(&mut conn, user_id).await
    }

    /// [`Self::invalidate`] on a caller-owned connection or transaction (the
    /// settings save runs it in its own transaction).
    pub async fn invalidate_on(conn: &mut sqlx::AnyConnection, user_id: &str) -> Result<bool> {
        let sql = portable_conn(conn, "DELETE FROM badge_user_rollups WHERE user_id = ?");
        let done = sqlx::query(&sql).bind(user_id).execute(&mut *conn).await?;
        Ok(done.rows_affected() > 0)
    }
}
