// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `chat_org_installs` store — per-tenant install of a chat-platform
//! "org" (Slack workspace, Discord guild, Teams Azure AD tenant, Zulip
//! realm).
//!
//! The table was introduced empty in Telegram-Chat M7 Slice 1
//! (migration `20260604000001_add_chat_rooms.up.sql`) so the first
//! non-Telegram adapter could land without a schema bump.
//! Slack-Chat M1 is the first consumer; it inserts rows directly
//! (no OAuth flow yet — M2 wires real OAuth into the install path).
//!
//! ## Routing
//!
//! Inbound Slack webhooks land at
//! `POST /api/v1/chat/slack/webhook/{secret}`.  The `{secret}`
//! component is a per-install routing token stored in
//! `install_metadata.webhook_secret` (JSON).  M1 looks up the
//! matching install row via [`ChatOrgInstallStore::find_by_webhook_secret`].
//!
//! ## Crypto
//!
//! For M1 the `access_token_enc` column is opaque: the row carries the
//! bytes the adapter needs to authenticate outbound calls, the actual
//! envelope-encryption wrapping lands in M2.  This store treats the
//! field as a blob — callers decide whether to encrypt before insert.

use ah_local_db::Database;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::sync::Arc;

/// One row in the `chat_org_installs` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatOrgInstall {
    /// Auto-increment row id (assigned on insert).
    pub id: i64,
    /// Channel registry row id this install rolls up under.
    pub channel_id: String,
    /// Network identifier (`"slack"`, `"discord"`, ...).
    pub channel_type: String,
    /// Platform-side org id (Slack `team_id`, Discord guild id,
    /// Teams Azure AD tenant id, Zulip realm host).
    pub platform_org_id: String,
    /// Per-install base URL when the network exposes one
    /// (Zulip self-hosted, Teams national clouds).  `None` falls back
    /// to the adapter's compile-time default.
    pub platform_base_url: Option<String>,
    /// Envelope-encrypted (M2+) or opaque (M1) access-token bytes.
    pub access_token_enc: Vec<u8>,
    /// Tenant the install belongs to.
    pub tenant_id: String,
    /// AH user who initiated the install (audit).
    pub installed_by_ah_user_id: String,
    /// RFC3339 timestamp of install.
    pub installed_at: String,
    /// RFC3339 timestamp of revocation (or `None` while active).
    pub revoked_at: Option<String>,
    /// Free-form JSON metadata (signing secret, bot user id, scopes,
    /// webhook routing secret, etc.).  Stored as TEXT.
    pub install_metadata: Option<String>,
    /// Slack-Chat M4: Enterprise Grid org id (`E…`) when this install
    /// is org-wide.  `None` for single-workspace installs (the default
    /// pre-M4 shape).  The dispatcher resolves
    /// `(channel_type, enterprise_id)` BEFORE
    /// `(channel_type, platform_org_id)` so Grid events route to the
    /// org-level install even when they also carry a `team_id`.
    pub enterprise_id: Option<String>,
}

impl ChatOrgInstall {
    /// True when the install is currently routable (not revoked).
    pub fn is_active(&self) -> bool {
        self.revoked_at.is_none()
    }

    /// Parse the [`Self::install_metadata`] column as a JSON object.
    /// Returns `serde_json::Value::Null` when the column is `None`
    /// or non-JSON.
    pub fn metadata_json(&self) -> serde_json::Value {
        self.install_metadata
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(serde_json::Value::Null)
    }
}

/// Parameters used to create a new install row.
#[derive(Debug, Clone)]
pub struct CreateOrgInstallParams {
    /// Channels row id this install rolls up under.
    pub channel_id: String,
    /// Network identifier.
    pub channel_type: String,
    /// Platform-side org id.
    pub platform_org_id: String,
    /// Optional per-install base URL.
    pub platform_base_url: Option<String>,
    /// Access-token bytes (opaque for M1; encrypted in M2).
    pub access_token_enc: Vec<u8>,
    /// Tenant id.
    pub tenant_id: String,
    /// AH user id of the installer.
    pub installed_by_ah_user_id: String,
    /// Optional JSON metadata.
    pub install_metadata: Option<serde_json::Value>,
    /// Slack-Chat M4: Enterprise Grid org id (`E…`), `None` for
    /// single-workspace installs.  Defaults to `None` so existing
    /// call-sites compile without modification.
    pub enterprise_id: Option<String>,
}

/// Errors returned by [`ChatOrgInstallStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum ChatOrgInstallError {
    /// No row matches the lookup key.
    #[error("org install not found")]
    NotFound,
    /// Underlying DB error.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// CRUD store for `chat_org_installs`.
#[derive(Clone)]
pub struct ChatOrgInstallStore {
    db: Arc<Database>,
}

impl ChatOrgInstallStore {
    /// Construct a store backed by `db`.
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    /// Insert a new install row.  Returns the freshly-assigned row.
    pub async fn create(
        &self,
        params: CreateOrgInstallParams,
    ) -> Result<ChatOrgInstall, ChatOrgInstallError> {
        let now = Utc::now().to_rfc3339();
        let metadata_text = params.install_metadata.as_ref().map(|v| v.to_string());

        sqlx::query(
            r#"
            INSERT INTO chat_org_installs
                (channel_id, channel_type, platform_org_id, platform_base_url,
                 access_token_enc, tenant_id, installed_by_ah_user_id,
                 installed_at, revoked_at, install_metadata, enterprise_id)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)
            "#,
        )
        .bind(&params.channel_id)
        .bind(&params.channel_type)
        .bind(&params.platform_org_id)
        .bind(params.platform_base_url.as_deref())
        .bind(&params.access_token_enc)
        .bind(&params.tenant_id)
        .bind(&params.installed_by_ah_user_id)
        .bind(&now)
        .bind(metadata_text.as_deref())
        .bind(params.enterprise_id.as_deref())
        .execute(self.db.pool())
        .await?;

        self.get_active(
            &params.channel_type,
            &params.platform_org_id,
            &params.tenant_id,
        )
        .await?
        .ok_or(ChatOrgInstallError::NotFound)
    }

    /// Fetch the active install for the given key (or `None`).
    pub async fn get_active(
        &self,
        channel_type: &str,
        platform_org_id: &str,
        tenant_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let row = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND platform_org_id = ? AND tenant_id = ?
              AND revoked_at IS NULL
            "#,
        )
        .bind(channel_type)
        .bind(platform_org_id)
        .bind(tenant_id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(row_to_install))
    }

    /// Email-Channel M1: list every active install matching
    /// `channel_type` across all tenants.  Used by the email
    /// `MailboxPollLoop` to find the single install row to drive.
    /// M3's `OrgInstallSupervisor` consumes the same list to spawn
    /// one task per install.
    pub async fn list_active_by_channel_type(
        &self,
        channel_type: &str,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND revoked_at IS NULL
            ORDER BY installed_at DESC
            "#,
        )
        .bind(channel_type)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows.into_iter().map(row_to_install).collect())
    }

    /// List every active install for `tenant_id` matching `channel_type`.
    /// Used by M2's `invite-dm` handler to resolve the workspace token
    /// when a tenant admin wants to message a Slack user.
    pub async fn list_active_for_tenant(
        &self,
        channel_type: &str,
        tenant_id: &str,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND tenant_id = ? AND revoked_at IS NULL
            ORDER BY installed_at DESC
            "#,
        )
        .bind(channel_type)
        .bind(tenant_id)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows.into_iter().map(row_to_install).collect())
    }

    /// Slack-Chat M3: look up the most-recent active install for a
    /// given `(channel_type, platform_org_id)`.  Used by the slash-
    /// command endpoint (Slack POSTs `team_id` but no per-install
    /// secret) so the dispatcher resolves the right install row.
    pub async fn find_active_by_team(
        &self,
        channel_type: &str,
        platform_org_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let row = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND platform_org_id = ? AND revoked_at IS NULL
            ORDER BY installed_at DESC
            LIMIT 1
            "#,
        )
        .bind(channel_type)
        .bind(platform_org_id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(row_to_install))
    }

    /// Slack-Chat M4: look up the most-recent active install for a
    /// given `(channel_type, enterprise_id)`.  Used by the dispatcher
    /// to resolve Enterprise Grid events that carry both an
    /// `enterprise_id` AND a `team_id` — the org-level install wins
    /// over the per-workspace install.
    pub async fn find_active_by_enterprise_id(
        &self,
        channel_type: &str,
        enterprise_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let row = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND enterprise_id = ? AND revoked_at IS NULL
            ORDER BY installed_at DESC
            LIMIT 1
            "#,
        )
        .bind(channel_type)
        .bind(enterprise_id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(row_to_install))
    }

    /// Slack-Chat M4: Enterprise Grid-aware event resolution.
    ///
    /// Resolution precedence:
    /// 1. If `enterprise_id` is `Some` AND a row matches
    ///    `(channel_type, enterprise_id)` → return that row (org-level
    ///    install wins).
    /// 2. Else if `team_id` is `Some` AND a row matches
    ///    `(channel_type, platform_org_id = team_id)` → return that row
    ///    (single-workspace install).
    /// 3. Else `None`.
    ///
    /// This is the dispatcher's primary lookup once it has parsed the
    /// inbound envelope's `enterprise_id` + `team_id` fields.
    pub async fn find_by_event(
        &self,
        channel_type: &str,
        enterprise_id: Option<&str>,
        team_id: Option<&str>,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        if let Some(ent) = enterprise_id.filter(|s| !s.is_empty()) {
            if let Some(install) = self.find_active_by_enterprise_id(channel_type, ent).await? {
                return Ok(Some(install));
            }
        }
        if let Some(team) = team_id.filter(|s| !s.is_empty()) {
            return self.find_active_by_team(channel_type, team).await;
        }
        Ok(None)
    }

    /// GitHub-Channel M2: replace the `install_metadata` JSON column for
    /// a single install row by primary key.  Used by webhook handlers
    /// that need to refresh metadata cached in JSON (e.g. the
    /// `installation_repositories.added` event updating the cached
    /// repo allowlist).  Idempotent — overwrites whatever was there.
    pub async fn update_install_metadata(
        &self,
        id: i64,
        metadata: &serde_json::Value,
    ) -> Result<(), ChatOrgInstallError> {
        let metadata_text = metadata.to_string();
        sqlx::query(
            r#"
            UPDATE chat_org_installs
            SET install_metadata = ?
            WHERE id = ?
            "#,
        )
        .bind(&metadata_text)
        .bind(id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// Email-Channel M3: update `install_metadata.last_error` to the
    /// supplied string (or clear it when `error` is `None`).  Mirrors
    /// the GitHub-Channel `chat_org_installs.last_error` invariant the
    /// supervisor enforces when an install's poll loop fails N times
    /// in a row.
    pub async fn update_last_error(
        &self,
        id: i64,
        error: Option<String>,
    ) -> Result<(), ChatOrgInstallError> {
        let install = self.get_by_id(id).await?.ok_or(ChatOrgInstallError::NotFound)?;
        let metadata = install.metadata_json();
        let mut map = match metadata {
            serde_json::Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        match error {
            Some(s) => {
                map.insert("last_error".to_string(), serde_json::Value::String(s));
            }
            None => {
                map.remove("last_error");
            }
        }
        let updated = serde_json::Value::Object(map);
        self.update_install_metadata(id, &updated).await
    }

    /// Matrix-Channel M3: update an install's `platform_base_url`
    /// and/or `access_token_enc` in place.  Used by the operator
    /// when a tenant's homeserver migrates (new URL) or the bot's
    /// access token rotates (re-login).  Either field can be
    /// passed as `None` to leave the existing value untouched.
    pub async fn update_endpoint(
        &self,
        id: i64,
        platform_base_url: Option<&str>,
        access_token_enc: Option<&[u8]>,
    ) -> Result<(), ChatOrgInstallError> {
        // sqlx doesn't natively support conditional COALESCE in `?`
        // bindings on every driver — do a small read-then-write so
        // the SQL stays portable across SQLite + Postgres.
        let install = self.get_by_id(id).await?.ok_or(ChatOrgInstallError::NotFound)?;
        let new_url = platform_base_url
            .map(str::to_string)
            .or(install.platform_base_url);
        let new_token: Vec<u8> = access_token_enc
            .map(|s| s.to_vec())
            .unwrap_or(install.access_token_enc);
        sqlx::query(
            r#"
            UPDATE chat_org_installs
            SET platform_base_url = ?,
                access_token_enc = ?
            WHERE id = ?
            "#,
        )
        .bind(new_url)
        .bind(new_token)
        .bind(id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// GitHub-Channel M3: mark an install as revoked.  Idempotent —
    /// no-op when the row is already revoked or missing.  Used by the
    /// `installation.deleted` webhook handler.
    pub async fn revoke(&self, id: i64) -> Result<(), ChatOrgInstallError> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            r#"
            UPDATE chat_org_installs
            SET revoked_at = ?
            WHERE id = ?
              AND revoked_at IS NULL
            "#,
        )
        .bind(&now)
        .bind(id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// GitHub-Channel M2: look up an install by primary key.  Used by
    /// the `installation_repositories` webhook handler to refresh the
    /// cached repo allowlist on an existing row.
    pub async fn get_by_id(&self, id: i64) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let row = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE id = ?
            "#,
        )
        .bind(id)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(row.map(row_to_install))
    }

    /// GitHub-Channel M2: scan active installs for `(channel_type,
    /// platform_org_id)` and return the first match whose
    /// `install_metadata.installation_id` equals `installation_id`.
    /// Used by the `installation_repositories` webhook handler to find
    /// the install row that matches the inbound event's `installation.id`.
    pub async fn find_by_installation_id(
        &self,
        channel_type: &str,
        installation_id: u64,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND revoked_at IS NULL
            "#,
        )
        .bind(channel_type)
        .fetch_all(self.db.pool())
        .await?;

        for row in rows {
            let install = row_to_install(row);
            if install
                .metadata_json()
                .get("installation_id")
                .and_then(|v| v.as_u64())
                .map(|id| id == installation_id)
                .unwrap_or(false)
            {
                return Ok(Some(install));
            }
        }
        Ok(None)
    }

    /// GitLab-Channel M3: record the outcome of a webhook delivery
    /// attempt against `install_id`.  On success, resets the
    /// `consecutive_failures` counter to 0 and clears the in-flight
    /// degraded / permanent-disable warnings.  On failure, increments
    /// the counter and stamps `last_failure_at`; the caller is
    /// responsible for raising the alert on the `chat_org_installs.
    /// last_error` field (the dispatcher knows the install id and can
    /// surface a human-readable message).
    ///
    /// Counters and timestamps live in the JSON `install_metadata`
    /// blob so the schema does not need a migration; M4 (when the
    /// auto-disable rescue endpoint surfaces in the WebUI) can
    /// promote them to dedicated columns.
    pub async fn record_webhook_delivery_result(
        &self,
        install_id: i64,
        success: bool,
    ) -> Result<WebhookHealth, ChatOrgInstallError> {
        let install = self.get_by_id(install_id).await?.ok_or(ChatOrgInstallError::NotFound)?;
        let metadata = install.metadata_json();
        let mut map = match metadata {
            serde_json::Value::Object(m) => m,
            _ => serde_json::Map::new(),
        };
        let now = Utc::now().to_rfc3339();
        if success {
            map.insert(
                "consecutive_failures".to_string(),
                serde_json::Value::Number(0u64.into()),
            );
            map.remove("last_failure_at");
            map.remove("degraded_at");
            map.remove("permanent_disable_warning_at");
            map.remove("last_error");
        } else {
            let prev = map.get("consecutive_failures").and_then(|v| v.as_u64()).unwrap_or(0);
            let next = prev.saturating_add(1);
            map.insert(
                "consecutive_failures".to_string(),
                serde_json::Value::Number(next.into()),
            );
            map.insert(
                "last_failure_at".to_string(),
                serde_json::Value::String(now.clone()),
            );
            if next >= 30 {
                map.insert(
                    "last_error".to_string(),
                    serde_json::Value::String("webhook permanent_disable_soon".to_string()),
                );
                if !map.contains_key("permanent_disable_warning_at") {
                    map.insert(
                        "permanent_disable_warning_at".to_string(),
                        serde_json::Value::String(now.clone()),
                    );
                }
            } else if next >= 3 {
                map.insert(
                    "last_error".to_string(),
                    serde_json::Value::String("webhook degraded".to_string()),
                );
                if !map.contains_key("degraded_at") {
                    map.insert(
                        "degraded_at".to_string(),
                        serde_json::Value::String(now.clone()),
                    );
                }
            }
        }
        let updated = serde_json::Value::Object(map);
        self.update_install_metadata(install_id, &updated).await?;
        Ok(parse_webhook_health(&updated))
    }

    /// GitLab-Channel M3: return the in-memory snapshot of the
    /// webhook-health fields stored on the install row's metadata.
    pub async fn get_webhook_health(
        &self,
        install_id: i64,
    ) -> Result<WebhookHealth, ChatOrgInstallError> {
        let install = self.get_by_id(install_id).await?.ok_or(ChatOrgInstallError::NotFound)?;
        Ok(parse_webhook_health(&install.metadata_json()))
    }

    /// Look up an install by its per-install routing secret carried in
    /// `install_metadata.webhook_secret`.  Scans the table and parses
    /// each row's metadata.  Suitable for M1 — the row count is small
    /// and lookups are infrequent (one per inbound webhook).  M3 can
    /// promote `webhook_secret` to a dedicated column with an index
    /// if needed.
    pub async fn find_by_webhook_secret(
        &self,
        channel_type: &str,
        secret: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = sqlx::query(
            r#"
            SELECT id, channel_id, channel_type, platform_org_id, platform_base_url,
                   access_token_enc, tenant_id, installed_by_ah_user_id,
                   installed_at, revoked_at, install_metadata, enterprise_id
            FROM chat_org_installs
            WHERE channel_type = ? AND revoked_at IS NULL
            "#,
        )
        .bind(channel_type)
        .fetch_all(self.db.pool())
        .await?;

        for row in rows {
            let install = row_to_install(row);
            let metadata = install.metadata_json();
            if metadata
                .get("webhook_secret")
                .and_then(|v| v.as_str())
                .map(|s| s == secret)
                .unwrap_or(false)
            {
                return Ok(Some(install));
            }
        }
        Ok(None)
    }
}

/// GitLab-Channel M3: webhook-delivery health snapshot computed from
/// the JSON metadata fields written by
/// [`ChatOrgInstallStore::record_webhook_delivery_result`].  Surfaced
/// by the WebUI / management endpoints so the operator can spot
/// degraded installs ahead of GitLab's own auto-disable (4 / 40
/// consecutive failures).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookHealth {
    /// Number of consecutive failed deliveries.  Reset to 0 on the
    /// first success.
    pub consecutive_failures: u64,
    /// RFC3339 timestamp of the most-recent failure, or `None` if
    /// the install has never seen a failure.
    pub last_failure_at: Option<String>,
    /// RFC3339 timestamp the install crossed the 3-failure
    /// "degraded" threshold, or `None` if not currently degraded.
    pub degraded_at: Option<String>,
    /// RFC3339 timestamp the install crossed the 30-failure
    /// "permanent-disable warning" threshold.  At 40 consecutive
    /// failures GitLab will permanently disable the webhook; the
    /// operator MUST re-run the rescue endpoint before then.
    pub permanent_disable_warning_at: Option<String>,
}

fn parse_webhook_health(metadata: &serde_json::Value) -> WebhookHealth {
    WebhookHealth {
        consecutive_failures: metadata
            .get("consecutive_failures")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        last_failure_at: metadata.get("last_failure_at").and_then(|v| v.as_str()).map(String::from),
        degraded_at: metadata.get("degraded_at").and_then(|v| v.as_str()).map(String::from),
        permanent_disable_warning_at: metadata
            .get("permanent_disable_warning_at")
            .and_then(|v| v.as_str())
            .map(String::from),
    }
}

fn row_to_install(row: sqlx::any::AnyRow) -> ChatOrgInstall {
    ChatOrgInstall {
        id: row.try_get::<i64, _>("id").unwrap_or(0),
        channel_id: row.try_get("channel_id").unwrap_or_default(),
        channel_type: row.try_get("channel_type").unwrap_or_default(),
        platform_org_id: row.try_get("platform_org_id").unwrap_or_default(),
        platform_base_url: row.try_get("platform_base_url").ok(),
        access_token_enc: row.try_get::<Vec<u8>, _>("access_token_enc").unwrap_or_default(),
        tenant_id: row.try_get("tenant_id").unwrap_or_default(),
        installed_by_ah_user_id: row.try_get("installed_by_ah_user_id").unwrap_or_default(),
        installed_at: row.try_get("installed_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
        install_metadata: row.try_get("install_metadata").ok(),
        enterprise_id: row.try_get("enterprise_id").ok(),
    }
}
