// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The push-subscription store (Notification-Routing A.10c): the Web Push
//! subscriptions a user's devices registered
//! (`specs/Notification-Routing.md` § Database Schema, `push_subscriptions`;
//! § REST Surface → Push subscriptions).
//!
//! Subscriptions are hub state, so they live wherever the inbox lives: the
//! SQLite file by default, the hub's PostgreSQL in the single-owner
//! PostgreSQL mode. Every query carries the `org_id` predicate.

use super::{InboxBackend, NotificationStore, StoreError};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use uuid::Uuid;

/// One device's push subscription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    pub id: Uuid,
    pub org_id: String,
    pub user_id: String,
    /// The install the subscription belongs to: the same `device_id` the
    /// device's client attention reports carry (UI-Broker § Client
    /// Attention Reports), so present and away are one device.
    pub device_id: String,
    pub device_label: Option<String>,
    /// e.g. `ios`, `android`, `desktop`.
    pub platform: String,
    /// `webpush` (APNs and FCM are planned for the native shell).
    pub provider: String,
    /// The push service URL the browser handed out (RFC 8030 § 5).
    pub endpoint: String,
    /// The browser's P-256 public key, base64url (RFC 8291 § 3.1).
    pub p256dh: String,
    /// The browser's 16-byte authentication secret, base64url.
    pub auth_secret: String,
    pub created_at: DateTime<Utc>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub last_failure: Option<String>,
}

/// What a client posts to register a subscription.
#[derive(Debug, Clone, Deserialize)]
pub struct NewPushSubscription {
    pub user_id: String,
    pub device_id: String,
    pub device_label: Option<String>,
    pub platform: String,
    pub provider: String,
    pub endpoint: String,
    pub p256dh: String,
    pub auth_secret: String,
}

/// Outcome of [`NotificationStore::register_push_subscription`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushRegistration {
    /// A new row was created.
    Created(PushSubscription),
    /// The endpoint was already registered by the same user; its keys and
    /// device fields were refreshed and its id kept.
    Existing(PushSubscription),
    /// The endpoint is registered to another user of the organization. It is
    /// never reassigned: that would silently stop the other user's pushes.
    OwnedByAnotherUser,
}

const SELECT_COLUMNS: &str = "id, org_id, user_id, device_id, device_label, platform, provider, \
     endpoint, p256dh, auth_secret, created_at, last_success_at, last_failure";

fn parse_time(column: &'static str, value: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(value).map(|t| t.with_timezone(&Utc)).map_err(|_| {
        StoreError::UnknownEnum {
            column,
            value: value.to_string(),
        }
    })
}

/// Decode one `push_subscriptions` row. A macro rather than a generic
/// function because the SQLite and PostgreSQL row types share no trait that
/// covers every column decode used here without a wall of bounds.
macro_rules! decode_subscription {
    ($row:expr) => {{
        let row = $row;
        let id: String = row.try_get("id")?;
        let created_at: String = row.try_get("created_at")?;
        let last_success_at: Option<String> = row.try_get("last_success_at")?;
        Ok::<PushSubscription, StoreError>(PushSubscription {
            id: Uuid::parse_str(&id).map_err(|_| StoreError::UnknownEnum {
                column: "push_subscriptions.id",
                value: id.clone(),
            })?,
            org_id: row.try_get("org_id")?,
            user_id: row.try_get("user_id")?,
            device_id: row.try_get("device_id")?,
            device_label: row.try_get("device_label")?,
            platform: row.try_get("platform")?,
            provider: row.try_get("provider")?,
            endpoint: row.try_get("endpoint")?,
            p256dh: row.try_get("p256dh")?,
            auth_secret: row.try_get("auth_secret")?,
            created_at: parse_time("push_subscriptions.created_at", &created_at)?,
            last_success_at: last_success_at
                .as_deref()
                .map(|t| parse_time("push_subscriptions.last_success_at", t))
                .transpose()?,
            last_failure: row.try_get("last_failure")?,
        })
    }};
}

fn sqlite_row(row: &sqlx::sqlite::SqliteRow) -> Result<PushSubscription, StoreError> {
    decode_subscription!(row)
}

fn pg_row(row: &sqlx::postgres::PgRow) -> Result<PushSubscription, StoreError> {
    decode_subscription!(row)
}

impl NotificationStore {
    /// The subscription for `endpoint` in `org_id`, if any.
    async fn push_subscription_by_endpoint(
        &self,
        org_id: &str,
        endpoint: &str,
    ) -> Result<Option<PushSubscription>, StoreError> {
        match &self.inbox {
            InboxBackend::Sqlite => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = ? AND endpoint = ?"
                );
                let row = sqlx::query(&sql)
                    .bind(org_id)
                    .bind(endpoint)
                    .fetch_optional(&self.pool)
                    .await?;
                row.as_ref().map(sqlite_row).transpose()
            }
            InboxBackend::Postgres(pg) => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = $1 AND endpoint = $2"
                );
                let row = sqlx::query(&sql).bind(org_id).bind(endpoint).fetch_optional(pg).await?;
                row.as_ref().map(pg_row).transpose()
            }
        }
    }

    /// Register a subscription. Posting an endpoint again is idempotent for
    /// its owner (keys and device fields refreshed, id kept) and refused for
    /// any other user.
    pub async fn register_push_subscription(
        &self,
        org_id: &str,
        new: &NewPushSubscription,
    ) -> Result<PushRegistration, StoreError> {
        if let Some(existing) = self.push_subscription_by_endpoint(org_id, &new.endpoint).await? {
            if existing.user_id != new.user_id {
                return Ok(PushRegistration::OwnedByAnotherUser);
            }
            let id = existing.id.to_string();
            match &self.inbox {
                InboxBackend::Sqlite => {
                    sqlx::query(
                        "UPDATE push_subscriptions SET device_id = ?, device_label = ?, platform = ?, \
                         provider = ?, p256dh = ?, auth_secret = ? WHERE org_id = ? AND id = ?",
                    )
                    .bind(&new.device_id)
                    .bind(&new.device_label)
                    .bind(&new.platform)
                    .bind(&new.provider)
                    .bind(&new.p256dh)
                    .bind(&new.auth_secret)
                    .bind(org_id)
                    .bind(&id)
                    .execute(&self.pool)
                    .await?;
                }
                InboxBackend::Postgres(pg) => {
                    sqlx::query(
                        "UPDATE push_subscriptions SET device_id = $1, device_label = $2, platform = $3, \
                         provider = $4, p256dh = $5, auth_secret = $6 WHERE org_id = $7 AND id = $8",
                    )
                    .bind(&new.device_id)
                    .bind(&new.device_label)
                    .bind(&new.platform)
                    .bind(&new.provider)
                    .bind(&new.p256dh)
                    .bind(&new.auth_secret)
                    .bind(org_id)
                    .bind(&id)
                    .execute(pg)
                    .await?;
                }
            }
            let refreshed = self
                .push_subscription_by_endpoint(org_id, &new.endpoint)
                .await?
                .unwrap_or(existing);
            return Ok(PushRegistration::Existing(refreshed));
        }

        let sub = PushSubscription {
            id: Uuid::now_v7(),
            org_id: org_id.to_string(),
            user_id: new.user_id.clone(),
            device_id: new.device_id.clone(),
            device_label: new.device_label.clone(),
            platform: new.platform.clone(),
            provider: new.provider.clone(),
            endpoint: new.endpoint.clone(),
            p256dh: new.p256dh.clone(),
            auth_secret: new.auth_secret.clone(),
            created_at: Utc::now(),
            last_success_at: None,
            last_failure: None,
        };
        let id = sub.id.to_string();
        let created = sub.created_at.to_rfc3339();
        let inserted = match &self.inbox {
            InboxBackend::Sqlite => sqlx::query(
                "INSERT INTO push_subscriptions (id, org_id, user_id, device_id, device_label, platform, \
                 provider, endpoint, p256dh, auth_secret, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, endpoint) DO NOTHING",
            )
            .bind(&id)
            .bind(org_id)
            .bind(&sub.user_id)
            .bind(&sub.device_id)
            .bind(&sub.device_label)
            .bind(&sub.platform)
            .bind(&sub.provider)
            .bind(&sub.endpoint)
            .bind(&sub.p256dh)
            .bind(&sub.auth_secret)
            .bind(&created)
            .execute(&self.pool)
            .await?
            .rows_affected(),
            InboxBackend::Postgres(pg) => sqlx::query(
                "INSERT INTO push_subscriptions (id, org_id, user_id, device_id, device_label, platform, \
                 provider, endpoint, p256dh, auth_secret, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
                 ON CONFLICT (org_id, endpoint) DO NOTHING",
            )
            .bind(&id)
            .bind(org_id)
            .bind(&sub.user_id)
            .bind(&sub.device_id)
            .bind(&sub.device_label)
            .bind(&sub.platform)
            .bind(&sub.provider)
            .bind(&sub.endpoint)
            .bind(&sub.p256dh)
            .bind(&sub.auth_secret)
            .bind(&created)
            .execute(pg)
            .await?
            .rows_affected(),
        };
        if inserted == 0 {
            // A concurrent registration of the same endpoint won the race;
            // answer as if this request had come second.
            return match self.push_subscription_by_endpoint(org_id, &new.endpoint).await? {
                Some(existing) if existing.user_id == new.user_id => {
                    Ok(PushRegistration::Existing(existing))
                }
                Some(_) => Ok(PushRegistration::OwnedByAnotherUser),
                None => Err(StoreError::Db(sqlx::Error::RowNotFound)),
            };
        }
        Ok(PushRegistration::Created(sub))
    }

    /// Every subscription of `user_id` in `org_id`, oldest first.
    pub async fn list_push_subscriptions(
        &self,
        org_id: &str,
        user_id: &str,
    ) -> Result<Vec<PushSubscription>, StoreError> {
        let rows = match &self.inbox {
            InboxBackend::Sqlite => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = ? AND user_id = ? ORDER BY created_at, id"
                );
                sqlx::query(&sql)
                    .bind(org_id)
                    .bind(user_id)
                    .fetch_all(&self.pool)
                    .await?
                    .iter()
                    .map(sqlite_row)
                    .collect::<Result<Vec<_>, _>>()?
            }
            InboxBackend::Postgres(pg) => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = $1 AND user_id = $2 ORDER BY created_at, id"
                );
                sqlx::query(&sql)
                    .bind(org_id)
                    .bind(user_id)
                    .fetch_all(pg)
                    .await?
                    .iter()
                    .map(pg_row)
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        Ok(rows)
    }

    /// One subscription by id, if it is in `org_id`.
    pub async fn get_push_subscription(
        &self,
        org_id: &str,
        id: Uuid,
    ) -> Result<Option<PushSubscription>, StoreError> {
        let id = id.to_string();
        match &self.inbox {
            InboxBackend::Sqlite => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = ? AND id = ?"
                );
                let row =
                    sqlx::query(&sql).bind(org_id).bind(&id).fetch_optional(&self.pool).await?;
                row.as_ref().map(sqlite_row).transpose()
            }
            InboxBackend::Postgres(pg) => {
                let sql = format!(
                    "SELECT {SELECT_COLUMNS} FROM push_subscriptions WHERE org_id = $1 AND id = $2"
                );
                let row = sqlx::query(&sql).bind(org_id).bind(&id).fetch_optional(pg).await?;
                row.as_ref().map(pg_row).transpose()
            }
        }
    }

    /// Delete a subscription. With `user_id`, only that user's (the REST
    /// `DELETE`); without, any in the organization (a push service answering
    /// 404 or 410). Returns whether a row was deleted.
    pub async fn delete_push_subscription(
        &self,
        org_id: &str,
        user_id: Option<&str>,
        id: Uuid,
    ) -> Result<bool, StoreError> {
        let id = id.to_string();
        let affected = match (&self.inbox, user_id) {
            (InboxBackend::Sqlite, Some(user)) => sqlx::query(
                "DELETE FROM push_subscriptions WHERE org_id = ? AND user_id = ? AND id = ?",
            )
            .bind(org_id)
            .bind(user)
            .bind(&id)
            .execute(&self.pool)
            .await?
            .rows_affected(),
            (InboxBackend::Sqlite, None) => {
                sqlx::query("DELETE FROM push_subscriptions WHERE org_id = ? AND id = ?")
                    .bind(org_id)
                    .bind(&id)
                    .execute(&self.pool)
                    .await?
                    .rows_affected()
            }
            (InboxBackend::Postgres(pg), Some(user)) => sqlx::query(
                "DELETE FROM push_subscriptions WHERE org_id = $1 AND user_id = $2 AND id = $3",
            )
            .bind(org_id)
            .bind(user)
            .bind(&id)
            .execute(pg)
            .await?
            .rows_affected(),
            (InboxBackend::Postgres(pg), None) => {
                sqlx::query("DELETE FROM push_subscriptions WHERE org_id = $1 AND id = $2")
                    .bind(org_id)
                    .bind(&id)
                    .execute(pg)
                    .await?
                    .rows_affected()
            }
        };
        Ok(affected > 0)
    }

    /// Record the outcome of a push: `Ok` stamps `last_success_at` and clears
    /// `last_failure`; `Err(message)` records the failure.
    pub async fn record_push_outcome(
        &self,
        org_id: &str,
        id: Uuid,
        outcome: Result<(), &str>,
    ) -> Result<(), StoreError> {
        let id = id.to_string();
        let now = Utc::now().to_rfc3339();
        match (&self.inbox, outcome) {
            (InboxBackend::Sqlite, Ok(())) => {
                sqlx::query("UPDATE push_subscriptions SET last_success_at = ?, last_failure = NULL WHERE org_id = ? AND id = ?")
                    .bind(&now)
                    .bind(org_id)
                    .bind(&id)
                    .execute(&self.pool)
                    .await?;
            }
            (InboxBackend::Sqlite, Err(message)) => {
                sqlx::query(
                    "UPDATE push_subscriptions SET last_failure = ? WHERE org_id = ? AND id = ?",
                )
                .bind(message)
                .bind(org_id)
                .bind(&id)
                .execute(&self.pool)
                .await?;
            }
            (InboxBackend::Postgres(pg), Ok(())) => {
                sqlx::query("UPDATE push_subscriptions SET last_success_at = $1, last_failure = NULL WHERE org_id = $2 AND id = $3")
                    .bind(&now)
                    .bind(org_id)
                    .bind(&id)
                    .execute(pg)
                    .await?;
            }
            (InboxBackend::Postgres(pg), Err(message)) => {
                sqlx::query(
                    "UPDATE push_subscriptions SET last_failure = $1 WHERE org_id = $2 AND id = $3",
                )
                .bind(message)
                .bind(org_id)
                .bind(&id)
                .execute(pg)
                .await?;
            }
        }
        Ok(())
    }
}
