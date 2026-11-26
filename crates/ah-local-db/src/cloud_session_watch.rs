// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The cloud-session watcher's state (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: events and waiting states (CLD-M4)"). Migration
//! `20261126000100_cloud_session_watch`.
//!
//! * [`CloudWatchRow`]: per session, what the watcher last published
//!   (`cloud_session_watch`);
//! * the event log (`cloud_session_events`): [`CloudWatchStore::commit_pass`]
//!   appends a pass's events in the same transaction that writes its watch
//!   rows, so a crash never leaves a state change published without its row
//!   or a row advanced without its event;
//! * per-sink delivery checkpoints (`cloud_event_sink_checkpoints`).
//!
//! The store keeps the event body as opaque JSON text; its shape is
//! `ah_claude_cloud::watch::CloudEvent`. It holds no secret material: the
//! watcher fits every text field as it fits registry fields before it gets
//! here.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

const ROW_COLUMNS: &str = "session_id, published_state, published_key, last_event_at_ms, \
                           running_seen_ms, silent_published, follow_up_reset_ms, \
                           auto_answered_request";

/// One `cloud_session_watch` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloudWatchRow {
    pub session_id: String,
    /// The kebab-case state name, `None` before the first observation.
    pub published_state: Option<String>,
    pub published_key: String,
    pub last_event_at_ms: Option<i64>,
    pub running_seen_ms: Option<i64>,
    pub silent_published: bool,
    pub follow_up_reset_ms: Option<i64>,
    pub auto_answered_request: String,
}

/// An event to append.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCloudEvent {
    pub kind: String,
    pub session_id: Option<String>,
    pub batch_id: Option<String>,
    /// When set, the event is appended only if no event of this org has the
    /// same key.
    pub dedupe_key: Option<String>,
    pub at_ms: i64,
    /// The event's JSON.
    pub body: String,
}

/// An event of the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCloudEvent {
    pub seq: i64,
    pub kind: String,
    pub session_id: Option<String>,
    pub batch_id: Option<String>,
    pub at_ms: i64,
    pub body: String,
}

/// The watcher's tables.
pub struct CloudWatchStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CloudWatchStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Every watch row of `org_id`.
    pub async fn rows(&self, org_id: &str) -> Result<Vec<CloudWatchRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {ROW_COLUMNS} FROM cloud_session_watch WHERE org_id = ? \
                 ORDER BY session_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(row_of).collect()
    }

    /// The watch row of `session_id`, if any.
    pub async fn row(&self, org_id: &str, session_id: &str) -> Result<Option<CloudWatchRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {ROW_COLUMNS} FROM cloud_session_watch \
                 WHERE org_id = ? AND session_id = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(session_id)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref().map(row_of).transpose()
    }

    /// Writes `rows` (insert or replace) and appends `events`, in one
    /// transaction. Returns the appended events with their `seq`, in order;
    /// an event whose `dedupe_key` is already in the log is skipped.
    pub async fn commit_pass(
        &self,
        org_id: &str,
        rows: &[CloudWatchRow],
        events: &[NewCloudEvent],
        now_ms: i64,
    ) -> Result<Vec<StoredCloudEvent>> {
        let mut tx = self.pool.begin().await?;
        for row in rows {
            let upsert = portable_conn(
                tx.as_mut(),
                &format!(
                    "INSERT INTO cloud_session_watch (org_id, {ROW_COLUMNS}, updated_at_ms) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT (org_id, session_id) DO UPDATE SET \
                     published_state = excluded.published_state, \
                     published_key = excluded.published_key, \
                     last_event_at_ms = excluded.last_event_at_ms, \
                     running_seen_ms = excluded.running_seen_ms, \
                     silent_published = excluded.silent_published, \
                     follow_up_reset_ms = excluded.follow_up_reset_ms, \
                     auto_answered_request = excluded.auto_answered_request, \
                     updated_at_ms = excluded.updated_at_ms"
                ),
            );
            sqlx::query(&upsert)
                .bind(org_id)
                .bind(row.session_id.as_str())
                .bind(row.published_state.as_deref())
                .bind(row.published_key.as_str())
                .bind(row.last_event_at_ms)
                .bind(row.running_seen_ms)
                .bind(i64::from(row.silent_published))
                .bind(row.follow_up_reset_ms)
                .bind(row.auto_answered_request.as_str())
                .bind(now_ms)
                .execute(tx.as_mut())
                .await?;
        }
        let mut appended = Vec::with_capacity(events.len());
        for event in events {
            let insert = portable_conn(
                tx.as_mut(),
                "INSERT INTO cloud_session_events \
                 (org_id, kind, session_id, batch_id, dedupe_key, at_ms, body) \
                 VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, dedupe_key) DO NOTHING RETURNING seq",
            );
            let seq: Option<i64> = sqlx::query(&insert)
                .bind(org_id)
                .bind(event.kind.as_str())
                .bind(event.session_id.as_deref())
                .bind(event.batch_id.as_deref())
                .bind(event.dedupe_key.as_deref())
                .bind(event.at_ms)
                .bind(event.body.as_str())
                .fetch_optional(tx.as_mut())
                .await?
                .map(|row| row.try_get::<i64, _>("seq"))
                .transpose()?;
            if let Some(seq) = seq {
                appended.push(StoredCloudEvent {
                    seq,
                    kind: event.kind.clone(),
                    session_id: event.session_id.clone(),
                    batch_id: event.batch_id.clone(),
                    at_ms: event.at_ms,
                    body: event.body.clone(),
                });
            }
        }
        tx.commit().await?;
        Ok(appended)
    }

    /// Whether an event of `org_id` carries `dedupe_key`.
    pub async fn has_dedupe_key(&self, org_id: &str, dedupe_key: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "SELECT seq FROM cloud_session_events WHERE org_id = ? AND dedupe_key = ?",
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(dedupe_key)
            .fetch_optional(self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// The highest `seq` of `org_id`'s log, 0 when it is empty.
    pub async fn head(&self, org_id: &str) -> Result<i64> {
        let sql = portable(
            self.pool,
            "SELECT MAX(seq) AS head FROM cloud_session_events WHERE org_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).fetch_one(self.pool).await?;
        Ok(row.try_get::<Option<i64>, _>("head")?.unwrap_or(0))
    }

    /// The events of `org_id` after `after_seq`, in order, at most `limit`.
    pub async fn events_after(
        &self,
        org_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> Result<Vec<StoredCloudEvent>> {
        let sql = portable(
            self.pool,
            "SELECT seq, kind, session_id, batch_id, at_ms, body FROM cloud_session_events \
             WHERE org_id = ? AND seq > ? ORDER BY seq LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(after_seq)
            .bind(limit)
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(StoredCloudEvent {
                    seq: row.try_get("seq")?,
                    kind: row.try_get("kind")?,
                    session_id: row.try_get("session_id")?,
                    batch_id: row.try_get("batch_id")?,
                    at_ms: row.try_get("at_ms")?,
                    body: row.try_get("body")?,
                })
            })
            .collect()
    }

    /// The highest `seq` delivered to `sink`, `None` for a sink never seen.
    pub async fn checkpoint(&self, org_id: &str, sink: &str) -> Result<Option<i64>> {
        let sql = portable(
            self.pool,
            "SELECT delivered_seq FROM cloud_event_sink_checkpoints WHERE org_id = ? AND sink = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(sink).fetch_optional(self.pool).await?;
        Ok(row.map(|r| r.try_get::<i64, _>("delivered_seq")).transpose()?)
    }

    /// Records that `sink` received every event up to `seq`. A checkpoint
    /// never moves backwards.
    pub async fn set_checkpoint(
        &self,
        org_id: &str,
        sink: &str,
        seq: i64,
        now_ms: i64,
    ) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO cloud_event_sink_checkpoints (org_id, sink, delivered_seq, updated_at_ms) \
             VALUES (?, ?, ?, ?) ON CONFLICT (org_id, sink) DO UPDATE SET \
             delivered_seq = CASE WHEN excluded.delivered_seq > \
             cloud_event_sink_checkpoints.delivered_seq THEN excluded.delivered_seq \
             ELSE cloud_event_sink_checkpoints.delivered_seq END, \
             updated_at_ms = excluded.updated_at_ms",
        )
        .await?;
        sqlx::query(&sql)
            .bind(org_id)
            .bind(sink)
            .bind(seq.max(0))
            .bind(now_ms)
            .execute(self.pool)
            .await?;
        Ok(())
    }
}

fn row_of(row: &sqlx::any::AnyRow) -> Result<CloudWatchRow> {
    Ok(CloudWatchRow {
        session_id: row.try_get("session_id")?,
        published_state: row.try_get("published_state")?,
        published_key: row.try_get("published_key")?,
        last_event_at_ms: row.try_get("last_event_at_ms")?,
        running_seen_ms: row.try_get("running_seen_ms")?,
        silent_published: row.try_get::<i64, _>("silent_published")? != 0,
        follow_up_reset_ms: row.try_get("follow_up_reset_ms")?,
        auto_answered_request: row.try_get("auto_answered_request")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Database, PoolConfig};

    fn event(kind: &str, dedupe: Option<&str>) -> NewCloudEvent {
        NewCloudEvent {
            kind: kind.to_string(),
            session_id: Some("session_a".to_string()),
            batch_id: None,
            dedupe_key: dedupe.map(str::to_string),
            at_ms: 5,
            body: format!("{{\"kind\":\"{kind}\"}}"),
        }
    }

    /// The watch rows, the event log with its dedupe keys, and the sink
    /// checkpoints, on a real SQLite file (no mock).
    #[tokio::test]
    async fn rows_events_and_checkpoints_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_sqlite_path(&dir.path().join("state.db"), &PoolConfig::default())
            .await
            .unwrap();
        let store = CloudWatchStore::new(db.pool());
        let org = "0";
        assert!(store.rows(org).await.unwrap().is_empty());
        assert_eq!(store.head(org).await.unwrap(), 0);

        let row = CloudWatchRow {
            session_id: "session_a".to_string(),
            published_state: Some("waiting-approval".to_string()),
            published_key: "request:r1".to_string(),
            last_event_at_ms: Some(3),
            running_seen_ms: None,
            silent_published: true,
            follow_up_reset_ms: Some(9),
            auto_answered_request: "r0".to_string(),
        };
        let appended = store
            .commit_pass(
                org,
                std::slice::from_ref(&row),
                &[
                    event("cloud.waiting-approval", None),
                    event("cloud.batch-complete", Some("b:1")),
                ],
                10,
            )
            .await
            .unwrap();
        assert_eq!(appended.len(), 2);
        assert!(appended[0].seq < appended[1].seq);
        assert_eq!(
            store.row(org, "session_a").await.unwrap(),
            Some(row.clone())
        );
        assert!(store.has_dedupe_key(org, "b:1").await.unwrap());

        // The same dedupe key again is skipped; events without a key never
        // collide.
        let again = store
            .commit_pass(
                org,
                &[],
                &[
                    event("cloud.batch-complete", Some("b:1")),
                    event("cloud.silent", None),
                ],
                11,
            )
            .await
            .unwrap();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].kind, "cloud.silent");
        let head = store.head(org).await.unwrap();
        assert_eq!(head, again[0].seq);

        // Replacing the row.
        let changed = CloudWatchRow {
            published_state: Some("running".to_string()),
            silent_published: false,
            ..row
        };
        store.commit_pass(org, std::slice::from_ref(&changed), &[], 12).await.unwrap();
        assert_eq!(store.rows(org).await.unwrap(), vec![changed]);

        // Reading after a checkpoint, which never moves backwards.
        assert_eq!(store.checkpoint(org, "attention").await.unwrap(), None);
        store.set_checkpoint(org, "attention", appended[0].seq, 13).await.unwrap();
        let rest = store.events_after(org, appended[0].seq, 100).await.unwrap();
        assert_eq!(rest.len(), 2);
        assert_eq!(rest[0].kind, "cloud.batch-complete");
        store.set_checkpoint(org, "attention", 0, 14).await.unwrap();
        assert_eq!(
            store.checkpoint(org, "attention").await.unwrap(),
            Some(appended[0].seq)
        );
        // Another org sees nothing.
        assert_eq!(store.head("other").await.unwrap(), 0);
    }
}
