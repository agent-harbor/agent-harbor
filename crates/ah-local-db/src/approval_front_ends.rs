// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The front-ends an organization's person enrolled to decide approval requests
//! themselves (`specs/Interactive-Login-Requests.md` APR-AREQ12; migration
//! `20261205000200_approval_front_ends`).
//!
//! Each front-end holds a decision key in its platform's key store, used only
//! after the platform confirms the person. Only the key's public half is
//! stored: a P-256 point, uncompressed SEC1, base64url. The signature checks
//! themselves live with the server (`ah-rest-server`'s `approval_front_end`).
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]), so on
//! PostgreSQL the forced tenant floor on `org_id` applies to every statement.

use sqlx::Row;

use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// One enrolled front-end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalFrontEnd {
    /// Its name in the organization (`codetracer`).
    pub name: String,
    /// The decision key's public half: a P-256 point, uncompressed SEC1,
    /// base64url.
    pub public_key: String,
    /// The person who enrolled it; its decisions are that person's.
    pub enrolled_by: String,
    /// When it was enrolled.
    pub enrolled_at: String,
    /// When it last decided a request.
    pub last_used_at: Option<String>,
    /// When it was revoked; a revoked front-end decides nothing.
    pub revoked_at: Option<String>,
}

impl ApprovalFrontEnd {
    /// Whether its decisions are accepted.
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }
}

/// What enrolling a front-end did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enrolled {
    /// The front-end is enrolled.
    Stored,
    /// The organization already has a front-end of this name (revoked ones
    /// included); nothing was changed.
    NameTaken,
}

/// The longest front-end name accepted.
pub const MAX_FRONT_END_NAME_LEN: usize = 64;

/// The front-ends of an organization.
pub struct ApprovalFrontEnds;

const COLUMNS: &str = "name, public_key, enrolled_by, enrolled_at, last_used_at, revoked_at";

impl ApprovalFrontEnds {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<ApprovalFrontEnd> {
        Ok(ApprovalFrontEnd {
            name: row.try_get("name")?,
            public_key: row.try_get("public_key")?,
            enrolled_by: row.try_get("enrolled_by")?,
            enrolled_at: row.try_get("enrolled_at")?,
            last_used_at: row.try_get("last_used_at")?,
            revoked_at: row.try_get("revoked_at")?,
        })
    }

    /// Enrol `name` in `org_id` with `public_key`, by `enrolled_by`. A name the
    /// organization already has, revoked or not, is left as it is: a revoked
    /// front-end is not enrolled again under its old name.
    pub async fn enrol(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &str,
        public_key: &str,
        enrolled_by: &str,
    ) -> crate::Result<Enrolled> {
        let name_ok = !name.is_empty()
            && name.len() <= MAX_FRONT_END_NAME_LEN
            && name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' || byte == b'.'
            });
        if !name_ok {
            return Err(crate::Error::generic(
                "a front-end name needs 1..=64 ASCII letters, digits, '-', '_' or '.'",
            ));
        }
        if public_key.is_empty() || enrolled_by.is_empty() {
            return Err(crate::Error::generic(
                "a front-end needs its public key and the person enrolling it",
            ));
        }
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "INSERT INTO approval_front_ends \
             (org_id, name, public_key, enrolled_by, enrolled_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, name) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(name)
            .bind(public_key)
            .bind(enrolled_by)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(if done.rows_affected() == 1 {
            Enrolled::Stored
        } else {
            Enrolled::NameTaken
        })
    }

    /// The front-ends of `org_id`, revoked ones included, by name.
    pub async fn list(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
    ) -> crate::Result<Vec<ApprovalFrontEnd>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM approval_front_ends WHERE org_id = ? ORDER BY name"),
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The front-end `name` of `org_id`, revoked or not.
    pub async fn find(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &str,
    ) -> crate::Result<Option<ApprovalFrontEnd>> {
        let sql = portable_conn(
            conn,
            &format!("SELECT {COLUMNS} FROM approval_front_ends WHERE org_id = ? AND name = ?"),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(name).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Record that `name` decided a request now.
    pub async fn record_use(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &str,
    ) -> crate::Result<()> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE approval_front_ends SET last_used_at = ? WHERE org_id = ? AND name = ?",
        );
        sqlx::query(&sql).bind(&now).bind(org_id).bind(name).execute(&mut *conn).await?;
        Ok(())
    }

    /// Revoke `name`; `false` when the organization has no such front-end or
    /// it was revoked before.
    pub async fn revoke(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        name: &str,
    ) -> crate::Result<bool> {
        let now = db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            "UPDATE approval_front_ends SET revoked_at = ? \
             WHERE org_id = ? AND name = ? AND revoked_at IS NULL",
        );
        let done = sqlx::query(&sql).bind(&now).bind(org_id).bind(name).execute(&mut *conn).await?;
        Ok(done.rows_affected() == 1)
    }
}
