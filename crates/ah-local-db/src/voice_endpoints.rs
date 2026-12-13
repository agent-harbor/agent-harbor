// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **voice endpoint registry** (`specs/Voice-Apps.md` § "Pairing and
//! signed requests"; milestone VA-I1; migration `20261213150000_voice_endpoints`).
//!
//! One row per paired endpoint: the Ed25519 public key the hub pinned when the
//! user confirmed the pairing, with the endpoint's device name, surface (JSON,
//! not interpreted here), room, and when it was paired and last seen.
//!
//! - [`VoiceEndpointStore::pin`] writes a row; a key already pinned is refused
//!   by the table's `UNIQUE (public_key)` and answered
//!   [`PinOutcome::KeyAlreadyPaired`].
//! - [`VoiceEndpointStore::by_key`] is the lookup every signed request makes;
//!   a key with no row is unpaired.
//! - [`VoiceEndpointStore::unpair`] deletes the row, so the key is unknown at
//!   once.
//!
//! Reads and writes of one organization's endpoints are scoped by `org_id`;
//! [`VoiceEndpointStore::by_key`] is not, because a signed request names no
//! organization: the key is the identity, and the row says whose it is.
//! Voice endpoints are a home hub's devices (Hosted-Tenant-Isolation.md,
//! class U): a multi-tenant server answers 404 on every route, so the store
//! runs on the pool, outside any tenant transaction.

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One paired endpoint as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceEndpointRow {
    pub endpoint_id: String,
    pub org_id: String,
    pub device_name: String,
    /// The pinned Ed25519 public key, base64url.
    pub public_key: String,
    /// The endpoint's surface, as JSON.
    pub surface: String,
    pub room: String,
    pub paired_at: String,
    pub last_seen_at: Option<String>,
}

/// What [`VoiceEndpointStore::pin`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinOutcome {
    Pinned,
    /// The key is already pinned (to this or another endpoint); nothing was
    /// written.
    KeyAlreadyPaired,
}

const COLUMNS: &str =
    "endpoint_id, org_id, device_name, public_key, surface, room, paired_at, last_seen_at";

fn from_row(row: &sqlx::any::AnyRow) -> Result<VoiceEndpointRow> {
    Ok(VoiceEndpointRow {
        endpoint_id: row.try_get("endpoint_id")?,
        org_id: row.try_get("org_id")?,
        device_name: row.try_get("device_name")?,
        public_key: row.try_get("public_key")?,
        surface: row.try_get("surface")?,
        room: row.try_get("room")?,
        paired_at: row.try_get("paired_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
    })
}

/// The registry's reads and writes.
#[derive(Clone)]
pub struct VoiceEndpointStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> VoiceEndpointStore<'a> {
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    pub fn for_database(database: &'a crate::Database) -> Self {
        Self::new(database.pool())
    }

    /// Pin a newly paired endpoint. `paired_at` is the database's time; the
    /// row's own `paired_at` field is ignored.
    pub async fn pin(&self, row: &VoiceEndpointRow) -> Result<PinOutcome> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO voice_endpoints \
                (endpoint_id, org_id, device_name, public_key, surface, room, paired_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (public_key) DO NOTHING",
        );
        let affected = sqlx::query(&sql)
            .bind(&row.endpoint_id)
            .bind(&row.org_id)
            .bind(&row.device_name)
            .bind(&row.public_key)
            .bind(&row.surface)
            .bind(&row.room)
            .bind(&now)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(if affected == 1 {
            PinOutcome::Pinned
        } else {
            PinOutcome::KeyAlreadyPaired
        })
    }

    /// The endpoint whose pinned key is `public_key`, in any organization.
    pub async fn by_key(&self, public_key: &str) -> Result<Option<VoiceEndpointRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!("SELECT {COLUMNS} FROM voice_endpoints WHERE public_key = ?"),
        );
        let row = sqlx::query(&sql).bind(public_key).fetch_optional(conn.as_mut()).await?;
        row.as_ref().map(from_row).transpose()
    }

    /// The endpoint `endpoint_id`, in any organization (for a signed request,
    /// which names its endpoint).
    pub async fn by_id(&self, endpoint_id: &str) -> Result<Option<VoiceEndpointRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!("SELECT {COLUMNS} FROM voice_endpoints WHERE endpoint_id = ?"),
        );
        let row = sqlx::query(&sql).bind(endpoint_id).fetch_optional(conn.as_mut()).await?;
        row.as_ref().map(from_row).transpose()
    }

    /// An organization's endpoints, by device name.
    pub async fn list(&self, org_id: &str) -> Result<Vec<VoiceEndpointRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            &format!(
                "SELECT {COLUMNS} FROM voice_endpoints WHERE org_id = ? ORDER BY device_name, endpoint_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(conn.as_mut()).await?;
        rows.iter().map(from_row).collect()
    }

    /// Change an endpoint's room. `false` when the organization has no such
    /// endpoint.
    pub async fn set_room(&self, org_id: &str, endpoint_id: &str, room: &str) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            conn.as_mut(),
            "UPDATE voice_endpoints SET room = ? WHERE org_id = ? AND endpoint_id = ?",
        );
        let affected = sqlx::query(&sql)
            .bind(room)
            .bind(org_id)
            .bind(endpoint_id)
            .execute(conn.as_mut())
            .await?
            .rows_affected();
        Ok(affected == 1)
    }

    /// Record that the endpoint was seen now.
    pub async fn touch(&self, endpoint_id: &str) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let now = db_now_conn(tx.as_mut()).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE voice_endpoints SET last_seen_at = ? WHERE endpoint_id = ?",
        );
        sqlx::query(&sql).bind(&now).bind(endpoint_id).execute(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Unpair: delete the endpoint and its pinned key. Returns the deleted
    /// row, or `None` when the organization has no such endpoint.
    pub async fn unpair(
        &self,
        org_id: &str,
        endpoint_id: &str,
    ) -> Result<Option<VoiceEndpointRow>> {
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!("SELECT {COLUMNS} FROM voice_endpoints WHERE org_id = ? AND endpoint_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(endpoint_id)
            .fetch_optional(tx.as_mut())
            .await?;
        let Some(row) = row.as_ref().map(from_row).transpose()? else {
            tx.commit().await?;
            return Ok(None);
        };
        let sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM voice_endpoints WHERE org_id = ? AND endpoint_id = ?",
        );
        sqlx::query(&sql).bind(org_id).bind(endpoint_id).execute(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(Some(row))
    }
}
