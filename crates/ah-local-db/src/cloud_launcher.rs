// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session launcher's tables (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: preflight, launcher and depletion policy (CLD-M3)"). Migration
//! `20261126000300_cloud_launcher`.
//!
//! * [`CloudAccountRecordStore`]: preflight results and usage readings
//!   (`cloud_account_records`), the device's copy and the hub's, written only
//!   through [`merge_account_record`] inside the transaction that holds the
//!   row, with the `shared` marker of the device copy kept as
//!   `cloud_sessions` keeps it (§ "Records in the registry");
//! * [`CloudLaunchStore`]: the host gate's own log of launches
//!   (`cloud_launches`, § "Device tables"), which the hub does not serve.
//!
//! No column holds secret material: account records are validated before
//! they are written, and the launch log's text is fitted by its caller.

use ah_domain_types::cloud_account::{
    CloudAccountRecord, CloudAccountRecordKind, CloudAccountUsageRecord, CloudPreflightRecord,
    merge_account_record,
};
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// How often a write that lost a race (a concurrent first insert of the same
/// key) is retried.
const WRITE_ATTEMPTS: usize = 5;

/// Whose copy a merged record came from, which decides the `shared` marker
/// (as in `cloud_sessions`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A write made on this database: a changed row is not yet shared.
    Local,
    /// The hub's answer merged back on a device: shared when the merged row
    /// equals the hub's copy.
    Hub,
    /// The hub's own store: its rows are the shared copy.
    HubStore,
}

/// The account records of `cloud_account_records`.
pub struct CloudAccountRecordStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CloudAccountRecordStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Merge `records`, written on this database, all or nothing, and answer
    /// the merged copy of each. A change clears the row's `shared` marker. An
    /// invalid record is [`crate::Error::CloudAccountInvalid`] and nothing is
    /// written.
    pub async fn merge(
        &self,
        org_id: &str,
        records: &[CloudAccountRecord],
        now_ms: i64,
    ) -> Result<Vec<CloudAccountRecord>> {
        self.merge_all(org_id, records, now_ms, Origin::Local).await
    }

    /// The hub's side of the exchange: merge `incoming`, all or nothing, and
    /// answer the merged copy of each, in the order given.
    pub async fn exchange(
        &self,
        org_id: &str,
        incoming: &[CloudAccountRecord],
        now_ms: i64,
    ) -> Result<Vec<CloudAccountRecord>> {
        self.merge_all(org_id, incoming, now_ms, Origin::HubStore).await
    }

    /// A device merging the hub's answer (or listing) back: each row is
    /// marked shared when the merged copy equals the hub's.
    pub async fn merge_from_hub(
        &self,
        org_id: &str,
        answer: &[CloudAccountRecord],
        now_ms: i64,
    ) -> Result<Vec<CloudAccountRecord>> {
        self.merge_all(org_id, answer, now_ms, Origin::Hub).await
    }

    /// The records of `org_id` the hub has not acknowledged, preflights first,
    /// each kind by account and host.
    pub async fn unshared(&self, org_id: &str) -> Result<Vec<CloudAccountRecord>> {
        self.select(org_id, None, true).await
    }

    /// Every record of `org_id` (of one account when `account` is given),
    /// preflights first, each kind by account and host.
    pub async fn list(
        &self,
        org_id: &str,
        account: Option<&str>,
    ) -> Result<Vec<CloudAccountRecord>> {
        self.select(org_id, account, false).await
    }

    /// The preflight records of `account`, newest first.
    pub async fn preflights(
        &self,
        org_id: &str,
        account: &str,
    ) -> Result<Vec<CloudPreflightRecord>> {
        let mut preflights: Vec<CloudPreflightRecord> = self
            .list(org_id, Some(account))
            .await?
            .into_iter()
            .filter_map(|record| match record {
                CloudAccountRecord::Preflight(p) => Some(p),
                CloudAccountRecord::Usage(_) => None,
            })
            .collect();
        preflights.sort_by(|a, b| b.checked_at_ms.cmp(&a.checked_at_ms).then(a.host.cmp(&b.host)));
        Ok(preflights)
    }

    /// The usage reading of `account`, if any.
    pub async fn usage(
        &self,
        org_id: &str,
        account: &str,
    ) -> Result<Option<CloudAccountUsageRecord>> {
        Ok(self
            .list(org_id, Some(account))
            .await?
            .into_iter()
            .find_map(|record| match record {
                CloudAccountRecord::Usage(u) => Some(u),
                CloudAccountRecord::Preflight(_) => None,
            }))
    }

    async fn select(
        &self,
        org_id: &str,
        account: Option<&str>,
        unshared_only: bool,
    ) -> Result<Vec<CloudAccountRecord>> {
        let mut sql =
            "SELECT kind, account, body FROM cloud_account_records WHERE org_id = ?".to_string();
        if account.is_some() {
            sql.push_str(" AND account = ?");
        }
        if unshared_only {
            sql.push_str(" AND shared = 0");
        }
        sql.push_str(" ORDER BY kind, account, host");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account) = account {
            query = query.bind(account);
        }
        query.fetch_all(self.pool).await?.iter().map(record_of_row).collect()
    }

    async fn merge_all(
        &self,
        org_id: &str,
        records: &[CloudAccountRecord],
        now_ms: i64,
        origin: Origin,
    ) -> Result<Vec<CloudAccountRecord>> {
        for record in records {
            record.validate().map_err(crate::Error::CloudAccountInvalid)?;
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut tx = self.pool.begin().await?;
            let mut merged = Vec::with_capacity(records.len());
            let mut outcome = Ok(());
            for record in records {
                match merge_on(tx.as_mut(), org_id, record, now_ms, origin).await {
                    Ok(record) => merged.push(record),
                    Err(error) => {
                        outcome = Err(error);
                        break;
                    }
                }
            }
            match outcome {
                Ok(()) => {
                    tx.commit().await?;
                    return Ok(merged);
                }
                Err(crate::Error::Conflict(reason)) if attempt < WRITE_ATTEMPTS => {
                    tracing::debug!(attempt, %reason, "cloud account write lost a race; retrying");
                }
                Err(crate::Error::Database(sqlx::Error::Database(database)))
                    if attempt < WRITE_ATTEMPTS && database.is_unique_violation() =>
                {
                    tracing::debug!(attempt, "cloud account write lost a race; retrying");
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// The merge of `record` on `conn`, inside the caller's transaction (the
/// first statement is a write, so the row is locked before it is read).
async fn merge_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    record: &CloudAccountRecord,
    now_ms: i64,
    origin: Origin,
) -> Result<CloudAccountRecord> {
    let kind = record.kind().as_str();
    let (account, host) = record.key();
    let lock = portable_conn(
        &mut *conn,
        "UPDATE cloud_account_records SET updated_at_ms = updated_at_ms \
         WHERE org_id = ? AND kind = ? AND account = ? AND host = ?",
    );
    sqlx::query(&lock)
        .bind(org_id)
        .bind(kind)
        .bind(account)
        .bind(host)
        .execute(&mut *conn)
        .await?;
    let select = portable_conn(
        &mut *conn,
        "SELECT kind, account, body, shared FROM cloud_account_records \
         WHERE org_id = ? AND kind = ? AND account = ? AND host = ?",
    );
    let current = sqlx::query(&select)
        .bind(org_id)
        .bind(kind)
        .bind(account)
        .bind(host)
        .fetch_optional(&mut *conn)
        .await?;
    let current = match current {
        Some(row) => {
            let shared: i64 = row.try_get("shared")?;
            Some((record_of_row(&row)?, shared != 0))
        }
        None => None,
    };
    let merged = match &current {
        Some((stored, _)) => merge_account_record(stored, record)
            .map_err(|e| crate::Error::Generic(format!("cloud account record: {e}")))?,
        None => record.clone(),
    };
    let changed = current.as_ref().is_none_or(|(stored, _)| *stored != merged);
    let shared = match origin {
        Origin::HubStore => true,
        Origin::Hub => merged == *record,
        Origin::Local => current.as_ref().is_some_and(|(_, shared)| *shared) && !changed,
    };
    if !changed && current.as_ref().map(|(_, shared)| *shared) == Some(shared) {
        return Ok(merged);
    }
    let upsert = portable_conn(
        &mut *conn,
        &format!(
            "INSERT INTO cloud_account_records \
             (org_id, kind, account, host, at_ms, body, shared, updated_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, kind, account, host) DO {}",
            if current.is_some() {
                "UPDATE SET at_ms = excluded.at_ms, body = excluded.body, \
                 shared = excluded.shared, updated_at_ms = excluded.updated_at_ms"
            } else {
                "NOTHING"
            }
        ),
    );
    let written = sqlx::query(&upsert)
        .bind(org_id)
        .bind(kind)
        .bind(account)
        .bind(host)
        .bind(merged.at_ms())
        .bind(merged.canonical_json())
        .bind(i64::from(shared))
        .bind(now_ms)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if written != 1 {
        return Err(crate::Error::Conflict(
            "concurrent first write of a cloud account record".to_string(),
        ));
    }
    Ok(merged)
}

fn record_of_row(row: &sqlx::any::AnyRow) -> Result<CloudAccountRecord> {
    let kind: String = row.try_get("kind")?;
    let account: String = row.try_get("account")?;
    let body: String = row.try_get("body")?;
    let bad = |what: String| crate::Error::Generic(format!("cloud account row {account}: {what}"));
    if kind == CloudAccountRecordKind::Preflight.as_str() {
        serde_json::from_str(&body)
            .map(CloudAccountRecord::Preflight)
            .map_err(|e| bad(format!("preflight body: {e}")))
    } else if kind == CloudAccountRecordKind::Usage.as_str() {
        serde_json::from_str(&body)
            .map(CloudAccountRecord::Usage)
            .map_err(|e| bad(format!("usage body: {e}")))
    } else {
        Err(bad(format!("unknown kind {kind:?}")))
    }
}

// ---------------------------------------------------------------------------
// The launch log

/// A launch's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudLaunchOutcome {
    /// Started and not yet ended.
    Running,
    /// `claude --cloud` created the session.
    Launched,
    /// It ended without a session.
    Failed,
}

impl CloudLaunchOutcome {
    /// The stored name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Launched => "launched",
            Self::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "running" => Some(Self::Running),
            "launched" => Some(Self::Launched),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// A launch to start (one `cloud_launches` row).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewCloudLaunch {
    pub host: String,
    pub account: String,
    pub batch_id: String,
    pub task_key: String,
    pub repo: String,
    pub started_at_ms: i64,
    /// The `seven_day` reading the launch was decided by.
    pub usage_observed_at_ms: Option<i64>,
    pub usage_utilization: Option<f64>,
    pub usage_resets_at_ms: Option<i64>,
}

/// How a launch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudLaunchEnd {
    pub outcome: CloudLaunchOutcome,
    /// The revision it started from; empty when it failed before the clone.
    pub revision: String,
    /// The session it created; empty without one.
    pub session_id: String,
    /// One line the caller has fitted (no secret).
    pub detail: String,
    pub finished_at_ms: i64,
}

/// A `cloud_launches` row.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudLaunchRow {
    pub launch_id: i64,
    pub host: String,
    pub account: String,
    pub batch_id: String,
    pub task_key: String,
    pub repo: String,
    pub revision: String,
    pub started_at_ms: i64,
    pub finished_at_ms: Option<i64>,
    pub outcome: CloudLaunchOutcome,
    pub session_id: String,
    pub detail: String,
    pub usage_observed_at_ms: Option<i64>,
    pub usage_utilization: Option<f64>,
    pub usage_resets_at_ms: Option<i64>,
}

const LAUNCH_COLUMNS: &str = "launch_id, host, account, batch_id, task_key, repo, revision, \
                              started_at_ms, finished_at_ms, outcome, session_id, detail, \
                              usage_observed_at_ms, usage_utilization, usage_resets_at_ms";

/// The host gate's launch log.
pub struct CloudLaunchStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CloudLaunchStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Records a launch as started and answers its id.
    pub async fn start(&self, org_id: &str, launch: &NewCloudLaunch) -> Result<i64> {
        let sql = portable(
            self.pool,
            "INSERT INTO cloud_launches (org_id, host, account, batch_id, task_key, repo, \
             started_at_ms, outcome, usage_observed_at_ms, usage_utilization, \
             usage_resets_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, 'running', ?, ?, ?) \
             RETURNING launch_id",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(launch.host.as_str())
            .bind(launch.account.as_str())
            .bind(launch.batch_id.as_str())
            .bind(launch.task_key.as_str())
            .bind(launch.repo.as_str())
            .bind(launch.started_at_ms)
            .bind(launch.usage_observed_at_ms)
            .bind(launch.usage_utilization)
            .bind(launch.usage_resets_at_ms)
            .fetch_one(self.pool)
            .await?;
        Ok(row.try_get("launch_id")?)
    }

    /// Records the end of launch `launch_id` ([`CloudLaunchEnd`]).
    pub async fn finish(&self, org_id: &str, launch_id: i64, end: &CloudLaunchEnd) -> Result<()> {
        let sql = portable(
            self.pool,
            "UPDATE cloud_launches SET outcome = ?, revision = ?, session_id = ?, detail = ?, \
             finished_at_ms = ? WHERE org_id = ? AND launch_id = ?",
        )
        .await?;
        sqlx::query(&sql)
            .bind(end.outcome.as_str())
            .bind(end.revision.as_str())
            .bind(end.session_id.as_str())
            .bind(end.detail.as_str())
            .bind(end.finished_at_ms)
            .bind(org_id)
            .bind(launch_id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// When the newest launch of `host` started, if any.
    pub async fn last_start(&self, org_id: &str, host: &str) -> Result<Option<i64>> {
        let sql = portable(
            self.pool,
            "SELECT MAX(started_at_ms) AS last FROM cloud_launches WHERE org_id = ? AND host = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(host).fetch_one(self.pool).await?;
        Ok(row.try_get::<Option<i64>, _>("last")?)
    }

    /// The launches of `account`, oldest first.
    pub async fn of_account(&self, org_id: &str, account: &str) -> Result<Vec<CloudLaunchRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {LAUNCH_COLUMNS} FROM cloud_launches WHERE org_id = ? AND account = ? \
                 ORDER BY started_at_ms, launch_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(account).fetch_all(self.pool).await?;
        rows.iter().map(launch_of_row).collect()
    }

    /// The launches of `host`, oldest first.
    pub async fn of_host(&self, org_id: &str, host: &str) -> Result<Vec<CloudLaunchRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {LAUNCH_COLUMNS} FROM cloud_launches WHERE org_id = ? AND host = ? \
                 ORDER BY started_at_ms, launch_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(host).fetch_all(self.pool).await?;
        rows.iter().map(launch_of_row).collect()
    }
}

fn launch_of_row(row: &sqlx::any::AnyRow) -> Result<CloudLaunchRow> {
    let outcome: String = row.try_get("outcome")?;
    Ok(CloudLaunchRow {
        launch_id: row.try_get("launch_id")?,
        host: row.try_get("host")?,
        account: row.try_get("account")?,
        batch_id: row.try_get("batch_id")?,
        task_key: row.try_get("task_key")?,
        repo: row.try_get("repo")?,
        revision: row.try_get("revision")?,
        started_at_ms: row.try_get("started_at_ms")?,
        finished_at_ms: row.try_get("finished_at_ms")?,
        outcome: CloudLaunchOutcome::parse(&outcome).ok_or_else(|| {
            crate::Error::Generic(format!("cloud launch row: unknown outcome {outcome:?}"))
        })?,
        session_id: row.try_get("session_id")?,
        detail: row.try_get("detail")?,
        usage_observed_at_ms: row.try_get("usage_observed_at_ms")?,
        usage_utilization: row.try_get("usage_utilization")?,
        usage_resets_at_ms: row.try_get("usage_resets_at_ms")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, PoolConfig};
    use ah_domain_types::cloud_account::{CloudCheckStatus, CloudPreflightCheck, CloudUsageWindow};

    fn preflight(host: &str, at: i64, passed: bool) -> CloudAccountRecord {
        CloudAccountRecord::Preflight(CloudPreflightRecord {
            account: "acct-a".into(),
            host: host.into(),
            checked_at_ms: at,
            passed,
            failed_check: if passed {
                String::new()
            } else {
                "github".into()
            },
            repos: vec!["github.com/o/r".into()],
            batch_size: 1,
            session_share: 0.003,
            session_share_source: "configured".into(),
            checks: vec![CloudPreflightCheck {
                name: "login".into(),
                status: CloudCheckStatus::Passed,
                detail: String::new(),
            }],
        })
    }

    fn reading(at: i64, utilization: f64) -> CloudAccountRecord {
        CloudAccountRecord::Usage(CloudAccountUsageRecord {
            account: "acct-a".into(),
            host: "h1".into(),
            observed_at_ms: at,
            source: "session:session_01".into(),
            five_hour: Some(CloudUsageWindow {
                utilization: 0.1,
                resets_at_ms: Some(5_000),
                status: "allowed".into(),
            }),
            seven_day: Some(CloudUsageWindow {
                utilization,
                resets_at_ms: Some(9_000),
                status: "allowed".into(),
            }),
        })
    }

    /// The device copy keeps one row per key, the newer copy wins whatever
    /// order they arrive in, a change clears `shared` and the hub's equal
    /// answer sets it; an invalid record writes nothing. Real SQLite file.
    #[tokio::test]
    async fn cloud_account_records_merge_and_share() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open_sqlite_path(&dir.path().join("state.db"), &PoolConfig::default())
            .await
            .expect("open");
        let store = CloudAccountRecordStore::new(db.pool());
        let org = "org";
        store
            .merge(
                org,
                &[
                    preflight("h1", 20, true),
                    preflight("h2", 10, false),
                    reading(30, 0.4),
                ],
                1,
            )
            .await
            .unwrap();
        // An older copy of the reading loses; a newer one wins.
        store.merge(org, &[reading(25, 0.9)], 2).await.unwrap();
        assert_eq!(
            store.usage(org, "acct-a").await.unwrap(),
            match reading(30, 0.4) {
                CloudAccountRecord::Usage(u) => Some(u),
                _ => unreachable!(),
            }
        );
        let preflights = store.preflights(org, "acct-a").await.unwrap();
        assert_eq!(
            preflights.iter().map(|p| p.host.as_str()).collect::<Vec<_>>(),
            ["h1", "h2"]
        );
        assert_eq!(store.unshared(org).await.unwrap().len(), 3);
        // The hub's equal answer marks the rows shared; a replay keeps them.
        let all = store.list(org, None).await.unwrap();
        store.merge_from_hub(org, &all, 3).await.unwrap();
        assert!(store.unshared(org).await.unwrap().is_empty());
        store.merge(org, &[reading(30, 0.4)], 4).await.unwrap();
        assert!(store.unshared(org).await.unwrap().is_empty());
        store.merge(org, &[reading(40, 0.5)], 5).await.unwrap();
        assert_eq!(store.unshared(org).await.unwrap(), vec![reading(40, 0.5)]);
        // An invalid record refuses the batch.
        let mut bad = preflight("h3", 50, true);
        if let CloudAccountRecord::Preflight(p) = &mut bad {
            p.account = "Not A Label".into();
        }
        assert!(matches!(
            store.merge(org, &[preflight("h4", 60, true), bad], 6).await,
            Err(crate::Error::CloudAccountInvalid(_))
        ));
        assert_eq!(store.preflights(org, "acct-a").await.unwrap().len(), 2);
    }

    /// The launch log answers the newest start per host and each account's
    /// launches with the reading they were decided by.
    #[tokio::test]
    async fn cloud_launches_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Database::open_sqlite_path(&dir.path().join("state.db"), &PoolConfig::default())
            .await
            .expect("open");
        let store = CloudLaunchStore::new(db.pool());
        assert_eq!(store.last_start("org", "h1").await.unwrap(), None);
        let id = store
            .start(
                "org",
                &NewCloudLaunch {
                    host: "h1".into(),
                    account: "acct-a".into(),
                    batch_id: "b".into(),
                    task_key: "k".into(),
                    repo: "https://github.com/o/r".into(),
                    started_at_ms: 100,
                    usage_observed_at_ms: Some(90),
                    usage_utilization: Some(0.25),
                    usage_resets_at_ms: Some(9_000),
                },
            )
            .await
            .unwrap();
        store
            .finish(
                "org",
                id,
                &CloudLaunchEnd {
                    outcome: CloudLaunchOutcome::Launched,
                    revision: "abc".into(),
                    session_id: "session_01".into(),
                    detail: String::new(),
                    finished_at_ms: 150,
                },
            )
            .await
            .unwrap();
        assert_eq!(store.last_start("org", "h1").await.unwrap(), Some(100));
        let rows = store.of_account("org", "acct-a").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].outcome, CloudLaunchOutcome::Launched);
        assert_eq!(rows[0].usage_utilization, Some(0.25));
        assert_eq!(rows[0].session_id, "session_01");
        assert_eq!(store.of_host("org", "h2").await.unwrap(), vec![]);
    }
}
