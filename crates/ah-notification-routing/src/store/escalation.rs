// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Escalation and reach-preference persistence (Notification-Routing
//! A.10b; `specs/Notification-Routing.md` § Database Schema,
//! `notification_escalations` and `notification_preferences`).
//!
//! An escalation row says where a response-required notification's
//! reach-order walk (and, past its end, its failover chain) stands, so a
//! restart resumes at the target and deadline it had reached. Both tables
//! are hub state and live beside the inbox.

use super::{InboxBackend, NotificationStore, PollPool, StoreError};
use crate::model::NotificationId;
use chrono::{DateTime, Utc};
use sqlx::Row;
use uuid::Uuid;

/// Where one notification's walk stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EscalationRow {
    pub notification_id: NotificationId,
    pub org_id: String,
    /// The route whose failover the next hop follows (`None`: the
    /// notification's resolved driver route).
    pub route_id: Option<Uuid>,
    /// The index of the next reach-order target to try; at or past the
    /// order's length, the walk is over and the failover chain applies.
    pub target_index: u32,
    /// When the current step's timeout runs out.
    pub deadline: DateTime<Utc>,
    /// Failover hops taken.
    pub escalations: u32,
}

fn parse_time(value: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(value).map(|t| t.with_timezone(&Utc)).map_err(|_| {
        StoreError::UnknownEnum {
            column: "notification_escalations.deadline",
            value: value.to_string(),
        }
    })
}

macro_rules! decode_escalation {
    ($row:expr) => {{
        let row = $row;
        let id: String = row.try_get("notification_id")?;
        let route: Option<String> = row.try_get("route_id")?;
        let deadline: String = row.try_get("deadline")?;
        let target_index: i64 = row.try_get("target_index")?;
        let escalations: i64 = row.try_get("escalations")?;
        Ok::<EscalationRow, StoreError>(EscalationRow {
            notification_id: Uuid::parse_str(&id).map_err(|_| StoreError::UnknownEnum {
                column: "notification_escalations.notification_id",
                value: id.clone(),
            })?,
            org_id: row.try_get("org_id")?,
            route_id: route.as_deref().and_then(|r| Uuid::parse_str(r).ok()),
            target_index: u32::try_from(target_index).unwrap_or(u32::MAX),
            deadline: parse_time(&deadline)?,
            escalations: u32::try_from(escalations).unwrap_or(u32::MAX),
        })
    }};
}

impl NotificationStore {
    /// Insert or replace a notification's escalation row.
    pub async fn put_escalation(&self, row: &EscalationRow) -> Result<(), StoreError> {
        let id = row.notification_id.to_string();
        let route = row.route_id.map(|r| r.to_string());
        let deadline = row.deadline.to_rfc3339();
        let index = i64::from(row.target_index);
        let escalations = i64::from(row.escalations);
        match &self.inbox {
            InboxBackend::Sqlite => {
                sqlx::query(
                    "INSERT INTO notification_escalations (notification_id, org_id, route_id, target_index, deadline, escalations) \
                     VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (notification_id) DO UPDATE SET \
                     route_id = excluded.route_id, target_index = excluded.target_index, \
                     deadline = excluded.deadline, escalations = excluded.escalations",
                )
                .bind(&id)
                .bind(&row.org_id)
                .bind(&route)
                .bind(index)
                .bind(&deadline)
                .bind(escalations)
                .execute(&self.pool)
                .await?;
            }
            InboxBackend::Postgres(pg) => {
                sqlx::query(
                    "INSERT INTO notification_escalations (notification_id, org_id, route_id, target_index, deadline, escalations) \
                     VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (notification_id) DO UPDATE SET \
                     route_id = excluded.route_id, target_index = excluded.target_index, \
                     deadline = excluded.deadline, escalations = excluded.escalations",
                )
                .bind(&id)
                .bind(&row.org_id)
                .bind(&route)
                .bind(i32::try_from(index).unwrap_or(i32::MAX))
                .bind(&deadline)
                .bind(i32::try_from(escalations).unwrap_or(i32::MAX))
                .execute(pg)
                .await?;
            }
        }
        Ok(())
    }

    /// Escalations whose deadline is at or before `now`, earliest first.
    /// RFC 3339 UTC strings of one format compare in time order.
    ///
    /// The background sweep's poll: it reads through the store's quiet poll
    /// connection ([`super::PollPool`]), so its statement is not logged.
    pub async fn due_escalations(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<EscalationRow>, StoreError> {
        let now = now.to_rfc3339();
        match self.poll_pool() {
            PollPool::Sqlite(pool) => {
                let rows = sqlx::query(
                    "SELECT notification_id, org_id, route_id, target_index, deadline, escalations \
                     FROM notification_escalations WHERE deadline <= ? ORDER BY deadline LIMIT 200",
                )
                .bind(&now)
                .fetch_all(pool)
                .await?;
                rows.iter().map(|r| decode_escalation!(r)).collect()
            }
            PollPool::Postgres(pg) => {
                let rows = sqlx::query(
                    "SELECT notification_id, org_id, route_id, target_index::bigint AS target_index, deadline, \
                     escalations::bigint AS escalations FROM notification_escalations \
                     WHERE deadline <= $1 ORDER BY deadline LIMIT 200",
                )
                .bind(&now)
                .fetch_all(pg)
                .await?;
                rows.iter().map(|r| decode_escalation!(r)).collect()
            }
        }
    }

    /// The escalation row of one notification, if any.
    pub async fn get_escalation(
        &self,
        org_id: &str,
        id: NotificationId,
    ) -> Result<Option<EscalationRow>, StoreError> {
        let id = id.to_string();
        match &self.inbox {
            InboxBackend::Sqlite => {
                let row = sqlx::query(
                    "SELECT notification_id, org_id, route_id, target_index, deadline, escalations \
                     FROM notification_escalations WHERE org_id = ? AND notification_id = ?",
                )
                .bind(org_id)
                .bind(&id)
                .fetch_optional(&self.pool)
                .await?;
                row.as_ref().map(|r| decode_escalation!(r)).transpose()
            }
            InboxBackend::Postgres(pg) => {
                let row = sqlx::query(
                    "SELECT notification_id, org_id, route_id, target_index::bigint AS target_index, deadline, \
                     escalations::bigint AS escalations FROM notification_escalations \
                     WHERE org_id = $1 AND notification_id = $2",
                )
                .bind(org_id)
                .bind(&id)
                .fetch_optional(pg)
                .await?;
                row.as_ref().map(|r| decode_escalation!(r)).transpose()
            }
        }
    }

    /// Drop a notification's escalation row (the walk ended or the
    /// notification was answered).
    pub async fn delete_escalation(
        &self,
        org_id: &str,
        id: NotificationId,
    ) -> Result<(), StoreError> {
        let id = id.to_string();
        match &self.inbox {
            InboxBackend::Sqlite => {
                sqlx::query(
                    "DELETE FROM notification_escalations WHERE org_id = ? AND notification_id = ?",
                )
                .bind(org_id)
                .bind(&id)
                .execute(&self.pool)
                .await?;
            }
            InboxBackend::Postgres(pg) => {
                sqlx::query("DELETE FROM notification_escalations WHERE org_id = $1 AND notification_id = $2")
                    .bind(org_id)
                    .bind(&id)
                    .execute(pg)
                    .await?;
            }
        }
        Ok(())
    }

    /// A user's stored reach order (JSON), if they set one.
    pub async fn get_reach_preference(
        &self,
        org_id: &str,
        user_id: &str,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let bytes: Option<Vec<u8>> = match &self.inbox {
            InboxBackend::Sqlite => sqlx::query(
                "SELECT reach_order FROM notification_preferences WHERE org_id = ? AND user_id = ?",
            )
            .bind(org_id)
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
            .map(|r| r.try_get("reach_order"))
            .transpose()?,
            InboxBackend::Postgres(pg) => sqlx::query(
                "SELECT reach_order FROM notification_preferences WHERE org_id = $1 AND user_id = $2",
            )
            .bind(org_id)
            .bind(user_id)
            .fetch_optional(pg)
            .await?
            .map(|r| r.try_get("reach_order"))
            .transpose()?,
        };
        bytes
            .map(|b| serde_json::from_slice(&b).map_err(|e| StoreError::Blob(e.to_string())))
            .transpose()
    }

    /// Store a user's reach order (already validated by the caller).
    pub async fn set_reach_preference(
        &self,
        org_id: &str,
        user_id: &str,
        order: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(order).map_err(|e| StoreError::Blob(e.to_string()))?;
        let now = Utc::now().to_rfc3339();
        match &self.inbox {
            InboxBackend::Sqlite => {
                sqlx::query(
                    "INSERT INTO notification_preferences (org_id, user_id, reach_order, updated_at) VALUES (?, ?, ?, ?) \
                     ON CONFLICT (org_id, user_id) DO UPDATE SET reach_order = excluded.reach_order, updated_at = excluded.updated_at",
                )
                .bind(org_id)
                .bind(user_id)
                .bind(&bytes)
                .bind(&now)
                .execute(&self.pool)
                .await?;
            }
            InboxBackend::Postgres(pg) => {
                sqlx::query(
                    "INSERT INTO notification_preferences (org_id, user_id, reach_order, updated_at) VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (org_id, user_id) DO UPDATE SET reach_order = excluded.reach_order, updated_at = excluded.updated_at",
                )
                .bind(org_id)
                .bind(user_id)
                .bind(&bytes)
                .bind(&now)
                .execute(pg)
                .await?;
            }
        }
        Ok(())
    }
}
