// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The passkeys a person of an organization registered to confirm, on a hosted
//! (multi-tenant) deployment, that it is them acting on an approval request or
//! granting the payment capability (`specs/Interactive-Login-Requests.md`
//! APR-AREQ6; migration `20261117000300_person_passkeys`).
//!
//! Only public material is stored: the WebAuthn credential id, the ES256 public
//! key as an uncompressed SEC1 point (both base64url) and the signature counter
//! of the last accepted assertion
//! (<https://www.w3.org/TR/webauthn-3/#sctn-sign-counter>). The ceremony checks
//! themselves live with the server (`ah-rest-server`'s `person_passkey`).
//!
//! Rows are scoped by organization and person. Every function runs on a
//! caller-owned connection, normally the caller's org-scoped transaction
//! ([`crate::Database::begin_tenant_tx`]), so on PostgreSQL the forced tenant
//! floor on `org_id` applies to every statement.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One registered passkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonPasskey {
    /// The WebAuthn credential id, base64url without padding.
    pub credential_id: String,
    /// The person it belongs to.
    pub user_id: String,
    /// The ES256 public key, an uncompressed SEC1 point, base64url.
    pub public_key: String,
    /// The signature counter of the last accepted assertion (or of the
    /// registration).
    pub sign_count: u32,
    /// The name the person gave it.
    pub nickname: String,
    /// When it was registered.
    pub created_at: String,
    /// When it last confirmed the person.
    pub last_used_at: Option<String>,
    /// When it was disabled; a disabled passkey never confirms anyone.
    pub disabled_at: Option<String>,
}

impl PersonPasskey {
    /// Whether it may confirm the person.
    pub fn is_active(&self) -> bool {
        self.disabled_at.is_none()
    }
}

/// What registering a passkey did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registered {
    /// The passkey is stored.
    Stored,
    /// A passkey with this credential id is already registered in the
    /// organization; nothing was changed.
    AlreadyRegistered,
}

/// The longest credential id accepted, in base64url characters: WebAuthn
/// credential ids are at most 1023 bytes
/// (<https://www.w3.org/TR/webauthn-3/#credential-id>), 1364 characters
/// encoded.
pub const MAX_CREDENTIAL_ID_LEN: usize = 1364;

/// The passkeys of an organization's people.
pub struct PersonPasskeys;

const COLUMNS: &str = "credential_id, user_id, public_key, sign_count, nickname, created_at, last_used_at, \
     disabled_at";

impl PersonPasskeys {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<PersonPasskey> {
        let sign_count: i64 = row.try_get("sign_count")?;
        Ok(PersonPasskey {
            credential_id: row.try_get("credential_id")?,
            user_id: row.try_get("user_id")?,
            public_key: row.try_get("public_key")?,
            sign_count: u32::try_from(sign_count).map_err(|_| {
                crate::Error::generic(format!("{sign_count} is not a WebAuthn signature counter"))
            })?,
            nickname: row.try_get("nickname")?,
            created_at: row.try_get("created_at")?,
            last_used_at: row.try_get("last_used_at")?,
            disabled_at: row.try_get("disabled_at")?,
        })
    }

    /// Register a passkey of `user_id` in `org_id`. A credential id already
    /// registered in the organization (to anyone) is left as it is.
    pub async fn register(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        credential_id: &str,
        public_key: &str,
        sign_count: u32,
        nickname: &str,
    ) -> crate::Result<Registered> {
        if credential_id.is_empty() || credential_id.len() > MAX_CREDENTIAL_ID_LEN {
            return Err(crate::Error::generic(
                "a passkey credential id needs 1..=1364 base64url characters",
            ));
        }
        if user_id.is_empty() || public_key.is_empty() {
            return Err(crate::Error::generic(
                "a passkey needs its person and its public key",
            ));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO person_passkeys \
             (org_id, credential_id, user_id, public_key, sign_count, nickname, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, credential_id) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(credential_id)
            .bind(user_id)
            .bind(public_key)
            .bind(i64::from(sign_count))
            .bind(nickname)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(if done.rows_affected() == 1 {
            Registered::Stored
        } else {
            Registered::AlreadyRegistered
        })
    }

    /// The passkeys of `user_id` in `org_id`, disabled ones included, oldest
    /// first.
    pub async fn list_for_person(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
    ) -> crate::Result<Vec<PersonPasskey>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM person_passkeys WHERE org_id = ? AND user_id = ? \
                 ORDER BY created_at, credential_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(user_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Whether `user_id` has a passkey in `org_id` that may confirm them.
    pub async fn has_active(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
    ) -> crate::Result<bool> {
        Ok(Self::list_for_person(conn, org_id, user_id)
            .await?
            .iter()
            .any(PersonPasskey::is_active))
    }

    /// The passkey `credential_id` of `user_id` in `org_id`, when that person
    /// registered it.
    pub async fn find(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        credential_id: &str,
    ) -> crate::Result<Option<PersonPasskey>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {COLUMNS} FROM person_passkeys \
                 WHERE org_id = ? AND user_id = ? AND credential_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(user_id)
            .bind(credential_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Record an accepted assertion: the counter moves from `previous` to
    /// `count`. The update applies only while the stored counter is still
    /// `previous` and the passkey is active, so of two assertions verified at
    /// once against the same counter only one is accepted. Returns whether it
    /// applied.
    pub async fn record_assertion(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        credential_id: &str,
        previous: u32,
        count: u32,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE person_passkeys SET sign_count = ?, last_used_at = ? \
             WHERE org_id = ? AND credential_id = ? AND sign_count = ? AND disabled_at IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(i64::from(count))
            .bind(&now)
            .bind(org_id)
            .bind(credential_id)
            .bind(i64::from(previous))
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Disable `credential_id` in `org_id` (its counter went backwards: the
    /// authenticator may have been cloned). Returns whether it was active.
    pub async fn disable(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        credential_id: &str,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE person_passkeys SET disabled_at = ? \
             WHERE org_id = ? AND credential_id = ? AND disabled_at IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(&now)
            .bind(org_id)
            .bind(credential_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}
