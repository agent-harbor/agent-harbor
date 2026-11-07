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
//!   counted twice.
//! - [`BadgeUserRollupStore`] — `badge_user_rollups`, the materialized rollup
//!   one 5-minute bucket serves.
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
    BadgeCommitObservation, BadgeLedgerCommit, BadgeLedgerPullRequest, BadgePullRequestAction,
    BadgePullRequestObservation, BadgePullRequestStatus, BadgeTheme, BadgeWindow,
    TelemetryBadgeConfig, TelemetryBadgeVisibility,
};
use sqlx::{AnyPool, Row};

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
     expose_codebase_totals, revision";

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
                expose_git_throughput, expose_codebase_totals, revision, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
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
                revision = user_telemetry_badge_configs.revision + 1,
                updated_at = excluded.updated_at
            RETURNING revision
            "#,
        );
        let flag = |value: bool| i64::from(value);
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
    /// An `updated` observation of a request no session opened or merged:
    /// the ledger admits no request on an update alone.
    Ignored,
}

const COMMIT_COLUMNS: &str = "repo_fingerprint, project_fingerprint, commit_sha, \
     patch_id_sha256, first_session_id, first_observed_at, last_observed_at, lines_added, \
     lines_removed, doc_lines_delta";

const PULL_REQUEST_COLUMNS: &str = "repo_fingerprint, forge_kind, pr_number, \
     first_session_id, latest_head_sha, status, forge_verified, opened_at, merged_at";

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

    /// Record that a session of `user_id` attributed `commit`.
    ///
    /// In order: the same commit id already in the ledger only widens the
    /// row's first/last observation times; otherwise the same patch id in
    /// the same repository is the same change under a new id, whose row
    /// moves to whichever id was observed last; otherwise the commit is new
    /// and counts. Lines are never re-read from a later observation, so a
    /// rebase never changes what the commit counted.
    pub async fn record_commit(
        &self,
        user_id: &str,
        commit: &BadgeCommitObservation,
    ) -> Result<CommitLedgerOutcome> {
        let observed_at = to_i64(commit.observed_at, "observation time")?;
        for _ in 0..LEDGER_WRITE_ATTEMPTS {
            // 1. The same commit id. A row recorded before its patch id was
            // known gains it here: the patch id arrives in an event of its
            // own after the commit event (`specs/Live-Upgrades.md` LU-AREQ7),
            // so a replay can see the commit first. It is not copied onto this
            // row when another row of the repository already holds it, which
            // the unique index would refuse.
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
                        ELSE patch_id_sha256 END
                WHERE user_id = ? AND repo_fingerprint = ? AND commit_sha = ?
                "#,
            )
            .await?;
            let patch_id = commit.patch_id_sha256.as_deref();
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
                .bind(user_id)
                .bind(&commit.repo_fingerprint)
                .bind(&commit.commit_sha)
                .execute(self.pool)
                .await;
            match touched {
                Ok(done) if done.rows_affected() > 0 => {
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
            if let Some(patch_id) = commit.patch_id_sha256.as_deref() {
                let sql = portable(
                    self.pool,
                    r#"
                    UPDATE badge_attributed_commits SET
                        commit_sha = CASE WHEN last_observed_at <= ? THEN ?
                                          ELSE commit_sha END,
                        first_observed_at = CASE WHEN first_observed_at > ? THEN ?
                                                 ELSE first_observed_at END,
                        last_observed_at = CASE WHEN last_observed_at < ? THEN ?
                                                ELSE last_observed_at END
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
                    last_observed_at, lines_added, lines_removed, doc_lines_delta
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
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

    /// Record that a session of `user_id` acted on a request.
    ///
    /// `opened` and `merged` create the row or fold into it: the earliest
    /// opening and merge times are kept, `merged` is final, and the head
    /// moves to the most recently observed one. `updated` only refreshes the
    /// head of a request the ledger already has (§ "Commit & PR
    /// Deduplication Ledger": the ledger's states are `opened` and
    /// `merged`).
    pub async fn record_pull_request(
        &self,
        user_id: &str,
        request: &BadgePullRequestObservation,
    ) -> Result<PullRequestLedgerOutcome> {
        let observed_at = to_i64(request.observed_at, "observation time")?;
        let number = to_i64(request.pr_number, "request number")?;
        let head = request.head_sha.as_deref().filter(|head| !head.is_empty());
        let head_at = head.map(|_| observed_at);
        let status = match request.action {
            BadgePullRequestAction::Opened => BadgePullRequestStatus::Opened,
            BadgePullRequestAction::Merged => BadgePullRequestStatus::Merged,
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
                return Ok(if updated.rows_affected() > 0 {
                    PullRequestLedgerOutcome::HeadUpdated
                } else {
                    PullRequestLedgerOutcome::Ignored
                });
            }
        };
        let (opened_at, merged_at) = match status {
            BadgePullRequestStatus::Opened => (Some(observed_at), None),
            BadgePullRequestStatus::Merged => (None, Some(observed_at)),
        };
        // The DO UPDATE right-hand sides name the stored row by its table
        // name and the new values by `excluded`, the spelling SQLite and
        // PostgreSQL share.
        let sql = portable(
            self.pool,
            r#"
            INSERT INTO badge_attributed_prs (
                user_id, repo_fingerprint, forge_kind, pr_number, first_session_id,
                latest_head_sha, latest_head_observed_at, status, forge_verified,
                opened_at, merged_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)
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
            .execute(self.pool)
            .await?;
        Ok(PullRequestLedgerOutcome::Recorded)
    }

    /// Every commit in `user_id`'s ledger, oldest first.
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
                    repo_fingerprint: row.try_get("repo_fingerprint")?,
                    project_fingerprint: row.try_get("project_fingerprint")?,
                    commit_sha: row.try_get("commit_sha")?,
                    patch_id_sha256: row.try_get("patch_id_sha256")?,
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

    /// Every request in `user_id`'s ledger.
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

    /// The sessions `user_id` owns: those of the tasks they created
    /// (`tasks.created_by_user_id`, the per-user attribution key), in id
    /// order. A session of a task with no recorded creator belongs to no
    /// user's badge.
    pub async fn user_session_ids(&self, user_id: &str) -> Result<Vec<String>> {
        let sql = portable(
            self.pool,
            "SELECT s.id AS id FROM sessions s JOIN tasks t ON t.id = s.task_id \
             WHERE t.created_by_user_id = ? ORDER BY s.id",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(user_id).fetch_all(self.pool).await?;
        rows.iter().map(|row| Ok(row.try_get("id")?)).collect()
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
