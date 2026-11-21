// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The repository state fetcher's model (`specs/Repository-State-Fetcher.md`
//! § "The published model"; milestone RSF-M1).
//!
//! The fetcher (`crates/ah-repository-fetcher`) keeps, per organization and
//! remote, the remote's branches and their tips, its default branch and that
//! branch's tip, a `generation` that increments on every change of either,
//! and the state of its last round. Consumers read the model through the
//! fetcher's `RepositoryState`; nothing but the fetcher writes it.
//!
//! # One transaction per round
//!
//! [`RepositoryFetcherStore::record_round`] applies one round's result to one
//! remote — its branches, default branch, generation, state, timestamps and
//! next due time — in one transaction, and answers what changed, so the
//! fetcher notifies only after the commit and a reader never sees half a
//! round. The transaction first touches the remote's row, which takes
//! SQLite's writer lock (and PostgreSQL's row lock) before anything is read,
//! so two rounds of one remote that race (two daemons on one database) are
//! serialized rather than interleaved.
//!
//! # Privacy
//!
//! URLs are stored with user info removed (the caller redacts them; see
//! `ah_git_remote_identity::redact_user_info`): a credential embedded in a
//! remote URL is used by Git but never written here (§ "Privacy").
//!
//! # Interests and retained commits
//!
//! A consumer may register **interest** in a remote, with an expiry, so the
//! fetcher keeps it in its set and active although no checkout of it is in
//! use ([`RepositoryFetcherStore::register_interest`]), and may **keep** a
//! commit in the remote's mirror under a key of its own
//! ([`RepositoryFetcherStore::record_keep`]); the fetcher pins a kept commit
//! at `<N>/keep/<consumer>/<commit>` while any key of that consumer holds it
//! (§ "Reading and subscribing").
//!
//! # Scheduling state
//!
//! The scheduler reads which remotes are due ([`RepositoryFetcherStore::due_remotes`]),
//! moves a remote between tiers, makes one due at once (a nudge, or the end of
//! an offline period), and records an offline attempt without counting it as
//! a failure ([`RepositoryFetcherStore::record_offline`]). It learns which
//! checkouts were used recently from the daemon's own records
//! ([`RepositoryFetcherStore::checkout_activity`]).
//!
//! # Hosted PostgreSQL
//!
//! The five tables are written only by the product background login
//! (`REPOSITORY_FETCHER_PRIVILEGES` in `crates/ah-migrate/src/lib.rs`), like
//! the workspace feed's sweep state; every key leads with `org_id`.

use std::collections::BTreeMap;

use sqlx::{AnyPool, Row};

use crate::db_time::{db_now_conn, db_now_plus_conn};
use crate::dialect::portable_conn;

/// What can go wrong reading or writing the model.
#[derive(Debug, thiserror::Error)]
pub enum RepositoryFetcherStoreError {
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    /// A JSON column could not be (de)serialized.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    /// A stored row is not one this code wrote.
    #[error("malformed repository fetcher row: {0}")]
    Malformed(String),
    /// The remote a round or a mapping names is not registered.
    #[error("remote {0} is not registered")]
    UnknownRemote(String),
}

/// Result alias of this module.
pub type RepositoryFetcherStoreResult<T> = Result<T, RepositoryFetcherStoreError>;

/// Where a remote's objects are fetched to (§ "Where it fetches").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MirrorKind {
    /// A bare mirror the daemon (or server) owns.
    Daemon,
    /// The user's existing Reprobuild clone cache (RSF-M1 stage 3).
    ReprobuildPool,
}

impl MirrorKind {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Daemon => "daemon",
            Self::ReprobuildPool => "reprobuild_pool",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "daemon" => Some(Self::Daemon),
            "reprobuild_pool" => Some(Self::ReprobuildPool),
            _ => None,
        }
    }
}

/// The state of a remote's last round (§ "The published model").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteState {
    /// Registered; no round has finished yet.
    Pending,
    /// The last round succeeded.
    Ok,
    /// Git reported an authentication failure (or, for SSH on a daemon with
    /// no usable agent, the missing agent).
    AuthRequired,
    /// The remote reported that the repository does not exist.
    NotFound,
    /// The remote could not be reached (name resolution, connection).
    Unreachable,
    /// The probe or the fetch outlived its timeout and was killed.
    TimedOut,
    /// The machine is offline (set by the scheduler).
    Offline,
    /// Any other failure.
    Error,
}

impl RemoteState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ok => "ok",
            Self::AuthRequired => "auth_required",
            Self::NotFound => "not_found",
            Self::Unreachable => "unreachable",
            Self::TimedOut => "timed_out",
            Self::Offline => "offline",
            Self::Error => "error",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "pending" => Self::Pending,
            "ok" => Self::Ok,
            "auth_required" => Self::AuthRequired,
            "not_found" => Self::NotFound,
            "unreachable" => Self::Unreachable,
            "timed_out" => Self::TimedOut,
            "offline" => Self::Offline,
            "error" => Self::Error,
            _ => return None,
        })
    }
}

/// How often a remote is fetched (§ "Which repositories", "Activity tiers").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteTier {
    /// Fetched every `interval`.
    Active,
    /// Fetched every `dormant-interval`.
    Dormant,
}

impl RemoteTier {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Dormant => "dormant",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "dormant" => Some(Self::Dormant),
            _ => None,
        }
    }
}

/// A remote to register (or refresh the URLs of).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRegistration<'a> {
    /// The remote's identifier within the organization.
    pub remote_id: &'a str,
    /// Its canonical `host/path` form, `None` for a local path.
    pub canonical_remote: Option<&'a str>,
    /// The URL to show (user info removed).
    pub display_url: &'a str,
    /// Every URL it is fetched from (user info removed).
    pub fetch_urls: &'a [String],
    /// Which mirror location holds it.
    pub mirror_kind: MirrorKind,
    /// Its activity tier on first registration (later rounds keep the
    /// stored tier; the scheduler moves it).
    pub tier: RemoteTier,
}

/// One remote's stored model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRecord {
    /// The owning organization.
    pub org_id: String,
    /// The remote's identifier within the organization.
    pub remote_id: String,
    /// Its canonical form, `None` for a local path.
    pub canonical_remote: Option<String>,
    /// The URL shown (user info removed).
    pub display_url: String,
    /// The URLs it is fetched from (user info removed).
    pub fetch_urls: Vec<String>,
    /// The URL that last succeeded (user info removed).
    pub last_fetch_url: Option<String>,
    /// Which mirror location holds it.
    pub mirror_kind: MirrorKind,
    /// Its default branch, `None` when the remote advertises none.
    pub default_branch: Option<String>,
    /// The default branch's tip.
    pub default_tip: Option<String>,
    /// Increments on every change of a tip or of the default branch.
    pub generation: i64,
    /// The state of its last round.
    pub state: RemoteState,
    /// The last failure's reason (Git's own), `None` after a success.
    pub last_error: Option<String>,
    /// When a round last ran.
    pub last_attempt_at: Option<String>,
    /// When a round last succeeded: "this state was true at".
    pub confirmed_at: Option<String>,
    /// When the model last changed.
    pub changed_at: Option<String>,
    /// Failed rounds since the last success.
    pub consecutive_failures: i64,
    /// When the next round is due.
    pub next_due_at: Option<String>,
    /// Its activity tier.
    pub tier: RemoteTier,
}

/// What a round observed, to record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoundOutcome {
    /// The round succeeded: the remote's current branches and default branch.
    Success {
        /// The default branch the probe advertised, `None` when none.
        default_branch: Option<String>,
        /// Every branch's tip, as read back from the mirror.
        tips: BTreeMap<String, String>,
        /// The URL that succeeded (user info removed).
        fetch_url: Option<String>,
        /// Seconds from now until the next round.
        next_due_in_secs: i64,
    },
    /// The round failed; the model's branches are kept.
    Failure {
        /// The failure's class.
        state: RemoteState,
        /// Git's reason (or the fetcher's, for a missing SSH agent).
        error: String,
        /// How long the remote waits before its next round
        /// ([`backoff_secs`], applied to the failure count read inside the
        /// round's transaction).
        backoff: BackoffSettings,
    },
}

/// The parameters of a failed round's backoff ([`backoff_secs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackoffSettings {
    /// The remote's interval, in seconds.
    pub interval_secs: i64,
    /// The longest backoff, in seconds.
    pub max_backoff_secs: i64,
    /// Go to the longest backoff at once (`auth_required`, `not_found`).
    pub straight_to_max: bool,
}

/// Seconds until a failed remote's next round: `min(interval ×
/// 2^(failures-1), max-backoff)`, or `max-backoff` at once for a failure
/// retrying cannot fix (§ "Scheduling, limits, failure and offline",
/// "Backoff"; the shape `crates/ah-starting-point/src/branch_maintenance.rs`
/// uses). `failures` counts this failure (the first is `1`).
pub fn backoff_secs(failures: i64, settings: &BackoffSettings) -> i64 {
    let max = settings.max_backoff_secs.max(0);
    if settings.straight_to_max {
        return max;
    }
    let exponent = u32::try_from(failures.saturating_sub(1).clamp(0, 62)).unwrap_or(62);
    let factor = 1_i64.checked_shl(exponent).unwrap_or(i64::MAX);
    settings.interval_secs.max(0).saturating_mul(factor).min(max)
}

/// One branch's move in a round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchMove {
    /// The branch (without `refs/heads/`).
    pub branch: String,
    /// Its tip before the round, `None` when it is new.
    pub old: Option<String>,
    /// Its tip after the round, `None` when it was deleted.
    pub new: Option<String>,
}

/// What [`RepositoryFetcherStore::record_round`] committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoundRecorded {
    /// The default branch before and after, when it changed.
    pub default_branch: Option<(Option<String>, Option<String>)>,
    /// Every branch that moved, appeared or disappeared, by name.
    pub branches: Vec<BranchMove>,
    /// The default branch's tip before and after, when it changed.
    pub default_tip: Option<(Option<String>, Option<String>)>,
    /// The state before and after, when it changed.
    pub state: Option<(RemoteState, RemoteState)>,
    /// The remote's record after the round.
    pub record: RemoteRecord,
}

impl RoundRecorded {
    /// Whether the model changed (and so `generation` incremented).
    pub fn model_changed(&self) -> bool {
        self.default_branch.is_some() || self.default_tip.is_some() || !self.branches.is_empty()
    }
}

/// A checkout's named remote and the remote it fetches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutRemote {
    /// The checkout's path.
    pub checkout_path: String,
    /// The Git remote's name in the checkout (`origin`).
    pub remote_name: String,
    /// The remote it maps to.
    pub remote_id: String,
    /// The workspace root the checkout belongs to, when known.
    pub workspace_root: Option<String>,
    /// The enrolled workspace's id, when enrolled.
    pub workspace_id: Option<String>,
    /// When the mapping was last observed.
    pub last_seen_at: String,
}

const REMOTE_COLUMNS: &str = "org_id, remote_id, canonical_remote, display_url, fetch_urls, \
     last_fetch_url, mirror_kind, default_branch, default_tip, generation, state, last_error, \
     last_attempt_at, confirmed_at, changed_at, consecutive_failures, next_due_at, tier";

fn malformed(what: &str, value: &str) -> RepositoryFetcherStoreError {
    RepositoryFetcherStoreError::Malformed(format!("{what} {value:?}"))
}

fn remote_from_row(row: &sqlx::any::AnyRow) -> RepositoryFetcherStoreResult<RemoteRecord> {
    let fetch_urls: String = row.try_get("fetch_urls")?;
    let mirror_kind: String = row.try_get("mirror_kind")?;
    let state: String = row.try_get("state")?;
    let tier: String = row.try_get("tier")?;
    Ok(RemoteRecord {
        org_id: row.try_get("org_id")?,
        remote_id: row.try_get("remote_id")?,
        canonical_remote: row.try_get("canonical_remote")?,
        display_url: row.try_get("display_url")?,
        fetch_urls: serde_json::from_str(&fetch_urls)?,
        last_fetch_url: row.try_get("last_fetch_url")?,
        mirror_kind: MirrorKind::parse(&mirror_kind)
            .ok_or_else(|| malformed("mirror_kind", &mirror_kind))?,
        default_branch: row.try_get("default_branch")?,
        default_tip: row.try_get("default_tip")?,
        generation: row.try_get("generation")?,
        state: RemoteState::parse(&state).ok_or_else(|| malformed("state", &state))?,
        last_error: row.try_get("last_error")?,
        last_attempt_at: row.try_get("last_attempt_at")?,
        confirmed_at: row.try_get("confirmed_at")?,
        changed_at: row.try_get("changed_at")?,
        consecutive_failures: row.try_get("consecutive_failures")?,
        next_due_at: row.try_get("next_due_at")?,
        tier: RemoteTier::parse(&tier).ok_or_else(|| malformed("tier", &tier))?,
    })
}

async fn remote_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    remote_id: &str,
) -> RepositoryFetcherStoreResult<Option<RemoteRecord>> {
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT {REMOTE_COLUMNS} FROM repository_remotes WHERE org_id = ? AND remote_id = ?"
        ),
    );
    sqlx::query(&sql)
        .bind(org_id)
        .bind(remote_id)
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(remote_from_row)
        .transpose()
}

async fn branches_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    remote_id: &str,
) -> RepositoryFetcherStoreResult<BTreeMap<String, String>> {
    let sql = portable_conn(
        conn,
        "SELECT branch, tip FROM repository_remote_branches WHERE org_id = ? AND remote_id = ?",
    );
    let rows = sqlx::query(&sql).bind(org_id).bind(remote_id).fetch_all(&mut *conn).await?;
    rows.iter()
        .map(|row| Ok((row.try_get("branch")?, row.try_get("tip")?)))
        .collect()
}

/// The repository fetcher's model, on a pool.
#[derive(Debug, Clone, Copy)]
pub struct RepositoryFetcherStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> RepositoryFetcherStore<'a> {
    /// The store on `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Register a remote, or refresh the URLs and mirror location of one
    /// already registered (its model and state are kept). Answers its record.
    pub async fn register_remote(
        &self,
        org_id: &str,
        registration: &RemoteRegistration<'_>,
    ) -> RepositoryFetcherStoreResult<RemoteRecord> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let urls = serde_json::to_string(registration.fetch_urls)?;
        let upsert = portable_conn(
            &mut tx,
            "INSERT INTO repository_remotes (org_id, remote_id, canonical_remote, display_url, \
               fetch_urls, mirror_kind, generation, state, consecutive_failures, tier, \
               created_at) \
             VALUES (?, ?, ?, ?, ?, ?, 0, 'pending', 0, ?, ?) \
             ON CONFLICT (org_id, remote_id) DO UPDATE SET \
               canonical_remote = excluded.canonical_remote, \
               display_url = excluded.display_url, fetch_urls = excluded.fetch_urls, \
               mirror_kind = excluded.mirror_kind",
        );
        sqlx::query(&upsert)
            .bind(org_id)
            .bind(registration.remote_id)
            .bind(registration.canonical_remote)
            .bind(registration.display_url)
            .bind(&urls)
            .bind(registration.mirror_kind.as_str())
            .bind(registration.tier.as_str())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        let record =
            remote_on(&mut tx, org_id, registration.remote_id).await?.ok_or_else(|| {
                RepositoryFetcherStoreError::UnknownRemote(registration.remote_id.into())
            })?;
        tx.commit().await?;
        Ok(record)
    }

    /// One remote's record.
    pub async fn remote(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<Option<RemoteRecord>> {
        let mut conn = self.pool.acquire().await?;
        remote_on(&mut conn, org_id, remote_id).await
    }

    /// Every remote of the organization, by identifier.
    pub async fn remotes(&self, org_id: &str) -> RepositoryFetcherStoreResult<Vec<RemoteRecord>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {REMOTE_COLUMNS} FROM repository_remotes WHERE org_id = ? \
                 ORDER BY remote_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(remote_from_row).collect()
    }

    /// The remotes with canonical form `canonical` (one, unless the form
    /// was registered under more than one identifier).
    pub async fn by_canonical(
        &self,
        org_id: &str,
        canonical: &str,
    ) -> RepositoryFetcherStoreResult<Vec<RemoteRecord>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {REMOTE_COLUMNS} FROM repository_remotes \
                 WHERE org_id = ? AND canonical_remote = ? ORDER BY remote_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(canonical).fetch_all(&mut *conn).await?;
        rows.iter().map(remote_from_row).collect()
    }

    /// One remote's branches and their tips.
    pub async fn branches(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<BTreeMap<String, String>> {
        let mut conn = self.pool.acquire().await?;
        branches_on(&mut conn, org_id, remote_id).await
    }

    /// Record one round of one remote in one transaction, and answer what
    /// changed. A success replaces the remote's branches with `tips`, sets its
    /// default branch and tip, increments `generation` when any of them
    /// changed, and resets the failure count; a failure keeps the model and
    /// counts the failure. Both set the state, the attempt time and the next
    /// due time.
    pub async fn record_round(
        &self,
        org_id: &str,
        remote_id: &str,
        outcome: &RoundOutcome,
    ) -> RepositoryFetcherStoreResult<RoundRecorded> {
        let mut tx = self.pool.begin().await?;
        // Take the writer lock (SQLite) / the row lock (PostgreSQL) before
        // reading, so a racing round of the same remote waits for this one.
        let touch = portable_conn(
            &mut tx,
            "UPDATE repository_remotes SET generation = generation \
             WHERE org_id = ? AND remote_id = ?",
        );
        let touched = sqlx::query(&touch).bind(org_id).bind(remote_id).execute(&mut *tx).await?;
        if touched.rows_affected() == 0 {
            return Err(RepositoryFetcherStoreError::UnknownRemote(
                remote_id.to_string(),
            ));
        }
        let before = remote_on(&mut tx, org_id, remote_id)
            .await?
            .ok_or_else(|| RepositoryFetcherStoreError::UnknownRemote(remote_id.to_string()))?;
        let now = db_now_conn(&mut tx).await?;
        let mut recorded = RoundRecorded {
            default_branch: None,
            branches: Vec::new(),
            default_tip: None,
            state: None,
            record: before.clone(),
        };
        match outcome {
            RoundOutcome::Success {
                default_branch,
                tips,
                fetch_url,
                next_due_in_secs,
            } => {
                let old_tips = branches_on(&mut tx, org_id, remote_id).await?;
                let names: std::collections::BTreeSet<&String> =
                    old_tips.keys().chain(tips.keys()).collect();
                for branch in names {
                    let (old, new) = (old_tips.get(branch), tips.get(branch));
                    if old != new {
                        recorded.branches.push(BranchMove {
                            branch: branch.clone(),
                            old: old.cloned(),
                            new: new.cloned(),
                        });
                    }
                }
                let upsert = portable_conn(
                    &mut tx,
                    "INSERT INTO repository_remote_branches \
                     (org_id, remote_id, branch, tip, first_seen_at, changed_at) \
                     VALUES (?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (org_id, remote_id, branch) DO UPDATE SET \
                       tip = excluded.tip, changed_at = excluded.changed_at",
                );
                let delete = portable_conn(
                    &mut tx,
                    "DELETE FROM repository_remote_branches \
                     WHERE org_id = ? AND remote_id = ? AND branch = ?",
                );
                for change in &recorded.branches {
                    match &change.new {
                        Some(tip) => {
                            sqlx::query(&upsert)
                                .bind(org_id)
                                .bind(remote_id)
                                .bind(&change.branch)
                                .bind(tip)
                                .bind(&now)
                                .bind(&now)
                                .execute(&mut *tx)
                                .await?;
                        }
                        None => {
                            sqlx::query(&delete)
                                .bind(org_id)
                                .bind(remote_id)
                                .bind(&change.branch)
                                .execute(&mut *tx)
                                .await?;
                        }
                    }
                }
                let default_tip =
                    default_branch.as_ref().and_then(|branch| tips.get(branch)).cloned();
                if *default_branch != before.default_branch {
                    recorded.default_branch =
                        Some((before.default_branch.clone(), default_branch.clone()));
                }
                if default_tip != before.default_tip {
                    recorded.default_tip = Some((before.default_tip.clone(), default_tip.clone()));
                }
                let changed = recorded.model_changed();
                let due = db_now_plus_conn(&mut tx, *next_due_in_secs).await?;
                let update = portable_conn(
                    &mut tx,
                    "UPDATE repository_remotes SET default_branch = ?, default_tip = ?, \
                       generation = generation + ?, state = 'ok', last_error = NULL, \
                       last_attempt_at = ?, confirmed_at = ?, \
                       changed_at = CASE WHEN ? = 1 THEN ? ELSE changed_at END, \
                       consecutive_failures = 0, next_due_at = ?, \
                       last_fetch_url = COALESCE(?, last_fetch_url) \
                     WHERE org_id = ? AND remote_id = ?",
                );
                sqlx::query(&update)
                    .bind(default_branch.as_deref())
                    .bind(default_tip.as_deref())
                    .bind(i64::from(changed))
                    .bind(&now)
                    .bind(&now)
                    .bind(i64::from(changed))
                    .bind(&now)
                    .bind(&due)
                    .bind(fetch_url.as_deref())
                    .bind(org_id)
                    .bind(remote_id)
                    .execute(&mut *tx)
                    .await?;
            }
            RoundOutcome::Failure {
                state,
                error,
                backoff,
            } => {
                let failures = before.consecutive_failures.saturating_add(1);
                let due = db_now_plus_conn(&mut tx, backoff_secs(failures, backoff)).await?;
                let update = portable_conn(
                    &mut tx,
                    "UPDATE repository_remotes SET state = ?, last_error = ?, \
                       last_attempt_at = ?, consecutive_failures = ?, next_due_at = ? \
                     WHERE org_id = ? AND remote_id = ?",
                );
                sqlx::query(&update)
                    .bind(state.as_str())
                    .bind(error.as_str())
                    .bind(&now)
                    .bind(failures)
                    .bind(&due)
                    .bind(org_id)
                    .bind(remote_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        recorded.record = remote_on(&mut tx, org_id, remote_id)
            .await?
            .ok_or_else(|| RepositoryFetcherStoreError::UnknownRemote(remote_id.to_string()))?;
        tx.commit().await?;
        if recorded.record.state != before.state {
            recorded.state = Some((before.state, recorded.record.state));
        }
        Ok(recorded)
    }

    /// Delete a remote's model (its branches and checkout mappings go with
    /// it), when its mirror is retired (§ "Daemon-owned mirrors",
    /// `mirror-retention`). Answers whether a row was deleted.
    pub async fn delete_remote(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<bool> {
        let mut tx = self.pool.begin().await?;
        // Children first: SQLite enforces the cascade only with foreign keys
        // on, and the explicit deletes keep both backends equal.
        for table in [
            "repository_checkout_remotes",
            "repository_remote_branches",
            "repository_fetcher_interests",
            "repository_fetcher_keeps",
        ] {
            let sql = portable_conn(
                &mut tx,
                &format!("DELETE FROM {table} WHERE org_id = ? AND remote_id = ?"),
            );
            sqlx::query(&sql).bind(org_id).bind(remote_id).execute(&mut *tx).await?;
        }
        let sql = portable_conn(
            &mut tx,
            "DELETE FROM repository_remotes WHERE org_id = ? AND remote_id = ?",
        );
        let deleted = sqlx::query(&sql).bind(org_id).bind(remote_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Record that `checkout_path`'s remote `remote_name` fetches `remote_id`
    /// (registered first), now.
    pub async fn map_checkout_remote(
        &self,
        org_id: &str,
        mapping: &CheckoutRemote,
    ) -> RepositoryFetcherStoreResult<()> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO repository_checkout_remotes (org_id, checkout_path, remote_name, \
               remote_id, workspace_root, workspace_id, last_seen_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, checkout_path, remote_name) DO UPDATE SET \
               remote_id = excluded.remote_id, workspace_root = excluded.workspace_root, \
               workspace_id = excluded.workspace_id, last_seen_at = excluded.last_seen_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(&mapping.checkout_path)
            .bind(&mapping.remote_name)
            .bind(&mapping.remote_id)
            .bind(mapping.workspace_root.as_deref())
            .bind(mapping.workspace_id.as_deref())
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The remote `checkout_path`'s remote `remote_name` fetches.
    pub async fn remote_for_checkout(
        &self,
        org_id: &str,
        checkout_path: &str,
        remote_name: &str,
    ) -> RepositoryFetcherStoreResult<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT remote_id FROM repository_checkout_remotes \
             WHERE org_id = ? AND checkout_path = ? AND remote_name = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(checkout_path)
            .bind(remote_name)
            .fetch_optional(&mut *conn)
            .await?
            .map(|row| row.try_get("remote_id"))
            .transpose()?)
    }

    /// Every checkout mapping of one remote, by path and remote name.
    pub async fn checkouts_of_remote(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<Vec<CheckoutRemote>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT checkout_path, remote_name, remote_id, workspace_root, workspace_id, \
               last_seen_at FROM repository_checkout_remotes \
             WHERE org_id = ? AND remote_id = ? ORDER BY checkout_path, remote_name",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(remote_id).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(CheckoutRemote {
                    checkout_path: row.try_get("checkout_path")?,
                    remote_name: row.try_get("remote_name")?,
                    remote_id: row.try_get("remote_id")?,
                    workspace_root: row.try_get("workspace_root")?,
                    workspace_id: row.try_get("workspace_id")?,
                    last_seen_at: row.try_get("last_seen_at")?,
                })
            })
            .collect()
    }

    /// Forget every mapping of a checkout that no longer exists (§ "Which
    /// repositories": its mirror is kept until `mirror-retention`). Answers
    /// how many mappings were removed.
    pub async fn forget_checkout(
        &self,
        org_id: &str,
        checkout_path: &str,
    ) -> RepositoryFetcherStoreResult<u64> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "DELETE FROM repository_checkout_remotes WHERE org_id = ? AND checkout_path = ?",
        );
        Ok(sqlx::query(&sql)
            .bind(org_id)
            .bind(checkout_path)
            .execute(&mut *conn)
            .await?
            .rows_affected())
    }
}

/// A consumer's interest in a remote (§ "Which repositories", item 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterestRecord {
    /// The owning organization.
    pub org_id: String,
    /// The remote.
    pub remote_id: String,
    /// The consumer that registered it (`badges`).
    pub consumer: String,
    /// The consumer's own key for it (a request).
    pub interest_key: String,
    /// When it lapses unless registered again.
    pub expires_at: String,
}

/// A commit a consumer retains in a remote's mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepRecord {
    /// The remote.
    pub remote_id: String,
    /// The consumer.
    pub consumer: String,
    /// The consumer's own key for it.
    pub keep_key: String,
    /// The retained commit.
    pub commit_id: String,
}

/// When a checkout was last used, from the daemon's own records: a
/// repository the catalog lists (`repository_catalog.last_accessed`), or the
/// workspace of a task or session (`tasks.workspace_path`,
/// `sessions.workspace_path`; § "Which repositories", item 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutActivity {
    /// The owning organization.
    pub org_id: String,
    /// The checkout or workspace root, as recorded.
    pub path: String,
    /// The latest use, in Unix seconds: the catalog's access time, a task's
    /// last update, a session's end, or now for a session still running.
    /// `None` when no recorded time could be read.
    pub last_used_unix: Option<i64>,
}

/// Parse a timestamp the daemon's tables hold (RFC 3339, or SQLite's
/// `YYYY-MM-DD HH:MM:SS`) into Unix seconds.
fn unix_seconds(timestamp: &str) -> Option<i64> {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return Some(parsed.timestamp());
    }
    chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc().timestamp())
}

impl RepositoryFetcherStore<'_> {
    /// Register (or renew) `consumer`'s interest `key` in a registered remote
    /// until `ttl_secs` from now, and answer it.
    pub async fn register_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
        ttl_secs: i64,
    ) -> RepositoryFetcherStoreResult<InterestRecord> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let expires_at = db_now_plus_conn(&mut tx, ttl_secs.max(0)).await?;
        let known = remote_on(&mut tx, org_id, remote_id).await?;
        if known.is_none() {
            return Err(RepositoryFetcherStoreError::UnknownRemote(
                remote_id.to_string(),
            ));
        }
        let sql = portable_conn(
            &mut tx,
            "INSERT INTO repository_fetcher_interests (org_id, remote_id, consumer, \
               interest_key, expires_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, remote_id, consumer, interest_key) DO UPDATE SET \
               expires_at = excluded.expires_at, updated_at = excluded.updated_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(key)
            .bind(&expires_at)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(InterestRecord {
            org_id: org_id.to_string(),
            remote_id: remote_id.to_string(),
            consumer: consumer.to_string(),
            interest_key: key.to_string(),
            expires_at,
        })
    }

    /// Withdraw `consumer`'s interest `key` in a remote. Answers whether one
    /// was registered.
    pub async fn release_interest(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
    ) -> RepositoryFetcherStoreResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "DELETE FROM repository_fetcher_interests \
             WHERE org_id = ? AND remote_id = ? AND consumer = ? AND interest_key = ?",
        );
        let deleted = sqlx::query(&sql)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(key)
            .execute(&mut *conn)
            .await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Every interest that has not expired, of every organization (the
    /// scheduler serves them all), by organization and remote.
    pub async fn live_interests(&self) -> RepositoryFetcherStoreResult<Vec<InterestRecord>> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT org_id, remote_id, consumer, interest_key, expires_at \
             FROM repository_fetcher_interests WHERE expires_at > ? \
             ORDER BY org_id, remote_id, consumer, interest_key",
        );
        let rows = sqlx::query(&sql).bind(&now).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(InterestRecord {
                    org_id: row.try_get("org_id")?,
                    remote_id: row.try_get("remote_id")?,
                    consumer: row.try_get("consumer")?,
                    interest_key: row.try_get("interest_key")?,
                    expires_at: row.try_get("expires_at")?,
                })
            })
            .collect()
    }

    /// Delete every expired interest, and answer how many there were.
    pub async fn delete_expired_interests(&self) -> RepositoryFetcherStoreResult<u64> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let sql = portable_conn(
            &mut conn,
            "DELETE FROM repository_fetcher_interests WHERE expires_at <= ?",
        );
        Ok(sqlx::query(&sql).bind(&now).execute(&mut *conn).await?.rows_affected())
    }

    /// Record that `consumer` keeps `commit_id` in a registered remote's
    /// mirror under `key`. Answers whether this is the first key of that
    /// consumer to hold the commit (so the caller pins it).
    pub async fn record_keep(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
        commit_id: &str,
    ) -> RepositoryFetcherStoreResult<bool> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        if remote_on(&mut tx, org_id, remote_id).await?.is_none() {
            return Err(RepositoryFetcherStoreError::UnknownRemote(
                remote_id.to_string(),
            ));
        }
        let held = portable_conn(
            &mut tx,
            "SELECT COUNT(*) AS holders FROM repository_fetcher_keeps \
             WHERE org_id = ? AND remote_id = ? AND consumer = ? AND commit_id = ?",
        );
        let holders: i64 = sqlx::query(&held)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(commit_id)
            .fetch_one(&mut *tx)
            .await?
            .try_get("holders")?;
        let insert = portable_conn(
            &mut tx,
            "INSERT INTO repository_fetcher_keeps (org_id, remote_id, consumer, keep_key, \
               commit_id, created_at) VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, remote_id, consumer, keep_key, commit_id) DO NOTHING",
        );
        sqlx::query(&insert)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(key)
            .bind(commit_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(holders == 0)
    }

    /// Release every commit `consumer` keeps in a remote under `key`, and
    /// answer the commits no key of that consumer holds any more (so the
    /// caller unpins them), in one transaction.
    pub async fn release_keep(
        &self,
        org_id: &str,
        remote_id: &str,
        consumer: &str,
        key: &str,
    ) -> RepositoryFetcherStoreResult<Vec<String>> {
        let mut tx = self.pool.begin().await?;
        let held = portable_conn(
            &mut tx,
            "SELECT commit_id FROM repository_fetcher_keeps \
             WHERE org_id = ? AND remote_id = ? AND consumer = ? AND keep_key = ? \
             ORDER BY commit_id",
        );
        let commits: Vec<String> = sqlx::query(&held)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(key)
            .fetch_all(&mut *tx)
            .await?
            .iter()
            .map(|row| row.try_get("commit_id"))
            .collect::<Result<_, _>>()?;
        let delete = portable_conn(
            &mut tx,
            "DELETE FROM repository_fetcher_keeps \
             WHERE org_id = ? AND remote_id = ? AND consumer = ? AND keep_key = ?",
        );
        sqlx::query(&delete)
            .bind(org_id)
            .bind(remote_id)
            .bind(consumer)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        let still = portable_conn(
            &mut tx,
            "SELECT COUNT(*) AS holders FROM repository_fetcher_keeps \
             WHERE org_id = ? AND remote_id = ? AND consumer = ? AND commit_id = ?",
        );
        let mut unheld = Vec::new();
        for commit in commits {
            let holders: i64 = sqlx::query(&still)
                .bind(org_id)
                .bind(remote_id)
                .bind(consumer)
                .bind(&commit)
                .fetch_one(&mut *tx)
                .await?
                .try_get("holders")?;
            if holders == 0 {
                unheld.push(commit);
            }
        }
        tx.commit().await?;
        Ok(unheld)
    }

    /// Every commit retained in a remote's mirror, by consumer, key and
    /// commit.
    pub async fn keeps(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<Vec<KeepRecord>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT remote_id, consumer, keep_key, commit_id FROM repository_fetcher_keeps \
             WHERE org_id = ? AND remote_id = ? ORDER BY consumer, keep_key, commit_id",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(remote_id).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(KeepRecord {
                    remote_id: row.try_get("remote_id")?,
                    consumer: row.try_get("consumer")?,
                    keep_key: row.try_get("keep_key")?,
                    commit_id: row.try_get("commit_id")?,
                })
            })
            .collect()
    }

    /// Move a remote to `tier`. Answers whether it changed.
    pub async fn set_tier(
        &self,
        org_id: &str,
        remote_id: &str,
        tier: RemoteTier,
    ) -> RepositoryFetcherStoreResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "UPDATE repository_remotes SET tier = ? \
             WHERE org_id = ? AND remote_id = ? AND tier <> ?",
        );
        let updated = sqlx::query(&sql)
            .bind(tier.as_str())
            .bind(org_id)
            .bind(remote_id)
            .bind(tier.as_str())
            .execute(&mut *conn)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// Make a remote due now (a nudge, § "Nudges"), whatever its backoff.
    /// Answers whether it is registered.
    pub async fn make_due_now(
        &self,
        org_id: &str,
        remote_id: &str,
    ) -> RepositoryFetcherStoreResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let sql = portable_conn(
            &mut conn,
            "UPDATE repository_remotes SET next_due_at = ? WHERE org_id = ? AND remote_id = ?",
        );
        let updated = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(remote_id)
            .execute(&mut *conn)
            .await?;
        Ok(updated.rows_affected() > 0)
    }

    /// The remotes of every organization that are due now (never attempted,
    /// or `next_due_at` reached), soonest first, as `(org, remote)`.
    pub async fn due_remotes(&self) -> RepositoryFetcherStoreResult<Vec<(String, String)>> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT org_id, remote_id FROM repository_remotes \
             WHERE next_due_at IS NULL OR next_due_at <= ? \
             ORDER BY next_due_at IS NOT NULL, next_due_at, org_id, remote_id",
        );
        let rows = sqlx::query(&sql).bind(&now).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| Ok((row.try_get("org_id")?, row.try_get("remote_id")?)))
            .collect()
    }

    /// Make due now every remote whose last success is older than its tier's
    /// interval (`active_secs` or `dormant_secs`), or that never succeeded:
    /// what the fetcher does when the machine comes back online (§
    /// "Offline"). Answers how many it made due.
    pub async fn make_unconfirmed_due_now(
        &self,
        active_secs: i64,
        dormant_secs: i64,
    ) -> RepositoryFetcherStoreResult<u64> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(&mut tx).await?;
        let active_cutoff = db_now_plus_conn(&mut tx, -active_secs.max(0)).await?;
        let dormant_cutoff = db_now_plus_conn(&mut tx, -dormant_secs.max(0)).await?;
        let sql = portable_conn(
            &mut tx,
            "UPDATE repository_remotes SET next_due_at = ? \
             WHERE confirmed_at IS NULL \
                OR (tier = 'active' AND confirmed_at <= ?) \
                OR (tier = 'dormant' AND confirmed_at <= ?)",
        );
        let updated = sqlx::query(&sql)
            .bind(&now)
            .bind(&active_cutoff)
            .bind(&dormant_cutoff)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(updated.rows_affected())
    }

    /// Record an attempt the machine being offline defeated: the state
    /// becomes `offline` with Git's reason, the model and the failure count
    /// are kept (offline failures do not count towards a remote's backoff,
    /// § "Offline"), and so is the next due time. Answers what changed.
    pub async fn record_offline(
        &self,
        org_id: &str,
        remote_id: &str,
        error: &str,
    ) -> RepositoryFetcherStoreResult<RoundRecorded> {
        let mut tx = self.pool.begin().await?;
        let before = remote_on(&mut tx, org_id, remote_id)
            .await?
            .ok_or_else(|| RepositoryFetcherStoreError::UnknownRemote(remote_id.to_string()))?;
        let now = db_now_conn(&mut tx).await?;
        let sql = portable_conn(
            &mut tx,
            "UPDATE repository_remotes SET state = 'offline', last_error = ?, \
               last_attempt_at = ? WHERE org_id = ? AND remote_id = ?",
        );
        sqlx::query(&sql)
            .bind(error)
            .bind(&now)
            .bind(org_id)
            .bind(remote_id)
            .execute(&mut *tx)
            .await?;
        let record = remote_on(&mut tx, org_id, remote_id)
            .await?
            .ok_or_else(|| RepositoryFetcherStoreError::UnknownRemote(remote_id.to_string()))?;
        tx.commit().await?;
        Ok(RoundRecorded {
            default_branch: None,
            branches: Vec::new(),
            default_tip: None,
            state: (record.state != before.state).then_some((before.state, record.state)),
            record,
        })
    }

    /// Every organization with a registered remote.
    pub async fn org_ids(&self) -> RepositoryFetcherStoreResult<Vec<String>> {
        let mut conn = self.pool.acquire().await?;
        let rows = sqlx::query("SELECT DISTINCT org_id FROM repository_remotes ORDER BY org_id")
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(|row| Ok(row.try_get("org_id")?)).collect()
    }

    /// When each checkout and workspace the daemon knows was last used, of
    /// every organization: the catalog's repositories (SQLite only; hosted
    /// PostgreSQL has no catalog), and the workspaces of tasks and sessions.
    /// A path recorded more than once answers its latest use.
    pub async fn checkout_activity(&self) -> RepositoryFetcherStoreResult<Vec<CheckoutActivity>> {
        let mut conn = self.pool.acquire().await?;
        let now = chrono::Utc::now().timestamp();
        let mut latest: BTreeMap<(String, String), Option<i64>> = BTreeMap::new();
        let mut note = |org: String, path: String, used: Option<i64>| {
            if path.is_empty() {
                return;
            }
            let entry = latest.entry((org, path)).or_insert(None);
            if used > *entry {
                *entry = used;
            }
        };
        if !crate::db_time::conn_is_postgres(&mut conn) {
            let rows = sqlx::query(
                "SELECT org_id, path, last_accessed FROM repository_catalog \
                 WHERE vcs_type = 'git'",
            )
            .fetch_all(&mut *conn)
            .await?;
            for row in rows {
                note(
                    row.try_get("org_id")?,
                    row.try_get("path")?,
                    Some(row.try_get::<i64, _>("last_accessed")?),
                );
            }
        }
        let tasks = sqlx::query(
            "SELECT CAST(org_id AS TEXT) AS org_id, workspace_path, updated_at FROM tasks \
             WHERE workspace_path IS NOT NULL",
        )
        .fetch_all(&mut *conn)
        .await?;
        for row in tasks {
            let updated: Option<String> = row.try_get("updated_at")?;
            note(
                row.try_get("org_id")?,
                row.try_get("workspace_path")?,
                updated.as_deref().and_then(unix_seconds),
            );
        }
        let sessions = sqlx::query(
            "SELECT CAST(org_id AS TEXT) AS org_id, workspace_path, started_at, ended_at \
             FROM sessions WHERE workspace_path IS NOT NULL",
        )
        .fetch_all(&mut *conn)
        .await?;
        for row in sessions {
            let ended: Option<String> = row.try_get("ended_at")?;
            let started: String = row.try_get("started_at")?;
            // A session still running is in use now.
            let used = match ended {
                Some(ended) => unix_seconds(&ended),
                None => unix_seconds(&started).map(|_| now),
            };
            note(row.try_get("org_id")?, row.try_get("workspace_path")?, used);
        }
        Ok(latest
            .into_iter()
            .map(|((org_id, path), last_used_unix)| CheckoutActivity {
                org_id,
                path,
                last_used_unix,
            })
            .collect())
    }
}
