// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Storage of the remote LLM proxy's authority on the Agent Harbor server
//! (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication and § Certificate
//! distribution; milestone M3 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Backs `llm_proxy_tokens`, `llm_proxy_revoked_devices` and
//! `llm_proxy_registrations`, introduced by
//! `20261018000001_llm_proxy_tokens.up.sql` (the registration's `custody` column
//! by `20261022000100_llm_proxy_registration_custody.up.sql`). The REST handlers
//! (`ah_rest_server::handlers::llm_proxy`) own the token format and the
//! authorization rules; this module stores and answers:
//!
//! * **Only digests.** A token is stored as the lowercase hex SHA-256 of its
//!   value ([`ProxyTokenRow::token_sha256`]); nothing here sees the value.
//! * **Revocation is per token and per device** (decision Q13). Revoking a
//!   device records it in `llm_proxy_revoked_devices` and revokes its tokens
//!   in one transaction; [`LlmProxyStore::insert_device_token`] refuses a
//!   revoked device in the same statement that inserts, so a revoked device
//!   cannot be issued a token until [`LlmProxyStore::allow_device`] removes
//!   the record. [`LlmProxyStore::lookup`] reports the device's revocation
//!   with every token, so even a token inserted concurrently with a device
//!   revocation (a read-committed race the single statements cannot close)
//!   introspects inactive.
//! * **Tenant scoping.** Every statement except the digest lookup is keyed by
//!   `org_id`. The lookup is global because a token's digest is unique; the
//!   caller compares the row's organization with its own.
//!
//! Times are Unix milliseconds of the server clock, supplied by the caller.

use std::collections::HashMap;

use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// The kind of a proxy token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyTokenKind {
    /// A device proxy token: issued to one device, presented to the proxy.
    Device,
    /// A proxy service token: authenticates a proxy to the server.
    Service,
}

impl ProxyTokenKind {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Device => "device",
            Self::Service => "service",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "device" => Ok(Self::Device),
            "service" => Ok(Self::Service),
            other => Err(crate::Error::generic(format!(
                "llm_proxy_tokens.kind holds an unknown kind {other:?}"
            ))),
        }
    }
}

/// A token to store.
#[derive(Debug, Clone, Copy)]
pub struct NewProxyToken<'a> {
    /// Its id (a non-secret handle).
    pub token_id: &'a str,
    /// The owning organization.
    pub org_id: &'a str,
    /// Its kind.
    pub kind: ProxyTokenKind,
    /// Lowercase hex SHA-256 of the token value.
    pub token_sha256: &'a str,
    /// The device a device token is issued to (`None` for service tokens).
    pub device_id: Option<&'a str>,
    /// An optional operator-facing name.
    pub label: Option<&'a str>,
    /// The issuing user, if known.
    pub user_id: Option<&'a str>,
    /// Issue time.
    pub created_at: i64,
    /// Expiry (required for device tokens).
    pub expires_at: Option<i64>,
    /// What a service token may do beyond introspection and registration,
    /// space-separated ([`SERVICE_TOKEN_SCOPES`]); `""` for none and for
    /// every device token.
    pub scopes: &'a str,
}

/// The scope that lets a proxy service token post limit observations to
/// `POST /api/v1/account-limits/observations:batch`
/// (`specs/Account-Limits-Dashboard.md` § REST API; milestone AL15).
pub const ACCOUNT_LIMITS_WRITE_SCOPE: &str = "account-limits:write";

/// The scope that lets a proxy service token post the usage records of the
/// requests it serves to `POST /api/v1/llm-proxy/usage`, which the hub
/// forwards on each session's event stream
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1).
pub const LLM_USAGE_WRITE_SCOPE: &str = "llm-usage:write";

/// The scope that lets a proxy service token read one account's limit
/// history, `GET /api/v1/account-limits/{account_id}/history`, and no other
/// route of the `account-limits` data source: the remote proxy's
/// unspent-limits-loss exporter reads it (`specs/Loss-Metrics.md` § Design,
/// "Hub history read"; milestone LSM2b). The data-auth layer of the server
/// checks it (`ah_rest_server::data_auth`); a write scope does not read.
pub const ACCOUNT_LIMITS_READ_SCOPE: &str = "account-limits:read";

/// Every scope a proxy service token may carry.
pub const SERVICE_TOKEN_SCOPES: &[&str] = &[
    ACCOUNT_LIMITS_WRITE_SCOPE,
    ACCOUNT_LIMITS_READ_SCOPE,
    LLM_USAGE_WRITE_SCOPE,
];

/// A stored token (never its value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTokenRow {
    /// The token id.
    pub token_id: String,
    /// The owning organization.
    pub org_id: String,
    /// Its kind.
    pub kind: ProxyTokenKind,
    /// Lowercase hex SHA-256 of the token value.
    pub token_sha256: String,
    /// The device (device tokens).
    pub device_id: Option<String>,
    /// Operator-facing name.
    pub label: Option<String>,
    /// The issuing user.
    pub user_id: Option<String>,
    /// Issue time.
    pub created_at: i64,
    /// Expiry, if any.
    pub expires_at: Option<i64>,
    /// Revocation time, if revoked.
    pub revoked_at: Option<i64>,
    /// Why it was revoked.
    pub revoked_reason: Option<String>,
    /// Whether the token's device is currently revoked (always `false` for
    /// service tokens).
    pub device_revoked: bool,
    /// The service token's scopes ([`SERVICE_TOKEN_SCOPES`]); empty for
    /// device tokens.
    pub scopes: Vec<String>,
}

impl ProxyTokenRow {
    /// Whether the token is usable at `now`: not revoked, not expired, and
    /// its device (if any) not revoked.
    pub fn is_active_at(&self, now: i64) -> bool {
        self.revoked_at.is_none()
            && !self.device_revoked
            && self.expires_at.is_none_or(|expires_at| now < expires_at)
    }

    /// Whether the token carries `scope`.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|granted| granted == scope)
    }
}

/// Why [`LlmProxyStore::insert_device_token`] stored nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceTokenRefusal {
    /// The device is revoked and has not been allowed again.
    DeviceRevoked,
}

/// A device revocation record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedDeviceRow {
    /// The device.
    pub device_id: String,
    /// When it was revoked.
    pub revoked_at: i64,
    /// Who revoked it.
    pub revoked_by: Option<String>,
    /// Why.
    pub reason: Option<String>,
}

/// The fingerprint report of an organization's proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyRegistrationRow {
    /// The owning organization.
    pub org_id: String,
    /// The URL devices reach the proxy at.
    pub url: String,
    /// Lowercase hex SHA-256 of the CA certificate's DER encoding.
    pub ca_sha256: String,
    /// The CA's `notAfter`, RFC 3339 as reported.
    pub not_after: String,
    /// When the CA was generated, RFC 3339 as reported.
    pub rotated_at: String,
    /// The CA's name constraints, JSON as reported.
    pub name_constraints: String,
    /// The service token that pushed it.
    pub service_token_id: String,
    /// When it was pushed.
    pub updated_at: i64,
    /// The custody fields (`vault_device`, `vault_fingerprint`,
    /// `held_accounts`), JSON as reported, or `None` when the proxy reported
    /// none (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins).
    pub custody: Option<String>,
}

/// Store over the remote proxy tables.
pub struct LlmProxyStore<'a> {
    pool: &'a AnyPool,
}

const TOKEN_COLUMNS: &str = "t.token_id, t.org_id, t.kind, t.token_sha256, t.device_id, t.label, \
     t.user_id, t.created_at, t.expires_at, t.revoked_at, t.revoked_reason, t.scopes, \
     CASE WHEN d.device_id IS NULL THEN 0 ELSE 1 END AS device_revoked";

/// The token table joined with the device revocations of its organization.
const TOKEN_FROM: &str = "llm_proxy_tokens t LEFT JOIN llm_proxy_revoked_devices d \
     ON d.org_id = t.org_id AND d.device_id = t.device_id";

fn token_row(row: &sqlx::any::AnyRow) -> Result<ProxyTokenRow> {
    let kind: String = row.try_get("kind")?;
    // The CASE expression is an integer on both backends; some drivers widen
    // it differently, so accept either width.
    let device_revoked = match row.try_get::<i64, _>("device_revoked") {
        Ok(value) => value != 0,
        Err(_) => row.try_get::<i32, _>("device_revoked")? != 0,
    };
    Ok(ProxyTokenRow {
        token_id: row.try_get("token_id")?,
        org_id: row.try_get("org_id")?,
        kind: ProxyTokenKind::parse(&kind)?,
        token_sha256: row.try_get("token_sha256")?,
        device_id: row.try_get("device_id")?,
        label: row.try_get("label")?,
        user_id: row.try_get("user_id")?,
        created_at: row.try_get("created_at")?,
        expires_at: row.try_get("expires_at")?,
        revoked_at: row.try_get("revoked_at")?,
        revoked_reason: row.try_get("revoked_reason")?,
        device_revoked,
        scopes: row
            .try_get::<String, _>("scopes")?
            .split_whitespace()
            .map(str::to_string)
            .collect(),
    })
}

fn registration_row(row: &sqlx::any::AnyRow) -> Result<ProxyRegistrationRow> {
    Ok(ProxyRegistrationRow {
        org_id: row.try_get("org_id")?,
        url: row.try_get("url")?,
        ca_sha256: row.try_get("ca_sha256")?,
        not_after: row.try_get("not_after")?,
        rotated_at: row.try_get("rotated_at")?,
        name_constraints: row.try_get("name_constraints")?,
        service_token_id: row.try_get("service_token_id")?,
        updated_at: row.try_get("updated_at")?,
        custody: row.try_get("custody")?,
    })
}

/// Filter of [`LlmProxyStore::list_tokens`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ProxyTokenFilter<'a> {
    /// Only this kind.
    pub kind: Option<ProxyTokenKind>,
    /// Only this device's tokens.
    pub device_id: Option<&'a str>,
    /// Only tokens issued by this user.
    pub user_id: Option<&'a str>,
}

impl<'a> LlmProxyStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Store a service token.
    pub async fn insert_service_token(&self, token: &NewProxyToken<'_>) -> Result<()> {
        if token.kind != ProxyTokenKind::Service || token.device_id.is_some() {
            return Err(crate::Error::generic(
                "insert_service_token needs a service token without a device",
            ));
        }
        let sql = portable(
            self.pool,
            "INSERT INTO llm_proxy_tokens \
               (token_id, org_id, kind, token_sha256, device_id, label, user_id, created_at, \
                expires_at, scopes) \
             VALUES (?, ?, 'service', ?, NULL, ?, ?, ?, ?, ?)",
        )
        .await?;
        sqlx::query(&sql)
            .bind(token.token_id)
            .bind(token.org_id)
            .bind(token.token_sha256)
            .bind(token.label)
            .bind(token.user_id)
            .bind(token.created_at)
            .bind(token.expires_at)
            .bind(token.scopes)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Store a device token unless its device is revoked in its
    /// organization. The check and the insert are one statement.
    pub async fn insert_device_token(
        &self,
        token: &NewProxyToken<'_>,
    ) -> Result<std::result::Result<(), DeviceTokenRefusal>> {
        let (Some(device_id), Some(expires_at), ProxyTokenKind::Device, "") =
            (token.device_id, token.expires_at, token.kind, token.scopes)
        else {
            return Err(crate::Error::generic(
                "insert_device_token needs a device token with a device, an expiry and no scope",
            ));
        };
        let sql = portable(
            self.pool,
            "INSERT INTO llm_proxy_tokens \
               (token_id, org_id, kind, token_sha256, device_id, label, user_id, created_at, \
                expires_at) \
             SELECT ?, ?, 'device', ?, ?, ?, ?, ?, ? \
             WHERE NOT EXISTS (SELECT 1 FROM llm_proxy_revoked_devices \
                               WHERE org_id = ? AND device_id = ?)",
        )
        .await?;
        let inserted = sqlx::query(&sql)
            .bind(token.token_id)
            .bind(token.org_id)
            .bind(token.token_sha256)
            .bind(device_id)
            .bind(token.label)
            .bind(token.user_id)
            .bind(token.created_at)
            .bind(expires_at)
            .bind(token.org_id)
            .bind(device_id)
            .execute(self.pool)
            .await?;
        Ok(if inserted.rows_affected() == 1 {
            Ok(())
        } else {
            Err(DeviceTokenRefusal::DeviceRevoked)
        })
    }

    /// The token whose digest is `token_sha256`, in any organization, with
    /// its device's revocation state.
    pub async fn lookup(&self, token_sha256: &str) -> Result<Option<ProxyTokenRow>> {
        let sql = portable(
            self.pool,
            &format!("SELECT {TOKEN_COLUMNS} FROM {TOKEN_FROM} WHERE t.token_sha256 = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(token_sha256).fetch_optional(self.pool).await?;
        row.as_ref().map(token_row).transpose()
    }

    /// The token `token_id` of `org_id`.
    pub async fn get_token(&self, org_id: &str, token_id: &str) -> Result<Option<ProxyTokenRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {TOKEN_COLUMNS} FROM {TOKEN_FROM} WHERE t.org_id = ? AND t.token_id = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(token_id).fetch_optional(self.pool).await?;
        row.as_ref().map(token_row).transpose()
    }

    /// The tokens of `org_id` matching `filter`, newest first.
    pub async fn list_tokens(
        &self,
        org_id: &str,
        filter: ProxyTokenFilter<'_>,
    ) -> Result<Vec<ProxyTokenRow>> {
        let mut sql = format!("SELECT {TOKEN_COLUMNS} FROM {TOKEN_FROM} WHERE t.org_id = ?");
        if filter.kind.is_some() {
            sql.push_str(" AND t.kind = ?");
        }
        if filter.device_id.is_some() {
            sql.push_str(" AND t.device_id = ?");
        }
        if filter.user_id.is_some() {
            sql.push_str(" AND t.user_id = ?");
        }
        sql.push_str(" ORDER BY t.created_at DESC, t.token_id DESC");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(kind) = filter.kind {
            query = query.bind(kind.as_str());
        }
        if let Some(device_id) = filter.device_id {
            query = query.bind(device_id);
        }
        if let Some(user_id) = filter.user_id {
            query = query.bind(user_id);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(token_row).collect()
    }

    /// Revoke the token `token_id` of `org_id`. Returns whether it was
    /// active before (an already revoked token keeps its first revocation).
    pub async fn revoke_token(
        &self,
        org_id: &str,
        token_id: &str,
        now: i64,
        reason: &str,
    ) -> Result<bool> {
        let sql = portable(
            self.pool,
            "UPDATE llm_proxy_tokens SET revoked_at = ?, revoked_reason = ? \
             WHERE org_id = ? AND token_id = ? AND revoked_at IS NULL",
        )
        .await?;
        let updated = sqlx::query(&sql)
            .bind(now)
            .bind(reason)
            .bind(org_id)
            .bind(token_id)
            .execute(self.pool)
            .await?;
        Ok(updated.rows_affected() == 1)
    }

    /// Revoke `device_id` in `org_id`: record the revocation (an existing
    /// record keeps its first time) and revoke every unrevoked token of the
    /// device, in one transaction. Returns how many tokens were revoked.
    pub async fn revoke_device(
        &self,
        org_id: &str,
        device_id: &str,
        now: i64,
        revoked_by: Option<&str>,
        reason: Option<&str>,
    ) -> Result<u64> {
        let mut tx = self.pool.begin().await?;
        // SQLite: the first statement writes, so the transaction holds the
        // writer lock from the start (State-Persistence.md, "A transaction
        // that will write must write first").
        let record = portable_conn(
            tx.as_mut(),
            "INSERT INTO llm_proxy_revoked_devices (org_id, device_id, revoked_at, revoked_by, \
               reason) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, device_id) DO NOTHING",
        );
        sqlx::query(&record)
            .bind(org_id)
            .bind(device_id)
            .bind(now)
            .bind(revoked_by)
            .bind(reason)
            .execute(tx.as_mut())
            .await?;
        let revoke = portable_conn(
            tx.as_mut(),
            "UPDATE llm_proxy_tokens SET revoked_at = ?, revoked_reason = 'device revoked' \
             WHERE org_id = ? AND device_id = ? AND revoked_at IS NULL",
        );
        let revoked = sqlx::query(&revoke)
            .bind(now)
            .bind(org_id)
            .bind(device_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(revoked)
    }

    /// Allow `device_id` in `org_id` again. Returns whether it was revoked.
    /// Its revoked tokens stay revoked.
    pub async fn allow_device(&self, org_id: &str, device_id: &str) -> Result<bool> {
        let sql = portable(
            self.pool,
            "DELETE FROM llm_proxy_revoked_devices WHERE org_id = ? AND device_id = ?",
        )
        .await?;
        let deleted = sqlx::query(&sql).bind(org_id).bind(device_id).execute(self.pool).await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// The revocation record of `device_id` in `org_id`, if revoked.
    pub async fn revoked_device(
        &self,
        org_id: &str,
        device_id: &str,
    ) -> Result<Option<RevokedDeviceRow>> {
        let sql = portable(
            self.pool,
            "SELECT device_id, revoked_at, revoked_by, reason FROM llm_proxy_revoked_devices \
             WHERE org_id = ? AND device_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(org_id).bind(device_id).fetch_optional(self.pool).await?;
        row.map(|row| {
            Ok(RevokedDeviceRow {
                device_id: row.try_get("device_id")?,
                revoked_at: row.try_get("revoked_at")?,
                revoked_by: row.try_get("revoked_by")?,
                reason: row.try_get("reason")?,
            })
        })
        .transpose()
    }

    /// Store `registration` as its organization's fingerprint report,
    /// replacing the previous one.
    pub async fn upsert_registration(&self, registration: &ProxyRegistrationRow) -> Result<()> {
        let sql = portable(
            self.pool,
            "INSERT INTO llm_proxy_registrations \
               (org_id, url, ca_sha256, not_after, rotated_at, name_constraints, \
                service_token_id, updated_at, custody) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id) DO UPDATE SET \
               url = excluded.url, ca_sha256 = excluded.ca_sha256, \
               not_after = excluded.not_after, rotated_at = excluded.rotated_at, \
               name_constraints = excluded.name_constraints, \
               service_token_id = excluded.service_token_id, updated_at = excluded.updated_at, \
               custody = excluded.custody",
        )
        .await?;
        sqlx::query(&sql)
            .bind(&registration.org_id)
            .bind(&registration.url)
            .bind(&registration.ca_sha256)
            .bind(&registration.not_after)
            .bind(&registration.rotated_at)
            .bind(&registration.name_constraints)
            .bind(&registration.service_token_id)
            .bind(registration.updated_at)
            .bind(registration.custody.as_deref())
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// The fingerprint report of `org_id`, if a proxy pushed one.
    ///
    /// One pooled connection: the dialect is read from it
    /// ([`portable_conn`]) rather than from a probe that would wait for a
    /// connection of its own first.
    pub async fn registration(&self, org_id: &str) -> Result<Option<ProxyRegistrationRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT org_id, url, ca_sha256, not_after, rotated_at, name_constraints, \
               service_token_id, updated_at, custody \
             FROM llm_proxy_registrations WHERE org_id = ?",
        );
        let row = sqlx::query(&sql).bind(org_id).fetch_optional(&mut *conn).await?;
        row.as_ref().map(registration_row).transpose()
    }
}

/// The most session ids one [`session_launchers_on`] statement names: a whole
/// usage batch of the remote proxy (`ah_rest_api_contract`'s
/// `LLM_PROXY_USAGE_BATCH_MAX`, 500) is one statement.
pub const SESSION_LAUNCHERS_CHUNK: usize = 500;

/// The statement of [`session_launchers_on`] for `count` session ids, with `?`
/// placeholders: with `direct_sessions`, the organization of the direct-session
/// join first; then the organization; then the ids. Each table is reached by
/// its key (`sessions` by `id`, `tasks` by `id`, `direct_sessions` by
/// `session_id`), never scanned. Public so the query-plan test
/// (`tests/session_lookup_plans.rs`) explains exactly this statement.
pub fn session_launchers_sql(count: usize, direct_sessions: bool) -> String {
    let placeholders = vec!["?"; count.max(1)].join(", ");
    let (direct_columns, direct_join) = if direct_sessions {
        (
            ", d.session_id AS direct_session_id, d.launcher_user_id AS direct_launcher",
            " LEFT JOIN direct_sessions d ON d.session_id = s.id AND d.org_id = ?",
        )
    } else {
        ("", "")
    };
    format!(
        "SELECT s.id AS session_id, t.created_by_user_id AS task_launcher{direct_columns} \
           FROM sessions s LEFT JOIN tasks t ON t.id = s.task_id{direct_join} \
          WHERE CAST(s.org_id AS TEXT) = ? AND s.id IN ({placeholders})"
    )
}

/// The launcher on record of each of `session_ids` that has a row in
/// organization `org_id`, in one statement per [`SESSION_LAUNCHERS_CHUNK`]
/// ids, on `conn` (the caller's tenant transaction). A session with no row
/// there is absent from the map. The launcher is the user who created the
/// session's task (`tasks.created_by_user_id`), or, for a direct session,
/// which has no task, the user its first registration was authenticated as
/// (`direct_sessions.launcher_user_id`); `None` when neither is recorded, a
/// blank id counting as none. The remote proxy's usage records of a session
/// with a row are accepted only from that user's device
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1).
///
/// `direct_sessions` joins the direct-session registrations, which only a
/// single-user server keeps: a hosted deployment's serving role has no
/// authority on that table, so a multi-tenant caller passes `false`.
pub async fn session_launchers_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_ids: &[&str],
    direct_sessions: bool,
) -> Result<HashMap<String, Option<String>>> {
    let nonblank = |user: Option<String>| user.filter(|user| !user.trim().is_empty());
    let mut launchers = HashMap::new();
    for chunk in session_ids.chunks(SESSION_LAUNCHERS_CHUNK) {
        let sql = portable_conn(conn, &session_launchers_sql(chunk.len(), direct_sessions));
        let mut query = sqlx::query(&sql);
        if direct_sessions {
            query = query.bind(org_id);
        }
        query = query.bind(org_id);
        for id in chunk {
            query = query.bind(*id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            let session_id: String = row.try_get("session_id")?;
            let mut launcher = nonblank(row.try_get("task_launcher")?);
            if launcher.is_none() && direct_sessions {
                let direct: Option<String> = row.try_get("direct_session_id")?;
                if direct.is_some() {
                    launcher = nonblank(row.try_get("direct_launcher")?);
                }
            }
            launchers.insert(session_id, launcher);
        }
    }
    Ok(launchers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        revoked_at: Option<i64>,
        expires_at: Option<i64>,
        device_revoked: bool,
    ) -> ProxyTokenRow {
        ProxyTokenRow {
            token_id: "t".into(),
            org_id: "o".into(),
            kind: ProxyTokenKind::Device,
            token_sha256: "0".repeat(64),
            device_id: Some("d".into()),
            label: None,
            user_id: None,
            created_at: 0,
            expires_at,
            revoked_at,
            revoked_reason: None,
            device_revoked,
            scopes: Vec::new(),
        }
    }

    #[test]
    fn activity_requires_unrevoked_unexpired_token_and_device() {
        assert!(row(None, Some(10), false).is_active_at(9));
        assert!(
            !row(None, Some(10), false).is_active_at(10),
            "expiry is exclusive"
        );
        assert!(!row(Some(1), Some(10), false).is_active_at(2));
        assert!(!row(None, Some(10), true).is_active_at(2));
        assert!(row(None, None, false).is_active_at(i64::MAX));
    }

    #[test]
    fn kinds_round_trip() {
        for kind in [ProxyTokenKind::Device, ProxyTokenKind::Service] {
            assert_eq!(ProxyTokenKind::parse(kind.as_str()).expect("parse"), kind);
        }
        assert!(ProxyTokenKind::parse("other").is_err());
    }
}
