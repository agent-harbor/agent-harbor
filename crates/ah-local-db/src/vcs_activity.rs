// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The VCS activity metrics consumer's commit cache and last report
//! (`specs/VCS-Activity-Metrics.md` § "Computation and cost"; milestone
//! VAM-M1; migration `20261126001300_vcs_activity_metrics`).
//!
//! * [`VcsActivityCommit`] is what the consumer read of one commit in a
//!   repository state fetcher mirror, cached so a commit is diffed once over
//!   its life in the cache. A row records the file-type map and counting
//!   rules versions it was read under; the consumer ignores (and rereads) a
//!   row of another version.
//! * The **report** is the last completed pass's counts, a JSON document the
//!   consumer owns (`ah_vcs_activity::Report`); `ah vcs-activity show` and
//!   `status` read it from the daemon's database, read-only.
//!
//! # Privacy
//!
//! Author emails and repository names are private data of the local daemon;
//! nothing here feeds a badge, a public endpoint or the badge ledger
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ7).
//!
//! # Hosted PostgreSQL
//!
//! A multi-tenant server never runs the consumer, so both tables take the
//! unserved posture (`UNSERVED_TENANT_TABLES` in `crates/ah-migrate`): the
//! tenant floor with no serving authority. Every key leads with `org_id`.

use sqlx::{AnyPool, Row};

use crate::dialect::portable_conn;

/// What can go wrong reading or writing the cache.
#[derive(Debug, thiserror::Error)]
pub enum VcsActivityStoreError {
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    /// A JSON column could not be (de)serialized.
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Result alias of this module.
pub type VcsActivityStoreResult<T> = Result<T, VcsActivityStoreError>;

/// One cached commit (`vcs_activity_commits`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsActivityCommit {
    /// The organization whose mirror the commit was read in.
    pub org_id: String,
    /// The commit id (40 or 64 lowercase hex characters).
    pub commit_id: String,
    /// The file-type map version the lines were classified under.
    pub file_type_map: i64,
    /// The counting rules version the row was read under.
    pub counting_rules: i64,
    /// The author name as the commit records it (`%an`), before `.mailmap`;
    /// read only to match a `.mailmap` entry that names the commit's author
    /// (<https://git-scm.com/docs/gitmailmap>), never counted or exported.
    pub author_name: String,
    /// The author email as the commit records it (`%ae`), before `.mailmap`.
    pub author_email: String,
    /// The author date (`%at`), Unix seconds.
    pub author_date: i64,
    /// The number of parents (more than one: a merge).
    pub parents: i64,
    /// The blinded patch id, when the commit has one.
    pub patch_id_sha256: Option<String>,
    /// The private message digest, when the message is not empty.
    pub message_digest_sha256: Option<String>,
    /// The lines per file type and change kind, as the consumer encodes them
    /// (a JSON object).
    pub lines: serde_json::Value,
    /// Why the commit is counted without lines (`diff_too_large`), if so.
    pub skipped: Option<String>,
    /// When it was read, Unix seconds.
    pub cached_at: i64,
    /// When a counted branch tip last reached it, Unix seconds.
    pub last_reached_at: i64,
}

const COMMIT_COLUMNS: &str = "org_id, commit_id, file_type_map, counting_rules, author_name, \
     author_email, author_date, parents, patch_id_sha256, message_digest_sha256, lines, skipped, cached_at, \
     last_reached_at";

fn commit_from_row(row: &sqlx::any::AnyRow) -> VcsActivityStoreResult<VcsActivityCommit> {
    let lines: String = row.try_get("lines")?;
    Ok(VcsActivityCommit {
        org_id: row.try_get("org_id")?,
        commit_id: row.try_get("commit_id")?,
        file_type_map: row.try_get("file_type_map")?,
        counting_rules: row.try_get("counting_rules")?,
        author_name: row.try_get("author_name")?,
        author_email: row.try_get("author_email")?,
        author_date: row.try_get("author_date")?,
        parents: row.try_get("parents")?,
        patch_id_sha256: row.try_get("patch_id_sha256")?,
        message_digest_sha256: row.try_get("message_digest_sha256")?,
        lines: serde_json::from_str(&lines)?,
        skipped: row.try_get("skipped")?,
        cached_at: row.try_get("cached_at")?,
        last_reached_at: row.try_get("last_reached_at")?,
    })
}

/// The report key: the report spans the daemon's organizations, so it is
/// stored under the default tenant.
const REPORT_ORG: &str = crate::DEFAULT_TENANT_ID;

/// The commit cache and the last report, on a pool.
#[derive(Debug, Clone, Copy)]
pub struct VcsActivityStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> VcsActivityStore<'a> {
    /// The store on `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Every cached commit of `org_id`.
    pub async fn commits(&self, org_id: &str) -> VcsActivityStoreResult<Vec<VcsActivityCommit>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {COMMIT_COLUMNS} FROM vcs_activity_commits WHERE org_id = ? \
                 ORDER BY commit_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(commit_from_row).collect()
    }

    /// Insert or replace the cached commits `rows`, in one transaction.
    pub async fn upsert_commits(&self, rows: &[VcsActivityCommit]) -> VcsActivityStoreResult<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            &mut tx,
            &format!(
                "INSERT INTO vcs_activity_commits ({COMMIT_COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, commit_id) DO UPDATE SET \
                   file_type_map = excluded.file_type_map, \
                   counting_rules = excluded.counting_rules, \
                   author_name = excluded.author_name, \
                   author_email = excluded.author_email, \
                   author_date = excluded.author_date, \
                   parents = excluded.parents, \
                   patch_id_sha256 = excluded.patch_id_sha256, \
                   message_digest_sha256 = excluded.message_digest_sha256, \
                   lines = excluded.lines, \
                   skipped = excluded.skipped, \
                   cached_at = excluded.cached_at, \
                   last_reached_at = excluded.last_reached_at"
            ),
        );
        for row in rows {
            sqlx::query(&sql)
                .bind(&row.org_id)
                .bind(&row.commit_id)
                .bind(row.file_type_map)
                .bind(row.counting_rules)
                .bind(&row.author_name)
                .bind(&row.author_email)
                .bind(row.author_date)
                .bind(row.parents)
                .bind(row.patch_id_sha256.as_deref())
                .bind(row.message_digest_sha256.as_deref())
                .bind(serde_json::to_string(&row.lines)?)
                .bind(row.skipped.as_deref())
                .bind(row.cached_at)
                .bind(row.last_reached_at)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record that a counted branch tip reached `commit_ids` of `org_id` at
    /// `now` (Unix seconds), in one transaction.
    pub async fn mark_reached(
        &self,
        org_id: &str,
        commit_ids: &[String],
        now: i64,
    ) -> VcsActivityStoreResult<()> {
        if commit_ids.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            &mut tx,
            "UPDATE vcs_activity_commits SET last_reached_at = ? \
             WHERE org_id = ? AND commit_id = ?",
        );
        for commit_id in commit_ids {
            sqlx::query(&sql)
                .bind(now)
                .bind(org_id)
                .bind(commit_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Delete every cached commit authored before `oldest_author_date` or
    /// last reached before `unreached_since` (Unix seconds); answers how many.
    pub async fn prune(
        &self,
        oldest_author_date: i64,
        unreached_since: i64,
    ) -> VcsActivityStoreResult<u64> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "DELETE FROM vcs_activity_commits WHERE author_date < ? OR last_reached_at < ?",
        );
        Ok(sqlx::query(&sql)
            .bind(oldest_author_date)
            .bind(unreached_since)
            .execute(&mut *conn)
            .await?
            .rows_affected())
    }

    /// Store `report` as the last pass's, computed at `computed_at` (Unix
    /// seconds), replacing the previous one.
    pub async fn store_report(
        &self,
        computed_at: i64,
        report: &serde_json::Value,
    ) -> VcsActivityStoreResult<()> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO vcs_activity_reports (org_id, computed_at, report) VALUES (?, ?, ?) \
             ON CONFLICT (org_id) DO UPDATE SET computed_at = excluded.computed_at, \
               report = excluded.report",
        );
        sqlx::query(&sql)
            .bind(REPORT_ORG)
            .bind(computed_at)
            .bind(serde_json::to_string(report)?)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The last pass's report and when it was computed, if a pass completed.
    pub async fn report(&self) -> VcsActivityStoreResult<Option<(i64, serde_json::Value)>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT computed_at, report FROM vcs_activity_reports WHERE org_id = ?",
        );
        let Some(row) = sqlx::query(&sql).bind(REPORT_ORG).fetch_optional(&mut *conn).await? else {
            return Ok(None);
        };
        let report: String = row.try_get("report")?;
        Ok(Some((
            row.try_get("computed_at")?,
            serde_json::from_str(&report)?,
        )))
    }
}
