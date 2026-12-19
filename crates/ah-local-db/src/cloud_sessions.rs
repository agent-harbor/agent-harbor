// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session registry's table (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Registry (CLD-AREQ1)"). Migrations `20261125000100_cloud_sessions` and
//! `20261126000200_cloud_session_lands` (the `lands` column, § "What `land`
//! records").
//!
//! One row per `(org_id, session_id)`. The same store serves both copies of
//! the registry:
//!
//! - the **local fallback**, in the CLI's own database
//!   (`Database::default_path()`), written first by every command that reads
//!   a session ([`CloudSessionStore::merge`]), with the `shared` marker
//!   cleared on every change until the hub acknowledges it
//!   ([`CloudSessionStore::unshared`], [`CloudSessionStore::merge_from_hub`]);
//! - the **hub's store**, served as `/api/v1/cloud-sessions`
//!   ([`CloudSessionStore::exchange`]).
//!
//! A row is written only through the record's one merge rule
//! ([`merge_cloud_session`]), applied inside the transaction that holds the
//! row. A merge the rule refuses (two different values of a launch fact) is
//! [`crate::Error::CloudSessionConflict`] and writes nothing; a batch is all or
//! nothing. No column holds secret material: records are validated
//! ([`CloudSessionRecord::validate`]) before they are written.

use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, CloudSessionState, merge_cloud_session,
};
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// How often a write that lost a race (a concurrent first insert of the same
/// session) is retried.
const WRITE_ATTEMPTS: usize = 5;

const COLUMNS: &str = "session_id, url, account, repo, revision, branches, batch_id, task_key, \
                       launch_host, state, state_detail, worker_status, status_line, title, \
                       created_at_ms, last_event_at_ms, observed_at_ms, last_event_seq, lands, shared, \
                       service";

/// Whose copy a merged record came from, which decides the `shared` marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A write made on this database (a device's command, or a device's
    /// record posted to the hub): a changed row is not yet shared.
    Local,
    /// The hub's answer, merged back on a device: the row is shared when it
    /// equals the hub's record.
    Hub,
    /// The hub's own store: its rows are the shared copy.
    HubStore,
}

/// A stored record and its `shared` marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCloudSession {
    /// The record.
    pub record: CloudSessionRecord,
    /// Whether the hub holds this record (device copy only; the hub's own
    /// rows are always `true`).
    pub shared: bool,
}

/// The cloud-session registry table.
pub struct CloudSessionStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CloudSessionStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// The record of `session_id`, if stored.
    pub async fn get(&self, org_id: &str, session_id: &str) -> Result<Option<StoredCloudSession>> {
        let sql = portable(
            self.pool,
            &format!("SELECT {COLUMNS} FROM cloud_sessions WHERE org_id = ? AND session_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(stored_of_row).transpose()
    }

    /// Every record of `org_id` that passes `filter`, ordered by session id.
    pub async fn list(
        &self,
        org_id: &str,
        filter: &CloudSessionFilter,
    ) -> Result<Vec<StoredCloudSession>> {
        let mut sql = format!("SELECT {COLUMNS} FROM cloud_sessions WHERE org_id = ?");
        if filter.account.is_some() {
            sql.push_str(" AND account = ?");
        }
        if filter.batch_id.is_some() {
            sql.push_str(" AND batch_id = ?");
        }
        if filter.state.is_some() {
            sql.push_str(" AND state = ?");
        }
        if filter.service.is_some() {
            // A row that names no service is Claude Code's (CENV-M4).
            sql.push_str(" AND (service = ? OR (service = '' AND ? = 'claude'))");
        }
        sql.push_str(" ORDER BY session_id");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account) = &filter.account {
            query = query.bind(account.as_str());
        }
        if let Some(batch_id) = &filter.batch_id {
            query = query.bind(batch_id.as_str());
        }
        if let Some(state) = filter.state {
            query = query.bind(state.as_str());
        }
        if let Some(service) = &filter.service {
            query = query.bind(service.as_str()).bind(service.as_str());
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(stored_of_row).collect()
    }

    /// The device's records the hub has not acknowledged, ordered by
    /// session id.
    pub async fn unshared(&self, org_id: &str) -> Result<Vec<CloudSessionRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM cloud_sessions WHERE org_id = ? AND shared = 0 \
                 ORDER BY session_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(|row| stored_of_row(row).map(|stored| stored.record)).collect()
    }

    /// A local write: merge `record` into the stored one ([`merge_cloud_session`])
    /// at `now_ms` and answer the merged record. A change clears the row's
    /// `shared` marker. A refused merge is
    /// [`crate::Error::CloudSessionConflict`]; an invalid record is
    /// [`crate::Error::CloudSessionInvalid`]; neither writes anything.
    pub async fn merge(
        &self,
        org_id: &str,
        record: &CloudSessionRecord,
        now_ms: i64,
    ) -> Result<CloudSessionRecord> {
        let merged = self
            .merge_all(org_id, std::slice::from_ref(record), now_ms, Origin::Local)
            .await?;
        Ok(merged.into_iter().next().expect("one record in, one out"))
    }

    /// The hub's side of `POST /api/v1/cloud-sessions`: merge every record of
    /// `incoming` in one transaction, all or nothing, and answer the merged
    /// record of each, in the order given (a session posted twice is merged
    /// twice and answered twice).
    pub async fn exchange(
        &self,
        org_id: &str,
        incoming: &[CloudSessionRecord],
        now_ms: i64,
    ) -> Result<Vec<CloudSessionRecord>> {
        self.merge_all(org_id, incoming, now_ms, Origin::HubStore).await
    }

    /// A device merging the hub's answer back: merge each record, all or
    /// nothing, and mark each row shared when the merged row equals the
    /// hub's record (a row holding something the hub lacks stays unshared).
    pub async fn merge_from_hub(
        &self,
        org_id: &str,
        answer: &[CloudSessionRecord],
        now_ms: i64,
    ) -> Result<Vec<CloudSessionRecord>> {
        self.merge_all(org_id, answer, now_ms, Origin::Hub).await
    }

    async fn merge_all(
        &self,
        org_id: &str,
        records: &[CloudSessionRecord],
        now_ms: i64,
        origin: Origin,
    ) -> Result<Vec<CloudSessionRecord>> {
        // All or nothing: one invalid record refuses the batch before any write.
        for record in records {
            record.validate().map_err(crate::Error::CloudSessionInvalid)?;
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
                    tracing::debug!(attempt, %reason, "cloud session write lost a race; retrying");
                }
                Err(crate::Error::Database(sqlx::Error::Database(database)))
                    if attempt < WRITE_ATTEMPTS && database.is_unique_violation() =>
                {
                    tracing::debug!(attempt, "cloud session write lost a race; retrying");
                }
                // Dropping the transaction rolls every merge of the batch back.
                Err(error) => return Err(error),
            }
        }
    }
}

/// The merge of `record` on `conn`, inside the caller's transaction. The
/// first statement is a write, so on SQLite the transaction takes the writer
/// lock before it reads, and on PostgreSQL the row stays locked until the
/// commit.
async fn merge_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    record: &CloudSessionRecord,
    now_ms: i64,
    origin: Origin,
) -> Result<CloudSessionRecord> {
    let lock = portable_conn(
        &mut *conn,
        "UPDATE cloud_sessions SET updated_at_ms = updated_at_ms \
         WHERE org_id = ? AND session_id = ?",
    );
    sqlx::query(&lock)
        .bind(org_id)
        .bind(record.session_id.as_str())
        .execute(&mut *conn)
        .await?;
    let select = portable_conn(
        &mut *conn,
        &format!("SELECT {COLUMNS} FROM cloud_sessions WHERE org_id = ? AND session_id = ?"),
    );
    let current = sqlx::query(&select)
        .bind(org_id)
        .bind(record.session_id.as_str())
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(stored_of_row)
        .transpose()?;
    let merged = match &current {
        Some(current) => merge_cloud_session(&current.record, record)
            .map_err(crate::Error::CloudSessionConflict)?,
        None => record.clone(),
    };
    // Two valid copies can merge into a record past a limit: the branch
    // union of two lists of up to MAX_BRANCHES each. Such a row could never
    // be sent or merged again, so the merge is refused like an invalid
    // record. The union's size does not depend on the order the copies
    // arrive in, so the refusal does not either.
    merged.validate().map_err(crate::Error::CloudSessionInvalid)?;
    let changed = current.as_ref().is_none_or(|current| current.record != merged);
    let shared = match origin {
        Origin::HubStore => true,
        Origin::Hub => merged == *record,
        // A replay keeps the marker; a change waits for the hub.
        Origin::Local => current.as_ref().is_some_and(|current| current.shared) && !changed,
    };
    if !changed && current.as_ref().map(|current| current.shared) == Some(shared) {
        return Ok(merged);
    }
    let branches = serde_json::to_string(&merged.branches)?;
    let lands = serde_json::to_string(&merged.lands)?;
    let upsert = portable_conn(
        &mut *conn,
        &format!(
            "INSERT INTO cloud_sessions (org_id, {COLUMNS}, updated_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id) DO {}",
            if current.is_some() {
                "UPDATE SET url = excluded.url, account = excluded.account, \
                 repo = excluded.repo, revision = excluded.revision, \
                 branches = excluded.branches, batch_id = excluded.batch_id, \
                 task_key = excluded.task_key, launch_host = excluded.launch_host, \
                 state = excluded.state, state_detail = excluded.state_detail, \
                 worker_status = excluded.worker_status, status_line = excluded.status_line, \
                 title = excluded.title, created_at_ms = excluded.created_at_ms, \
                 last_event_at_ms = excluded.last_event_at_ms, \
                 observed_at_ms = excluded.observed_at_ms, \
                 last_event_seq = excluded.last_event_seq, lands = excluded.lands, \
                 shared = excluded.shared, service = excluded.service, \
                 updated_at_ms = excluded.updated_at_ms"
            } else {
                // The row was absent when read; a concurrent first insert
                // makes this one a no-op, retried as a lost race.
                "NOTHING"
            }
        ),
    );
    let written = sqlx::query(&upsert)
        .bind(org_id)
        .bind(merged.session_id.as_str())
        .bind(merged.url.as_str())
        .bind(merged.account.as_str())
        .bind(merged.repo.as_str())
        .bind(merged.revision.as_str())
        .bind(branches)
        .bind(merged.batch_id.as_str())
        .bind(merged.task_key.as_str())
        .bind(merged.launch_host.as_str())
        .bind(merged.state.as_str())
        .bind(merged.state_detail.as_str())
        .bind(merged.worker_status.as_str())
        .bind(merged.status_line.as_str())
        .bind(merged.title.as_str())
        .bind(merged.created_at_ms)
        .bind(merged.last_event_at_ms)
        .bind(merged.observed_at_ms)
        .bind(merged.last_event_seq)
        .bind(lands)
        .bind(i64::from(shared))
        .bind(merged.service.as_str())
        .bind(now_ms)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if written != 1 {
        return Err(crate::Error::Conflict(
            "concurrent first write of a cloud session".to_string(),
        ));
    }
    Ok(merged)
}

fn stored_of_row(row: &sqlx::any::AnyRow) -> Result<StoredCloudSession> {
    let session_id: String = row.try_get("session_id")?;
    let bad = |what: &str| crate::Error::Generic(format!("cloud session row {session_id}: {what}"));
    let state: String = row.try_get("state")?;
    let state = CloudSessionState::parse(&state).ok_or_else(|| bad("an unknown state"))?;
    let branches: String = row.try_get("branches")?;
    let branches: Vec<String> =
        serde_json::from_str(&branches).map_err(|_| bad("branches that are not a JSON list"))?;
    let lands: String = row.try_get("lands")?;
    let lands = serde_json::from_str(&lands).map_err(|_| bad("lands that are not a JSON list"))?;
    let shared: i64 = row.try_get("shared")?;
    Ok(StoredCloudSession {
        record: CloudSessionRecord {
            url: row.try_get("url")?,
            account: row.try_get("account")?,
            repo: row.try_get("repo")?,
            revision: row.try_get("revision")?,
            branches,
            batch_id: row.try_get("batch_id")?,
            task_key: row.try_get("task_key")?,
            launch_host: row.try_get("launch_host")?,
            state,
            state_detail: row.try_get("state_detail")?,
            worker_status: row.try_get("worker_status")?,
            status_line: row.try_get("status_line")?,
            title: row.try_get("title")?,
            created_at_ms: row.try_get("created_at_ms")?,
            last_event_at_ms: row.try_get("last_event_at_ms")?,
            observed_at_ms: row.try_get("observed_at_ms")?,
            last_event_seq: row.try_get("last_event_seq")?,
            lands,
            service: row.try_get("service")?,
            session_id,
        },
        shared: shared != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::TestLog;
    use crate::{Database, PoolConfig};
    use ah_domain_types::cloud_session::{
        CloudLandStatus, CloudLandStep, CloudSessionLand, MAX_BRANCHES,
    };

    fn record(session_id: &str, seq: i64) -> CloudSessionRecord {
        CloudSessionRecord {
            session_id: session_id.to_string(),
            url: format!("https://claude.ai/code/{session_id}"),
            account: "work".to_string(),
            repo: "org/repo".to_string(),
            batch_id: "batch-1".to_string(),
            state: CloudSessionState::Running,
            worker_status: "running".to_string(),
            observed_at_ms: 1_000 + seq,
            last_event_seq: Some(seq),
            ..CloudSessionRecord::default()
        }
    }

    /// The device copy: a change clears `shared`, a replay keeps it, the
    /// hub's answer sets it, a conflict writes nothing and a batch is all or
    /// nothing; the rows outlive the process. Real SQLite file, no mock.
    #[tokio::test]
    async fn cloud_sessions_merge_mark_shared_and_refuse_conflicts() {
        let mut log = TestLog::new("cloud-sessions-store");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");
        let org = "0";
        {
            let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("open");
            let store = CloudSessionStore::new(db.pool());
            let first = record("session_a", 1);
            assert_eq!(store.merge(org, &first, 5).await.unwrap(), first);
            assert_eq!(store.unshared(org).await.unwrap(), vec![first.clone()]);
            store.merge_from_hub(org, std::slice::from_ref(&first), 6).await.unwrap();
            assert!(
                store.unshared(org).await.unwrap().is_empty(),
                "the hub holds it"
            );
            store.merge(org, &first, 7).await.unwrap();
            assert!(
                store.unshared(org).await.unwrap().is_empty(),
                "a replay keeps the marker"
            );

            let mut newer = record("session_a", 2);
            newer.branches = vec!["claude/x".to_string()];
            newer.account = String::new();
            let merged = store.merge(org, &newer, 8).await.unwrap();
            assert_eq!(merged.account, "work", "a launch fact is set once");
            assert_eq!(merged.last_event_seq, Some(2));
            assert_eq!(store.unshared(org).await.unwrap(), vec![merged.clone()]);

            // A conflicting batch: nothing of it is written.
            let mut conflicting = record("session_a", 3);
            conflicting.repo = "org/other".to_string();
            let error = store
                .exchange(org, &[record("session_b", 1), conflicting], 9)
                .await
                .expect_err("refused");
            log.record(format!("conflict: {error}"));
            match error {
                crate::Error::CloudSessionConflict(conflict) => {
                    assert_eq!(conflict.session_id, "session_a");
                    assert_eq!(conflict.field, "repo");
                }
                other => panic!("not a conflict: {other}"),
            }
            assert!(
                store.get(org, "session_b").await.unwrap().is_none(),
                "all or nothing"
            );
            assert_eq!(
                store.get(org, "session_a").await.unwrap().unwrap().record,
                merged
            );

            // `lands` round-trips through its JSON column and is joined per
            // key: an older entry of the same key does not replace a newer.
            let landing = |at: i64, step: CloudLandStep| CloudSessionLand {
                target_repo: "github.com/org/repo".to_string(),
                target_branch: "agents".to_string(),
                source: "branch:claude/x".to_string(),
                step,
                status: CloudLandStatus::Ok,
                landed_commit: "0123abc".to_string(),
                updated_at_ms: at,
                ..CloudSessionLand::default()
            };
            let landed = CloudSessionRecord {
                lands: vec![landing(20, CloudLandStep::Done)],
                ..merged.clone()
            };
            store.merge(org, &landed, 9).await.unwrap();
            let older = CloudSessionRecord {
                lands: vec![landing(10, CloudLandStep::Fetch)],
                ..merged.clone()
            };
            let merged = store.merge(org, &older, 9).await.unwrap();
            assert_eq!(merged.lands, [landing(20, CloudLandStep::Done)]);
            assert_eq!(
                store.get(org, "session_a").await.unwrap().unwrap().record,
                merged
            );

            // An invalid record is refused before any write.
            let mut invalid = record("session_c", 1);
            invalid.title = "two\nlines".to_string();
            assert!(matches!(
                store.merge(org, &invalid, 10).await,
                Err(crate::Error::CloudSessionInvalid(_))
            ));

            // Two valid copies whose branch union passes the limit: the
            // merge is refused and the stored row is kept as it was.
            let branches = |prefix: &str| -> Vec<String> {
                (0..MAX_BRANCHES).map(|n| format!("claude/{prefix}-{n:03}")).collect()
            };
            let mut full = record("session_d", 1);
            full.branches = branches("a");
            store.merge(org, &full, 11).await.unwrap();
            let mut other_half = record("session_d", 2);
            other_half.branches = branches("b");
            assert_eq!(other_half.validate(), Ok(()), "valid on its own");
            match store.exchange(org, &[other_half], 12).await {
                Err(crate::Error::CloudSessionInvalid(invalid)) => {
                    log.record(format!("union past the limit: {invalid}"));
                    assert_eq!(invalid.field, "branches");
                }
                other => panic!("a union past the limit was not refused: {other:?}"),
            }
            assert_eq!(
                store.get(org, "session_d").await.unwrap().unwrap().record,
                full,
                "nothing written"
            );
        }
        let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("reopen");
        let store = CloudSessionStore::new(db.pool());
        store.merge(org, &record("session_b", 1), 11).await.unwrap();
        let mut idle = record("cse_c", 1);
        idle.state = CloudSessionState::Idle;
        idle.account = "home".to_string();
        store.merge(org, &idle, 12).await.unwrap();
        let all = store.list(org, &CloudSessionFilter::default()).await.unwrap();
        log.record(format!("after the restart: {all:?}"));
        assert_eq!(
            all.iter().map(|s| s.record.session_id.as_str()).collect::<Vec<_>>(),
            ["cse_c", "session_a", "session_b", "session_d"]
        );
        let by_account = store
            .list(
                org,
                &CloudSessionFilter {
                    account: Some("home".to_string()),
                    ..CloudSessionFilter::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_account.len(), 1);
        let by_state = store
            .list(
                org,
                &CloudSessionFilter {
                    state: Some(CloudSessionState::Running),
                    batch_id: Some("batch-1".to_string()),
                    ..CloudSessionFilter::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(by_state.len(), 3);
        assert!(store.list("1", &CloudSessionFilter::default()).await.unwrap().is_empty());
    }

    /// The `service` column (CENV-M4): stored and read back, a launch fact
    /// (a second value is a conflict and writes nothing), and a filter on
    /// `claude` also matches rows that name no service, as every row
    /// written before the column did. Real SQLite file, no mock.
    #[tokio::test]
    async fn cloud_sessions_keep_the_service_and_filter_by_it() {
        let mut log = TestLog::new("cloud-sessions-service");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.db");
        let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("open");
        let store = CloudSessionStore::new(db.pool());
        let org = "0";

        store.merge(org, &record("session_legacy", 1), 10).await.unwrap();
        let mut cursor = record("bc-cursor-agent-1", 1);
        cursor.service = "cursor".to_string();
        store.merge(org, &cursor, 11).await.unwrap();

        let read = store.get(org, "bc-cursor-agent-1").await.unwrap().unwrap();
        assert_eq!(read.record.service, "cursor");
        let legacy = store.get(org, "session_legacy").await.unwrap().unwrap();
        assert_eq!(
            legacy.record.service, "",
            "a record that names none keeps none"
        );

        let by = |service: &str| CloudSessionFilter {
            service: Some(service.to_string()),
            ..CloudSessionFilter::default()
        };
        let ids = |rows: Vec<StoredCloudSession>| {
            rows.into_iter().map(|s| s.record.session_id).collect::<Vec<_>>()
        };
        assert_eq!(
            ids(store.list(org, &by("claude")).await.unwrap()),
            ["session_legacy"]
        );
        assert_eq!(
            ids(store.list(org, &by("cursor")).await.unwrap()),
            ["bc-cursor-agent-1"]
        );
        assert!(store.list(org, &by("codex")).await.unwrap().is_empty());

        let mut moved = cursor.clone();
        moved.service = "codex".to_string();
        moved.last_event_seq = Some(2);
        match store.merge(org, &moved, 12).await {
            Err(crate::Error::CloudSessionConflict(conflict)) => {
                log.record(format!("service conflict: {conflict}"));
                assert_eq!(conflict.field, "service");
            }
            other => panic!("a second service was not refused: {other:?}"),
        }
        assert_eq!(
            store.get(org, "bc-cursor-agent-1").await.unwrap().unwrap().record.service,
            "cursor"
        );
    }
}
