// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User logins of an OSS single-user hub (`specs/Hub-User-Login.md`
//! HUL-AREQ3, HUL-AREQ4; migration `20261121000200_hub_user_logins`).
//!
//! Three stores:
//!
//! * [`HubDeviceGrants`]: the device-authorization grants of
//!   [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628) a host started with its
//!   device credential, until the user approves or denies them and the host
//!   collects the login (once).
//! * [`HubUserLogins`]: the user login sessions granted to hosts, with the
//!   rotation counter of their refresh token and their revocation, which
//!   also revokes the remote LLM proxy tokens a login issued.
//! * [`HubExecutorDevices`]: which device key enrolled which executor, so
//!   revoking the executor revokes the logins granted to that device.
//!
//! No secret is stored: a grant is keyed by the SHA-256 of its device code, and
//! a refresh token is a MAC over a login's id and rotation counter that the
//! server derives (`ah-rest-server`'s `hub_login`), so the database holds only
//! the counter. Times are Unix seconds supplied by the caller, which keeps the
//! lifetimes (configurable for tests) in one place: the server.
//!
//! Every function runs on a caller-owned connection, normally a tenant
//! transaction ([`crate::Database::begin_tenant_tx`]) of the hub's single
//! organization.

use sqlx::Row;

use crate::dialect::portable_conn;

/// Where a device-authorization grant stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceGrantState {
    /// Waiting for the user.
    Pending,
    /// The user approved it; the host has not collected the login yet.
    Approved,
    /// The user denied it.
    Denied,
    /// The host collected the login. A device code is single use.
    Redeemed,
}

impl DeviceGrantState {
    /// The value stored in `hub_device_grants.state`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Redeemed => "redeemed",
        }
    }

    fn parse(value: &str) -> crate::Result<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "redeemed" => Ok(Self::Redeemed),
            other => Err(crate::Error::generic(format!(
                "unknown device grant state {other:?}"
            ))),
        }
    }
}

/// One device-authorization grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceGrant {
    /// SHA-256 (hex) of the device code.
    pub device_code_hash: String,
    /// The code the user approves.
    pub user_code: String,
    /// The name the host advertised.
    pub device_name: String,
    /// The name of the device credential's key, when it has one.
    pub key_name: Option<String>,
    /// The address the request came from.
    pub remote_addr: String,
    /// When the host asked (Unix seconds).
    pub requested_at: i64,
    /// When the device code stops being honored (Unix seconds).
    pub expires_at: i64,
    /// When the host last polled for the login (Unix seconds).
    pub last_polled_at: Option<i64>,
    /// Where it stands.
    pub state: DeviceGrantState,
    /// The user who approved or denied it.
    pub decided_by: Option<String>,
    /// The login the host collected.
    pub login_id: Option<String>,
}

/// A grant to record.
#[derive(Debug, Clone)]
pub struct NewDeviceGrant<'a> {
    pub device_code_hash: &'a str,
    pub user_code: &'a str,
    pub device_name: &'a str,
    pub key_name: Option<&'a str>,
    pub remote_addr: &'a str,
    pub requested_at: i64,
    pub expires_at: i64,
}

/// The device-authorization grants of a hub.
pub struct HubDeviceGrants;

const GRANT_COLUMNS: &str = "device_code_hash, user_code, device_name, key_name, remote_addr, \
     requested_at, expires_at, last_polled_at, state, decided_by, login_id";

impl HubDeviceGrants {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<DeviceGrant> {
        let state: String = row.try_get("state")?;
        Ok(DeviceGrant {
            device_code_hash: row.try_get("device_code_hash")?,
            user_code: row.try_get("user_code")?,
            device_name: row.try_get("device_name")?,
            key_name: row.try_get("key_name")?,
            remote_addr: row.try_get("remote_addr")?,
            requested_at: row.try_get("requested_at")?,
            expires_at: row.try_get("expires_at")?,
            last_polled_at: row.try_get("last_polled_at")?,
            state: DeviceGrantState::parse(&state)?,
            decided_by: row.try_get("decided_by")?,
            login_id: row.try_get("login_id")?,
        })
    }

    /// Record a new pending grant. Fails when the user code is taken by a
    /// grant still kept (the caller draws another code and retries).
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        grant: &NewDeviceGrant<'_>,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "INSERT INTO hub_device_grants \
             (org_id, device_code_hash, user_code, device_name, key_name, remote_addr, \
              requested_at, expires_at, state) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'pending')",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(grant.device_code_hash)
            .bind(grant.user_code)
            .bind(grant.device_name)
            .bind(grant.key_name)
            .bind(grant.remote_addr)
            .bind(grant.requested_at)
            .bind(grant.expires_at)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Forget the grants that expired before `before` (Unix seconds), so their
    /// user codes can be drawn again.
    pub async fn prune_expired(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        before: i64,
    ) -> crate::Result<u64> {
        let sql = portable_conn(
            conn,
            "DELETE FROM hub_device_grants WHERE org_id = ? AND expires_at < ?",
        );
        let done = sqlx::query(&sql).bind(org_id).bind(before).execute(&mut *conn).await?;
        Ok(done.rows_affected())
    }

    /// The grant of a device code, by the code's hash.
    pub async fn find_by_device_code_hash(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        device_code_hash: &str,
    ) -> crate::Result<Option<DeviceGrant>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {GRANT_COLUMNS} FROM hub_device_grants \
                 WHERE org_id = ? AND device_code_hash = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(device_code_hash)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The grant of a user code.
    pub async fn find_by_user_code(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_code: &str,
    ) -> crate::Result<Option<DeviceGrant>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {GRANT_COLUMNS} FROM hub_device_grants \
                 WHERE org_id = ? AND user_code = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(user_code)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Approve (`approve`) or deny a pending, unexpired grant as `user_id`.
    /// Returns whether it applied: a grant that was decided already, or that
    /// expired, is left as it is.
    pub async fn decide(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_code: &str,
        approve: bool,
        user_id: &str,
        now: i64,
    ) -> crate::Result<bool> {
        let state = if approve {
            DeviceGrantState::Approved
        } else {
            DeviceGrantState::Denied
        };
        let sql = portable_conn(
            conn,
            "UPDATE hub_device_grants SET state = ?, decided_by = ?, decided_at = ? \
             WHERE org_id = ? AND user_code = ? AND state = 'pending' AND expires_at > ?",
        );
        let done = sqlx::query(&sql)
            .bind(state.as_str())
            .bind(user_id)
            .bind(now)
            .bind(org_id)
            .bind(user_code)
            .bind(now)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Record a poll of the token endpoint (the next poll's `slow_down`
    /// check, RFC 8628 §3.5, compares against it).
    pub async fn record_poll(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        device_code_hash: &str,
        now: i64,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE hub_device_grants SET last_polled_at = ? \
             WHERE org_id = ? AND device_code_hash = ?",
        );
        sqlx::query(&sql)
            .bind(now)
            .bind(org_id)
            .bind(device_code_hash)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Mark an approved, unexpired grant redeemed by the login `login_id`.
    /// Returns whether it applied; of two polls racing for one approval only
    /// one redeems it, which is what makes a device code single use.
    pub async fn redeem(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        device_code_hash: &str,
        login_id: &str,
        now: i64,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "UPDATE hub_device_grants SET state = 'redeemed', login_id = ? \
             WHERE org_id = ? AND device_code_hash = ? AND state = 'approved' AND expires_at > ?",
        );
        let done = sqlx::query(&sql)
            .bind(login_id)
            .bind(org_id)
            .bind(device_code_hash)
            .bind(now)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}

/// One user login granted to a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserLogin {
    /// The login's id (what `DELETE /api/v1/auth/sessions/{id}` names).
    pub login_id: String,
    /// The user it authorizes calls for.
    pub user_id: String,
    /// The name the host advertised when it asked.
    pub device_name: String,
    /// The device credential's key name, when it had one.
    pub key_name: Option<String>,
    /// The address the host asked from.
    pub remote_addr: String,
    /// When the user granted it (Unix seconds).
    pub created_at: i64,
    /// When it was last renewed (Unix seconds).
    pub last_refreshed_at: Option<i64>,
    /// When its refresh token stops renewing it, when the operator configured
    /// a lifetime (Unix seconds).
    pub refresh_expires_at: Option<i64>,
    /// The refresh token's rotation counter.
    pub generation: i64,
    /// Until when the previous generation's refresh token is still accepted
    /// (Unix seconds).
    pub previous_valid_until: Option<i64>,
    /// When it was revoked (Unix seconds).
    pub revoked_at: Option<i64>,
}

impl UserLogin {
    /// Whether it still authorizes calls at `now`.
    pub fn is_active(&self, now: i64) -> bool {
        self.revoked_at.is_none() && self.refresh_expires_at.is_none_or(|expires| expires > now)
    }
}

/// A login to record.
#[derive(Debug, Clone)]
pub struct NewUserLogin<'a> {
    pub login_id: &'a str,
    pub user_id: &'a str,
    pub device_name: &'a str,
    pub key_name: Option<&'a str>,
    pub remote_addr: &'a str,
    pub created_at: i64,
    pub refresh_expires_at: Option<i64>,
}

/// The user logins a hub granted.
pub struct HubUserLogins;

const LOGIN_COLUMNS: &str = "login_id, user_id, device_name, key_name, remote_addr, created_at, \
     last_refreshed_at, refresh_expires_at, generation, previous_valid_until, revoked_at";

impl HubUserLogins {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<UserLogin> {
        Ok(UserLogin {
            login_id: row.try_get("login_id")?,
            user_id: row.try_get("user_id")?,
            device_name: row.try_get("device_name")?,
            key_name: row.try_get("key_name")?,
            remote_addr: row.try_get("remote_addr")?,
            created_at: row.try_get("created_at")?,
            last_refreshed_at: row.try_get("last_refreshed_at")?,
            refresh_expires_at: row.try_get("refresh_expires_at")?,
            generation: row.try_get("generation")?,
            previous_valid_until: row.try_get("previous_valid_until")?,
            revoked_at: row.try_get("revoked_at")?,
        })
    }

    /// Record a new login at generation 0.
    pub async fn insert(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        login: &NewUserLogin<'_>,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "INSERT INTO hub_user_logins \
             (org_id, login_id, user_id, device_name, key_name, remote_addr, created_at, \
              refresh_expires_at, generation) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0)",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(login.login_id)
            .bind(login.user_id)
            .bind(login.device_name)
            .bind(login.key_name)
            .bind(login.remote_addr)
            .bind(login.created_at)
            .bind(login.refresh_expires_at)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The login `login_id`.
    pub async fn find(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        login_id: &str,
    ) -> crate::Result<Option<UserLogin>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {LOGIN_COLUMNS} FROM hub_user_logins WHERE org_id = ? AND login_id = ?"
            ),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(login_id).fetch_optional(&mut *conn).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// The logins of `user_id`, revoked ones included, oldest first.
    pub async fn list_for_user(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
    ) -> crate::Result<Vec<UserLogin>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {LOGIN_COLUMNS} FROM hub_user_logins WHERE org_id = ? AND user_id = ? \
                 ORDER BY created_at, login_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(user_id).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Rotate the refresh token of an unrevoked login from generation
    /// `from_generation` to the next, keeping the rotated-out token valid
    /// until `previous_valid_until`. Returns whether it applied: of two
    /// renewals racing on one generation only one rotates.
    pub async fn rotate(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        login_id: &str,
        from_generation: i64,
        now: i64,
        previous_valid_until: i64,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "UPDATE hub_user_logins \
             SET generation = generation + 1, previous_valid_until = ?, last_refreshed_at = ? \
             WHERE org_id = ? AND login_id = ? AND generation = ? AND revoked_at IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(previous_valid_until)
            .bind(now)
            .bind(org_id)
            .bind(login_id)
            .bind(from_generation)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Record a renewal that did not rotate (the rotated-out token presented
    /// within its grace).
    pub async fn touch(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        login_id: &str,
        now: i64,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "UPDATE hub_user_logins SET last_refreshed_at = ? WHERE org_id = ? AND login_id = ?",
        );
        sqlx::query(&sql)
            .bind(now)
            .bind(org_id)
            .bind(login_id)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The logins that still authorize calls at `now` (not revoked, not past
    /// their refresh lifetime), oldest first: what a hub checks against the
    /// device keys it still holds.
    pub async fn list_active(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        now: i64,
    ) -> crate::Result<Vec<UserLogin>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {LOGIN_COLUMNS} FROM hub_user_logins \
                 WHERE org_id = ? AND revoked_at IS NULL \
                 AND (refresh_expires_at IS NULL OR refresh_expires_at > ?) \
                 ORDER BY created_at, login_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(now).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// The unrevoked logins granted through the device key `key_name`
    /// (whatever their refresh lifetime), oldest first.
    pub async fn unrevoked_for_key(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        key_name: &str,
    ) -> crate::Result<Vec<UserLogin>> {
        let sql = portable_conn(
            conn,
            &format!(
                "SELECT {LOGIN_COLUMNS} FROM hub_user_logins \
                 WHERE org_id = ? AND key_name = ? AND revoked_at IS NULL \
                 ORDER BY created_at, login_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(key_name).fetch_all(&mut *conn).await?;
        rows.iter().map(Self::map).collect()
    }

    /// Revoke the unrevoked device proxy tokens (`ahpx_`, `llm_proxy_tokens`)
    /// the login `login_id` issued (`specs/Hub-User-Login.md` decision Q2).
    /// `now_ms` is Unix **milliseconds**, the proxy tables' unit. Returns how
    /// many were revoked.
    pub async fn revoke_proxy_tokens(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        login_id: &str,
        now_ms: i64,
        reason: &str,
    ) -> crate::Result<u64> {
        let sql = portable_conn(
            conn,
            "UPDATE llm_proxy_tokens SET revoked_at = ?, revoked_reason = ? \
             WHERE org_id = ? AND login_id = ? AND revoked_at IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(now_ms)
            .bind(reason)
            .bind(org_id)
            .bind(login_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected())
    }

    /// Revoke the login `login_id` of `user_id`. Returns whether a login of
    /// that user was revoked by this call (an already revoked one is not).
    pub async fn revoke(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        user_id: &str,
        login_id: &str,
        now: i64,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "UPDATE hub_user_logins SET revoked_at = ? \
             WHERE org_id = ? AND user_id = ? AND login_id = ? AND revoked_at IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(now)
            .bind(org_id)
            .bind(user_id)
            .bind(login_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}

/// Which device key enrolled which executor on a hub
/// (`hub_executor_devices`, migration `20261121000300_hub_user_login_links`):
/// revoking the executor revokes the user logins granted to that device
/// (`specs/Hub-User-Login.md` HUL-AREQ4).
pub struct HubExecutorDevices;

impl HubExecutorDevices {
    /// Record that the device key `key_name` self-enrolled `executor_id` at
    /// `now` (Unix seconds). Recording it again only moves the time.
    pub async fn record(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        executor_id: &str,
        key_name: &str,
        now: i64,
    ) -> crate::Result<()> {
        let sql = portable_conn(
            conn,
            "INSERT INTO hub_executor_devices (org_id, executor_id, key_name, recorded_at) \
             VALUES (?, ?, ?, ?) \
             ON CONFLICT (org_id, executor_id, key_name) \
             DO UPDATE SET recorded_at = excluded.recorded_at",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(executor_id)
            .bind(key_name)
            .bind(now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The device keys that enrolled `executor_id`, by name.
    pub async fn key_names(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        executor_id: &str,
    ) -> crate::Result<Vec<String>> {
        let sql = portable_conn(
            conn,
            "SELECT key_name FROM hub_executor_devices \
             WHERE org_id = ? AND executor_id = ? ORDER BY key_name",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(executor_id).fetch_all(&mut *conn).await?;
        rows.iter().map(|row| row.try_get("key_name").map_err(Into::into)).collect()
    }
}
