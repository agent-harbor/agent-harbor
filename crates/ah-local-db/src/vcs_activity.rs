// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The VCS activity metrics consumer's commit cache, last report and author
//! registry (`specs/VCS-Activity-Metrics.md` § "Computation and cost" and
//! § "The registry"; milestones VAM-M1, VAM-M3 and VAM-M4; migrations
//! `20261126001300_vcs_activity_metrics`,
//! `20261127000100_vcs_activity_authors` and
//! `20261127000200_vcs_activity_forge_import`).
//!
//! * [`VcsActivityCommit`] is what the consumer read of one commit in a
//!   repository state fetcher mirror, cached so a commit is diffed once over
//!   its life in the cache. A row records the file-type map and counting
//!   rules versions it was read under; the consumer ignores (and rereads) a
//!   row of another version.
//! * The **report** is the last completed pass's counts, a JSON document the
//!   consumer owns (`ah_vcs_activity::Report`); `ah vcs-activity show` and
//!   `status` read it from the daemon's database, read-only.
//! * The **registry**'s stored sources ([`VcsAuthorRecord`],
//!   [`VcsAuthorFeatureRecord`]): the authors and features
//!   `ah vcs-activity authors add|link` declared (source `cli`) and, from
//!   VAM-M4, the forge import's (`forge`). A feature belongs to at most one
//!   author. The configuration and self sources are not stored: the
//!   consumer reads them from the host files and the user's global Git
//!   configuration at every pass. The forge import writes only through
//!   [`VcsAuthorStore::declare_forge_author`] and
//!   [`VcsAuthorStore::link_forge`], which never replace a row another
//!   source stored, so an import never overrides what the user linked.
//! * The forge import's **lookups** ([`VcsForgeLookup`]): what it asked each
//!   forge and when, so it asks again only when a lookup is due.
//!
//! # Privacy
//!
//! Author emails and repository names are private data of the local daemon;
//! nothing here feeds a badge, a public endpoint or the badge ledger
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ7).
//!
//! # Hosted PostgreSQL
//!
//! A multi-tenant server never runs the consumer, so every table here takes
//! the unserved posture (`UNSERVED_TENANT_TABLES` in `crates/ah-migrate`): the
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
    /// The kind of the signing-key feature parsed from the commit's own
    /// signature (`ssh_key` or `openpgp_key`; never verified), if signed.
    pub signing_key_kind: Option<String>,
    /// That feature's normalized value.
    pub signing_key: Option<String>,
}

const COMMIT_COLUMNS: &str = "org_id, commit_id, file_type_map, counting_rules, author_name, \
     author_email, author_date, parents, patch_id_sha256, message_digest_sha256, lines, skipped, cached_at, \
     last_reached_at, signing_key_kind, signing_key";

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
        signing_key_kind: row.try_get("signing_key_kind")?,
        signing_key: row.try_get("signing_key")?,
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
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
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
                   last_reached_at = excluded.last_reached_at, \
                   signing_key_kind = excluded.signing_key_kind, \
                   signing_key = excluded.signing_key"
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
                .bind(row.signing_key_kind.as_deref())
                .bind(row.signing_key.as_deref())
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

/// The organization the registry is kept under: it spans the daemon's
/// organizations, as the report does.
const REGISTRY_ORG: &str = crate::DEFAULT_TENANT_ID;

/// One stored author (`vcs_authors`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsAuthorRecord {
    /// The author key (the `author` label; 1 to 64 of `[a-z0-9._-]`, which
    /// the caller checks).
    pub author_key: String,
    /// A name for display, never exported.
    pub display_name: Option<String>,
    /// The source that declared it (`cli`, or `forge` from VAM-M4).
    pub source: String,
    /// When it was declared, Unix seconds.
    pub created_at: i64,
}

/// One stored feature (`vcs_author_features`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsAuthorFeatureRecord {
    /// `ssh_key`, `openpgp_key`, `forge_account` or `email`.
    pub kind: String,
    /// The normalized value.
    pub value: String,
    /// The author it belongs to.
    pub author_key: String,
    /// The source that linked it.
    pub source: String,
    /// When it was linked, Unix seconds.
    pub observed_at: i64,
    /// Display data (a forge login), never exported.
    pub display: Option<String>,
}

/// One forge import lookup (`vcs_forge_lookups`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcsForgeLookup {
    /// The forge's host (`github.com`, `gitlab.com`).
    pub forge: String,
    /// `self`, `email` or `keys`.
    pub kind: String,
    /// The email or forge account asked about (empty for `self`).
    pub subject: String,
    /// When, Unix seconds.
    pub looked_up_at: i64,
    /// `found` or `not_found`.
    pub outcome: String,
}

/// The registry's stored sources, on a pool.
#[derive(Debug, Clone, Copy)]
pub struct VcsAuthorStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> VcsAuthorStore<'a> {
    /// The store on `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Every stored author, by key.
    pub async fn authors(&self) -> VcsActivityStoreResult<Vec<VcsAuthorRecord>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT author_key, display_name, source, created_at FROM vcs_authors \
             WHERE org_id = ? ORDER BY author_key",
        );
        let rows = sqlx::query(&sql).bind(REGISTRY_ORG).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(VcsAuthorRecord {
                    author_key: row.try_get("author_key")?,
                    display_name: row.try_get("display_name")?,
                    source: row.try_get("source")?,
                    created_at: row.try_get("created_at")?,
                })
            })
            .collect()
    }

    /// Every stored feature, by kind and value.
    pub async fn features(&self) -> VcsActivityStoreResult<Vec<VcsAuthorFeatureRecord>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT kind, value, author_key, source, observed_at, display \
             FROM vcs_author_features WHERE org_id = ? ORDER BY kind, value",
        );
        let rows = sqlx::query(&sql).bind(REGISTRY_ORG).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(VcsAuthorFeatureRecord {
                    kind: row.try_get("kind")?,
                    value: row.try_get("value")?,
                    author_key: row.try_get("author_key")?,
                    source: row.try_get("source")?,
                    observed_at: row.try_get("observed_at")?,
                    display: row.try_get("display")?,
                })
            })
            .collect()
    }

    /// Declare `author`, or update its display name (and source) when it
    /// exists; its creation time stays the first.
    pub async fn upsert_author(&self, author: &VcsAuthorRecord) -> VcsActivityStoreResult<()> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO vcs_authors (org_id, author_key, display_name, source, created_at) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (org_id, author_key) DO UPDATE SET \
               display_name = COALESCE(excluded.display_name, vcs_authors.display_name), \
               source = excluded.source",
        );
        sqlx::query(&sql)
            .bind(REGISTRY_ORG)
            .bind(&author.author_key)
            .bind(author.display_name.as_deref())
            .bind(&author.source)
            .bind(author.created_at)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Link `feature` to its author, replacing the stored owner of the same
    /// `(kind, value)` (a feature belongs to at most one author); answers the
    /// author it belonged to before, if another.
    pub async fn link(
        &self,
        feature: &VcsAuthorFeatureRecord,
    ) -> VcsActivityStoreResult<Option<String>> {
        let mut tx = self.pool.begin().await?;
        let select = portable_conn(
            &mut tx,
            "SELECT author_key FROM vcs_author_features WHERE org_id = ? AND kind = ? AND value = ?",
        );
        let previous: Option<String> = sqlx::query(&select)
            .bind(REGISTRY_ORG)
            .bind(&feature.kind)
            .bind(&feature.value)
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| row.try_get("author_key"))
            .transpose()?;
        let upsert = portable_conn(
            &mut tx,
            "INSERT INTO vcs_author_features \
               (org_id, kind, value, author_key, source, observed_at, display) \
             VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (org_id, kind, value) DO UPDATE SET \
               author_key = excluded.author_key, source = excluded.source, \
               observed_at = excluded.observed_at, display = excluded.display",
        );
        sqlx::query(&upsert)
            .bind(REGISTRY_ORG)
            .bind(&feature.kind)
            .bind(&feature.value)
            .bind(&feature.author_key)
            .bind(&feature.source)
            .bind(feature.observed_at)
            .bind(feature.display.as_deref())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(previous.filter(|author| *author != feature.author_key))
    }

    /// Declare `author` (source `forge`) unless an author of that key is
    /// stored already, by any source; answers whether it was added. An
    /// import never changes an author the CLI declared.
    pub async fn declare_forge_author(
        &self,
        author: &VcsAuthorRecord,
    ) -> VcsActivityStoreResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO vcs_authors (org_id, author_key, display_name, source, created_at) \
             VALUES (?, ?, ?, 'forge', ?) ON CONFLICT (org_id, author_key) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(REGISTRY_ORG)
            .bind(&author.author_key)
            .bind(author.display_name.as_deref())
            .bind(author.created_at)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Link `feature` (source `forge`) to its author unless another source
    /// stored the same `(kind, value)`: a new row is inserted, a `forge` row
    /// is moved to the author and refreshed, any other row is left as it is.
    /// Answers whether the row was written. One statement, so a CLI link
    /// written meanwhile is never overwritten.
    pub async fn link_forge(
        &self,
        feature: &VcsAuthorFeatureRecord,
    ) -> VcsActivityStoreResult<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO vcs_author_features \
               (org_id, kind, value, author_key, source, observed_at, display) \
             VALUES (?, ?, ?, ?, 'forge', ?, ?) ON CONFLICT (org_id, kind, value) DO UPDATE SET \
               author_key = excluded.author_key, observed_at = excluded.observed_at, \
               display = excluded.display \
             WHERE vcs_author_features.source = 'forge'",
        );
        let done = sqlx::query(&sql)
            .bind(REGISTRY_ORG)
            .bind(&feature.kind)
            .bind(&feature.value)
            .bind(&feature.author_key)
            .bind(feature.observed_at)
            .bind(feature.display.as_deref())
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Every lookup the forge import recorded for `forge`.
    pub async fn forge_lookups(&self, forge: &str) -> VcsActivityStoreResult<Vec<VcsForgeLookup>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT forge, kind, subject, looked_up_at, outcome FROM vcs_forge_lookups \
             WHERE org_id = ? AND forge = ? ORDER BY kind, subject",
        );
        let rows = sqlx::query(&sql).bind(REGISTRY_ORG).bind(forge).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(VcsForgeLookup {
                    forge: row.try_get("forge")?,
                    kind: row.try_get("kind")?,
                    subject: row.try_get("subject")?,
                    looked_up_at: row.try_get("looked_up_at")?,
                    outcome: row.try_get("outcome")?,
                })
            })
            .collect()
    }

    /// Record `lookup`, replacing the earlier one of its subject.
    pub async fn record_forge_lookup(&self, lookup: &VcsForgeLookup) -> VcsActivityStoreResult<()> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "INSERT INTO vcs_forge_lookups (org_id, forge, kind, subject, looked_up_at, outcome) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (org_id, forge, kind, subject) DO UPDATE SET \
               looked_up_at = excluded.looked_up_at, outcome = excluded.outcome",
        );
        sqlx::query(&sql)
            .bind(REGISTRY_ORG)
            .bind(&lookup.forge)
            .bind(&lookup.kind)
            .bind(&lookup.subject)
            .bind(lookup.looked_up_at)
            .bind(&lookup.outcome)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Remove the stored feature `(kind, value)`; answers the author it
    /// belonged to, if it was stored.
    pub async fn unlink(&self, kind: &str, value: &str) -> VcsActivityStoreResult<Option<String>> {
        let mut tx = self.pool.begin().await?;
        let select = portable_conn(
            &mut tx,
            "SELECT author_key FROM vcs_author_features WHERE org_id = ? AND kind = ? AND value = ?",
        );
        let owner: Option<String> = sqlx::query(&select)
            .bind(REGISTRY_ORG)
            .bind(kind)
            .bind(value)
            .fetch_optional(&mut *tx)
            .await?
            .map(|row| row.try_get("author_key"))
            .transpose()?;
        let delete = portable_conn(
            &mut tx,
            "DELETE FROM vcs_author_features WHERE org_id = ? AND kind = ? AND value = ?",
        );
        sqlx::query(&delete)
            .bind(REGISTRY_ORG)
            .bind(kind)
            .bind(value)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(owner)
    }
}
