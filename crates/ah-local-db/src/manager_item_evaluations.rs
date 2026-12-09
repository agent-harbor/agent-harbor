// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The evaluation scheduler's record of each waiting item
//! (`specs/Manager-Agent.md` § The evaluation scheduler, "How it is built",
//! "Across a restart"; migration `20261112000100_manager_item_evaluations`).
//!
//! One row per inbox item the scheduler evaluated or held, keyed by the
//! item's id, which names the wait. It also keeps what the Manager did with
//! the item (migration `20261207000200_manager_item_dispositions`). The scheduler
//! (`ah_rest_server::evaluation_scheduler`) decides what the record holds and
//! when it is written; this module only stores it.
//!
//! The scheduler runs only where a Manager is installed, which no real-hosted
//! server does yet, so every function runs on the pool, outside any tenant
//! transaction.

use sqlx::Row;

use crate::dialect::portable;

/// One item's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerItemEvaluationRecord {
    /// The inbox item's id: the wait it belongs to.
    pub item_id: String,
    pub session_id: String,
    /// How long the operator has held the item, in milliseconds.
    pub held_total_ms: u64,
    /// When the hold under way began (Unix ms); `None` when not held.
    pub held_since_ms: Option<u64>,
    /// Where on the elapsed schedule the last evaluation fired, in
    /// milliseconds since entry without the time held; `None` before the
    /// first.
    pub evaluated_position_ms: Option<u64>,
    /// The cache deadlines (Unix ms) the item was evaluated at.
    pub evaluated_deadlines: Vec<u64>,
    /// An evaluation delivered a decision to the wait.
    pub delivered: bool,
    /// What the Manager did with the item, as the JSON
    /// `InboxManagerDisposition` the inbox serves as its `managerDisposition`
    /// (`specs/Manager-Agent.md` FM-AREQ55); `None` until it acted on it.
    pub disposition: Option<String>,
}

/// The `manager_item_evaluations` table.
pub struct ManagerItemEvaluations;

const COLUMNS: &str = "item_id, session_id, held_total_ms, held_since_ms, \
     evaluated_position_ms, evaluated_deadlines, delivered, disposition";

/// A stored millisecond count: the column is a signed 64-bit integer.
fn to_db(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

fn from_db(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or_default()
}

impl ManagerItemEvaluations {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<ManagerItemEvaluationRecord> {
        let deadlines: String = row.try_get("evaluated_deadlines")?;
        Ok(ManagerItemEvaluationRecord {
            item_id: row.try_get("item_id")?,
            session_id: row.try_get("session_id")?,
            held_total_ms: from_db(row.try_get("held_total_ms")?),
            held_since_ms: row.try_get::<Option<i64>, _>("held_since_ms")?.map(from_db),
            evaluated_position_ms: row
                .try_get::<Option<i64>, _>("evaluated_position_ms")?
                .map(from_db),
            // A row this build cannot read lists no deadline rather than
            // failing the scheduler's start: the deadline is then evaluated
            // again, which is what a build without the table did.
            evaluated_deadlines: serde_json::from_str(&deadlines).unwrap_or_default(),
            delivered: row.try_get::<i64, _>("delivered")? != 0,
            disposition: row.try_get("disposition")?,
        })
    }

    /// Every record, in no particular order.
    pub async fn all(pool: &sqlx::AnyPool) -> crate::Result<Vec<ManagerItemEvaluationRecord>> {
        let sql = format!("SELECT {COLUMNS} FROM manager_item_evaluations");
        let rows = sqlx::query(&sql).fetch_all(pool).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Write `record` as `org_id`'s, replacing the item's row, in one
    /// statement.
    pub async fn upsert(
        pool: &sqlx::AnyPool,
        org_id: &str,
        record: &ManagerItemEvaluationRecord,
    ) -> crate::Result<()> {
        let now = crate::db_time::db_now(pool).await?;
        let deadlines = serde_json::to_string(&record.evaluated_deadlines)?;
        let sql = portable(
            pool,
            &format!(
                "INSERT INTO manager_item_evaluations ({COLUMNS}, org_id, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (item_id) DO UPDATE SET \
                 session_id = excluded.session_id, \
                 held_total_ms = excluded.held_total_ms, \
                 held_since_ms = excluded.held_since_ms, \
                 evaluated_position_ms = excluded.evaluated_position_ms, \
                 evaluated_deadlines = excluded.evaluated_deadlines, \
                 delivered = excluded.delivered, \
                 disposition = excluded.disposition, \
                 org_id = excluded.org_id, \
                 updated_at = excluded.updated_at"
            ),
        )
        .await?;
        sqlx::query(&sql)
            .bind(&record.item_id)
            .bind(&record.session_id)
            .bind(to_db(record.held_total_ms))
            .bind(record.held_since_ms.map(to_db))
            .bind(record.evaluated_position_ms.map(to_db))
            .bind(deadlines)
            .bind(i64::from(record.delivered))
            .bind(&record.disposition)
            .bind(org_id)
            .bind(&now)
            .execute(pool)
            .await?;
        Ok(())
    }

    /// The disposition of every item that has one (the Manager acted on it),
    /// by item id: what the inbox serves as its items' `managerDisposition`.
    pub async fn dispositions(
        pool: &sqlx::AnyPool,
    ) -> crate::Result<std::collections::HashMap<String, String>> {
        let rows = sqlx::query(
            "SELECT item_id, disposition FROM manager_item_evaluations \
             WHERE disposition IS NOT NULL",
        )
        .fetch_all(pool)
        .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("item_id")?, row.try_get("disposition")?)))
            .collect()
    }

    /// Delete the record of `item_id`, if there is one.
    pub async fn delete(pool: &sqlx::AnyPool, item_id: &str) -> crate::Result<()> {
        let sql = portable(
            pool,
            "DELETE FROM manager_item_evaluations WHERE item_id = ?",
        )
        .await?;
        sqlx::query(&sql).bind(item_id).execute(pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = crate::tenant::DEFAULT_TENANT_ID;

    /// A record reads back as written, a second write replaces it (the
    /// position, the deadlines, the time held, delivery and the Manager's
    /// disposition all move), and a deleted one is gone while the others
    /// stay.
    #[tokio::test]
    async fn records_round_trip_replace_and_delete() {
        let db = Database::open_in_memory().await.expect("database");
        let pool = db.pool();
        let first = ManagerItemEvaluationRecord {
            item_id: "s-1@2".to_string(),
            session_id: "s-1".to_string(),
            held_total_ms: 0,
            held_since_ms: None,
            evaluated_position_ms: None,
            evaluated_deadlines: Vec::new(),
            delivered: false,
            disposition: None,
        };
        let other = ManagerItemEvaluationRecord {
            item_id: "s-2@1".to_string(),
            session_id: "s-2".to_string(),
            held_total_ms: 5_000,
            held_since_ms: Some(1_800_000_100_000),
            evaluated_position_ms: Some(3_300_000),
            evaluated_deadlines: vec![1_800_000_000_000],
            delivered: false,
            disposition: None,
        };
        ManagerItemEvaluations::upsert(pool, ORG, &first).await.expect("insert");
        ManagerItemEvaluations::upsert(pool, ORG, &other).await.expect("insert");

        let evaluated = ManagerItemEvaluationRecord {
            held_total_ms: 60_000,
            evaluated_position_ms: Some(3_300_000),
            evaluated_deadlines: vec![1_800_000_000_000, 1_800_000_360_000],
            delivered: true,
            disposition: Some(
                r#"{"kind":"passed_on","at":"2027-01-15T08:00:00Z","forkSessionId":"mgr-1","reason":"the developer's call","specRefs":[],"sources":[]}"#
                    .to_string(),
            ),
            ..first.clone()
        };
        ManagerItemEvaluations::upsert(pool, ORG, &evaluated).await.expect("replace");
        let mut all = ManagerItemEvaluations::all(pool).await.expect("all");
        all.sort_by(|a, b| a.item_id.cmp(&b.item_id));
        assert_eq!(all, [evaluated, other.clone()]);

        ManagerItemEvaluations::delete(pool, "s-1@2").await.expect("delete");
        ManagerItemEvaluations::delete(pool, "s-1@2")
            .await
            .expect("deleting none is not an error");
        assert_eq!(
            ManagerItemEvaluations::all(pool).await.expect("all"),
            [other]
        );
    }
}
