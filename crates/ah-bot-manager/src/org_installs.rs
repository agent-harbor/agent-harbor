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
//! GitHub deliveries all arrive on the App's single webhook URL and resolve
//! by the App-signed payload's `installation.id`
//! ([`ChatOrgInstallStore::find_for_github_delivery`]); GitLab hooks are
//! registered per install at `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`
//! and resolve by both ([`ChatOrgInstallStore::find_for_gitlab_webhook`]).
//!
//! ## Crypto
//!
//! For M1 the `access_token_enc` column is opaque: the row carries the
//! bytes the adapter needs to authenticate outbound calls, the actual
//! envelope-encryption wrapping lands in M2.  This store treats the
//! field as a blob — callers decide whether to encrypt before insert.

use ah_local_db::{Database, dialect::portable_conn};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyConnection, Row};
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
    pub org_id: String,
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
    pub org_id: String,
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
    /// The signed tenant transaction could not be established.
    #[error(transparent)]
    LocalDb(#[from] ah_local_db::Error),
    /// A lookup that names no organization was attempted through the
    /// request-scoped (real-hosted) store.  See
    /// [`ChatOrgInstallStore::for_database`].
    #[error("{0}")]
    Scope(String),
}

/// The columns every install read selects, in [`row_to_install`]'s order.
const INSTALL_COLUMNS: &str = "id, channel_id, channel_type, platform_org_id, platform_base_url, \
     access_token_enc, org_id, installed_by_ah_user_id, \
     installed_at, revoked_at, install_metadata, enterprise_id";

/// CRUD store for `chat_org_installs`.
///
/// Every statement is written with `?` placeholders and rewritten for the
/// connection's dialect ([`portable_conn`]), so the store runs on SQLite and on
/// PostgreSQL.
///
/// Two scopes, as for the channel and room-binding stores of this crate:
///
/// * [`Self::new`] (single-database deployments) runs every operation on the
///   pool.
/// * [`Self::for_database`] (the real-hosted request store) runs every
///   operation that names an organization — [`Self::create`],
///   [`Self::get_active`], [`Self::list_active_for_tenant`] and the `*_in_org`
///   operations — in that organization's signed tenant transaction
///   ([`Database::begin_tenant_tx`]), under which the relation's forced row
///   security (`specs/Hosted-Tenant-Isolation.md`, class R) admits that
///   organization's rows only. A GitHub or GitLab webhook delivery finds its
///   install through a capability-keyed SECURITY DEFINER resolver
///   ([`Self::find_for_github_delivery`], [`Self::find_for_gitlab_webhook`]),
///   as `specs/Hosted-Tenant-Isolation.md` ("Design rules for hosted data
///   access" rule 4) requires of a cross-org read. Every other operation that
///   names no organization is refused ([`ChatOrgInstallError::Scope`]): a
///   lookup by a routing secret alone, by forge installation id outside a
///   verified delivery, or by Slack team, the cross-tenant listings of the
///   poll supervisors, and the id-keyed reads and writes. No signed context
///   could bound them, and they have no such resolver.
#[derive(Clone)]
pub struct ChatOrgInstallStore {
    db: Arc<Database>,
    request_scoped: bool,
}

impl ChatOrgInstallStore {
    /// Construct a store backed by `db` that runs every operation on its
    /// pool (single-database deployments).
    pub fn new(db: Arc<Database>) -> Self {
        Self {
            db,
            request_scoped: false,
        }
    }

    /// Construct the real-hosted request store: every operation that names an
    /// organization runs in its signed tenant transaction, and every other
    /// operation is refused.
    pub fn for_database(db: Arc<Database>) -> Self {
        Self {
            db,
            request_scoped: true,
        }
    }

    /// Whether this is the real-hosted request store ([`Self::for_database`]),
    /// on whose plane only the stores of this relation are hosted: the chat
    /// conversation stores the webhook handlers use after resolving an install
    /// (`chat_webhook_deliveries`, `chat_project_bindings`) exist only on
    /// single-database deployments.
    pub fn is_request_scoped(&self) -> bool {
        self.request_scoped
    }

    /// Open the transaction of an operation on `org_id`'s installs.
    async fn begin_in_org(
        &self,
        org_id: &str,
    ) -> Result<sqlx::Transaction<'_, Any>, ChatOrgInstallError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(org_id).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    /// Open the transaction of an operation that names no organization;
    /// refused on the request-scoped store.
    async fn begin_unscoped(
        &self,
        operation: &str,
    ) -> Result<sqlx::Transaction<'_, Any>, ChatOrgInstallError> {
        if self.request_scoped {
            return Err(ChatOrgInstallError::Scope(format!(
                "chat_org_installs.{operation}: a lookup that names no organization is \
                 refused on the request-scoped store"
            )));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Insert a new install row.  Returns the freshly-assigned row.
    ///
    /// Runs in `params.org_id`'s transaction: the insert and the read-back of
    /// the active row it created commit together.
    pub async fn create(
        &self,
        params: CreateOrgInstallParams,
    ) -> Result<ChatOrgInstall, ChatOrgInstallError> {
        let now = Utc::now().to_rfc3339();
        let metadata_text = params.install_metadata.as_ref().map(|v| v.to_string());

        let mut tx = self.begin_in_org(&params.org_id).await?;
        let insert = portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO chat_org_installs
                (channel_id, channel_type, platform_org_id, platform_base_url,
                 access_token_enc, org_id, installed_by_ah_user_id,
                 installed_at, revoked_at, install_metadata, enterprise_id)
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?)
            "#,
        );
        sqlx::query(&insert)
            .bind(&params.channel_id)
            .bind(&params.channel_type)
            .bind(&params.platform_org_id)
            .bind(params.platform_base_url.as_deref())
            .bind(&params.access_token_enc)
            .bind(&params.org_id)
            .bind(&params.installed_by_ah_user_id)
            .bind(&now)
            .bind(metadata_text.as_deref())
            .bind(params.enterprise_id.as_deref())
            .execute(tx.as_mut())
            .await?;
        let created = fetch_active_in(
            tx.as_mut(),
            &params.channel_type,
            &params.platform_org_id,
            &params.org_id,
        )
        .await?
        .ok_or(ChatOrgInstallError::NotFound)?;
        tx.commit().await?;
        Ok(created)
    }

    /// Fetch the active install for the given key (or `None`).
    pub async fn get_active(
        &self,
        channel_type: &str,
        platform_org_id: &str,
        org_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_in_org(org_id).await?;
        let install = fetch_active_in(tx.as_mut(), channel_type, platform_org_id, org_id).await?;
        tx.commit().await?;
        Ok(install)
    }

    /// Email-Channel M1: list every active install matching
    /// `channel_type` across all tenants.  Used by the email
    /// `MailboxPollLoop` to find the single install row to drive.
    /// M3's `OrgInstallSupervisor` consumes the same list to spawn
    /// one task per install.  Refused on the request-scoped store.
    pub async fn list_active_by_channel_type(
        &self,
        channel_type: &str,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("list_active_by_channel_type").await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
                 WHERE channel_type = ? AND revoked_at IS NULL \
                 ORDER BY installed_at DESC"
            ),
        );
        let rows = sqlx::query(&sql).bind(channel_type).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(rows.into_iter().map(row_to_install).collect())
    }

    /// List every active install for `org_id` matching `channel_type`.
    /// Used by M2's `invite-dm` handler to resolve the workspace token
    /// when a tenant admin wants to message a Slack user.
    pub async fn list_active_for_tenant(
        &self,
        channel_type: &str,
        org_id: &str,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_in_org(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
                 WHERE channel_type = ? AND org_id = ? AND revoked_at IS NULL \
                 ORDER BY installed_at DESC"
            ),
        );
        let rows = sqlx::query(&sql).bind(channel_type).bind(org_id).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(rows.into_iter().map(row_to_install).collect())
    }

    /// Slack-Chat M3: look up the most-recent active install for a
    /// given `(channel_type, platform_org_id)`.  Used by the slash-
    /// command endpoint (Slack POSTs `team_id` but no per-install
    /// secret) so the dispatcher resolves the right install row.
    /// Refused on the request-scoped store.
    pub async fn find_active_by_team(
        &self,
        channel_type: &str,
        platform_org_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("find_active_by_team").await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
                 WHERE channel_type = ? AND platform_org_id = ? AND revoked_at IS NULL \
                 ORDER BY installed_at DESC \
                 LIMIT 1"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(channel_type)
            .bind(platform_org_id)
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(row.map(row_to_install))
    }

    /// Slack-Chat M4: look up the most-recent active install for a
    /// given `(channel_type, enterprise_id)`.  Used by the dispatcher
    /// to resolve Enterprise Grid events that carry both an
    /// `enterprise_id` AND a `team_id` — the org-level install wins
    /// over the per-workspace install.  Refused on the request-scoped
    /// store.
    pub async fn find_active_by_enterprise_id(
        &self,
        channel_type: &str,
        enterprise_id: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("find_active_by_enterprise_id").await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
                 WHERE channel_type = ? AND enterprise_id = ? AND revoked_at IS NULL \
                 ORDER BY installed_at DESC \
                 LIMIT 1"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(channel_type)
            .bind(enterprise_id)
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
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
    /// inbound envelope's `enterprise_id` + `team_id` fields.  Refused on
    /// the request-scoped store.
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
    /// Refused on the request-scoped store; a caller that knows the
    /// install's organization uses [`Self::update_install_metadata_in_org`].
    pub async fn update_install_metadata(
        &self,
        id: i64,
        metadata: &serde_json::Value,
    ) -> Result<(), ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("update_install_metadata").await?;
        store_metadata_in(tx.as_mut(), None, id, metadata).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Replace the `install_metadata` JSON column of `org_id`'s install
    /// `id`, in that organization's transaction.  An install of another
    /// organization, or no install, is [`ChatOrgInstallError::NotFound`].
    pub async fn update_install_metadata_in_org(
        &self,
        org_id: &str,
        id: i64,
        metadata: &serde_json::Value,
    ) -> Result<(), ChatOrgInstallError> {
        let mut tx = self.begin_in_org(org_id).await?;
        let updated = store_metadata_in(tx.as_mut(), Some(org_id), id, metadata).await?;
        if updated == 0 {
            return Err(ChatOrgInstallError::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Email-Channel M3: update `install_metadata.last_error` to the
    /// supplied string (or clear it when `error` is `None`).  Mirrors
    /// the GitHub-Channel `chat_org_installs.last_error` invariant the
    /// supervisor enforces when an install's poll loop fails N times
    /// in a row.  Refused on the request-scoped store.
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
    /// Refused on the request-scoped store.
    pub async fn update_endpoint(
        &self,
        id: i64,
        platform_base_url: Option<&str>,
        access_token_enc: Option<&[u8]>,
    ) -> Result<(), ChatOrgInstallError> {
        // sqlx doesn't natively support conditional COALESCE in `?`
        // bindings on every driver — do a small read-then-write so
        // the SQL stays portable across SQLite + Postgres.
        let mut tx = self.begin_unscoped("update_endpoint").await?;
        let install = fetch_by_id_in(tx.as_mut(), None, id)
            .await?
            .ok_or(ChatOrgInstallError::NotFound)?;
        let new_url = platform_base_url.map(str::to_string).or(install.platform_base_url);
        let new_token: Vec<u8> =
            access_token_enc.map(|s| s.to_vec()).unwrap_or(install.access_token_enc);
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE chat_org_installs
            SET platform_base_url = ?,
                access_token_enc = ?
            WHERE id = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(new_url)
            .bind(new_token)
            .bind(id)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// GitHub-Channel M3: mark an install as revoked.  Idempotent —
    /// no-op when the row is already revoked or missing.  Used by the
    /// `installation.deleted` webhook handler.  Refused on the
    /// request-scoped store; a caller that knows the install's
    /// organization uses [`Self::revoke_in_org`].
    pub async fn revoke(&self, id: i64) -> Result<(), ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("revoke").await?;
        revoke_in(tx.as_mut(), None, id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Mark `org_id`'s install `id` as revoked, in that organization's
    /// transaction.  Idempotent like [`Self::revoke`]: an install that is
    /// already revoked, missing or another organization's is left as it is.
    pub async fn revoke_in_org(&self, org_id: &str, id: i64) -> Result<(), ChatOrgInstallError> {
        let mut tx = self.begin_in_org(org_id).await?;
        revoke_in(tx.as_mut(), Some(org_id), id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// GitHub-Channel M2: look up an install by primary key.  Used by
    /// the `installation_repositories` webhook handler to refresh the
    /// cached repo allowlist on an existing row.  Refused on the
    /// request-scoped store; a caller that knows the organization uses
    /// [`Self::get_in_org`].
    pub async fn get_by_id(&self, id: i64) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_unscoped("get_by_id").await?;
        let install = fetch_by_id_in(tx.as_mut(), None, id).await?;
        tx.commit().await?;
        Ok(install)
    }

    /// Look up `org_id`'s install `id` (active or revoked), in that
    /// organization's transaction.  Another organization's install is
    /// `None`, exactly as a missing one.
    pub async fn get_in_org(
        &self,
        org_id: &str,
        id: i64,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_in_org(org_id).await?;
        let install = fetch_by_id_in(tx.as_mut(), Some(org_id), id).await?;
        tx.commit().await?;
        Ok(install)
    }

    /// GitHub-Channel M2: scan active installs for `(channel_type,
    /// platform_org_id)` and return the first match whose
    /// `install_metadata.installation_id` equals `installation_id`.
    /// Used by the `installation_repositories` webhook handler to find
    /// the install row that matches the inbound event's `installation.id`.
    /// Refused on the request-scoped store.
    pub async fn find_by_installation_id(
        &self,
        channel_type: &str,
        installation_id: u64,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = self.active_rows_of_type("find_by_installation_id", channel_type).await?;
        Ok(rows.into_iter().find(|install| {
            install
                .metadata_json()
                .get("installation_id")
                .and_then(|v| v.as_u64())
                .map(|id| id == installation_id)
                .unwrap_or(false)
        }))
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
    /// promote them to dedicated columns.  Refused on the
    /// request-scoped store.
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
    /// Refused on the request-scoped store.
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
    ///
    /// Refused on the request-scoped store: the secret names no
    /// organization, so the scan would read every organization's installs,
    /// and the hosted class rules admit no lookup by a token alone.
    pub async fn find_by_webhook_secret(
        &self,
        channel_type: &str,
        secret: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        let rows = self.active_rows_of_type("find_by_webhook_secret", channel_type).await?;
        Ok(rows.into_iter().find(|install| {
            install
                .metadata_json()
                .get("webhook_secret")
                .and_then(|v| v.as_str())
                .map(|s| s == secret)
                .unwrap_or(false)
        }))
    }

    /// Resolve the installs a GitHub webhook delivery belongs to, by the forge
    /// installation id of its payload (`installation.id`).
    ///
    /// The caller must have verified the delivery's App-level
    /// `X-Hub-Signature-256` before it reads that id: the App signature is what
    /// proves the id is GitHub's (operator decision 2026-11-18;
    /// `specs/External-Conversation-Routing.md`, "Webhook receivers"). Every
    /// active GitHub install carrying the id is returned, in install id order:
    /// when several organizations' installs link the same forge installation,
    /// the caller processes the delivery once per install, each in its own
    /// organization's scope, and the rows each organization holds decide what
    /// changes (operator decision 2026-11-18, "apply in each, rows decide").
    /// An empty list means no install carries the id.
    ///
    /// On the request-scoped (real-hosted) store the lookup goes through the
    /// SECURITY DEFINER resolver
    /// [`ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION`], which returns
    /// only each install's id and organization; each install itself is then
    /// read in its organization's signed transaction
    /// (`specs/Hosted-Tenant-Isolation.md`, "Design rules for hosted data
    /// access" rule 4). The single-database store scans the active GitHub
    /// installs with the same rule.
    pub async fn find_for_github_delivery(
        &self,
        installation_id: u64,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        const GITHUB: &str = "github";
        if self.request_scoped {
            // GitHub installation ids are positive 64-bit integers; one that
            // does not fit PostgreSQL's `bigint` names no stored install.
            let Ok(installation_id) = i64::try_from(installation_id) else {
                return Ok(Vec::new());
            };
            let sql = format!(
                "SELECT install_id, org_id FROM {}($1)",
                ah_local_db::HOSTED_GITHUB_INSTALL_RESOLVER_FUNCTION
            );
            let resolved =
                sqlx::query(&sql).bind(installation_id).fetch_all(self.db.pool()).await?;
            let mut installs = Vec::with_capacity(resolved.len());
            for row in resolved {
                let install_id: i64 = row.try_get("install_id")?;
                let org_id: String = row.try_get("org_id")?;
                // Read in the install's own organization's signed
                // transaction; re-check what the definer matched.
                if let Some(install) = self.get_in_org(&org_id, install_id).await? {
                    if install.is_active() && install.channel_type == GITHUB {
                        installs.push(install);
                    }
                }
            }
            return Ok(installs);
        }
        let mut installs: Vec<ChatOrgInstall> = self
            .active_rows_of_type("find_for_github_delivery", GITHUB)
            .await?
            .into_iter()
            .filter(|install| {
                install.metadata_json().get("installation_id").and_then(|v| v.as_u64())
                    == Some(installation_id)
            })
            .collect();
        installs.sort_by_key(|install| install.id);
        Ok(installs)
    }

    /// Resolve the install a GitLab webhook delivery belongs to, by the
    /// install id and routing secret of its hook URL
    /// (`POST /api/v1/chat/gitlab/webhook/{install_id}/{secret}`, the URL the
    /// server registers for each install; operator decision 2026-11-17,
    /// option (a)). Both must match an active GitLab install: an id alone, a
    /// secret alone or an empty secret resolves nothing. The secret is
    /// compared in constant time.
    ///
    /// On the request-scoped (real-hosted) store the pair is resolved through
    /// the SECURITY DEFINER resolver
    /// [`ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION`] (the
    /// `share_grant_for_session_token(p_session_id, p_token)` precedent), and
    /// the install is then read in its organization's signed transaction.
    pub async fn find_for_gitlab_webhook(
        &self,
        install_id: i64,
        secret: &str,
    ) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
        const GITLAB: &str = "gitlab";
        if secret.is_empty() {
            return Ok(None);
        }
        let install = if self.request_scoped {
            let sql = format!(
                "SELECT install_id, org_id FROM {}($1, $2)",
                ah_local_db::HOSTED_GITLAB_INSTALL_RESOLVER_FUNCTION
            );
            let resolved = sqlx::query(&sql)
                .bind(install_id)
                .bind(secret)
                .fetch_optional(self.db.pool())
                .await?;
            let Some(row) = resolved else {
                return Ok(None);
            };
            let resolved_id: i64 = row.try_get("install_id")?;
            let org_id: String = row.try_get("org_id")?;
            self.get_in_org(&org_id, resolved_id).await?
        } else {
            self.get_by_id(install_id).await?
        };
        Ok(install.filter(|install| {
            install.is_active()
                && install.channel_type == GITLAB
                && install
                    .metadata_json()
                    .get("webhook_secret")
                    .and_then(|v| v.as_str())
                    .is_some_and(|stored| constant_time_eq(stored.as_bytes(), secret.as_bytes()))
        }))
    }

    /// Every active install of `channel_type`, across organizations, in
    /// table order; refused on the request-scoped store.
    async fn active_rows_of_type(
        &self,
        operation: &str,
        channel_type: &str,
    ) -> Result<Vec<ChatOrgInstall>, ChatOrgInstallError> {
        let mut tx = self.begin_unscoped(operation).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
                 WHERE channel_type = ? AND revoked_at IS NULL"
            ),
        );
        let rows = sqlx::query(&sql).bind(channel_type).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        Ok(rows.into_iter().map(row_to_install).collect())
    }
}

/// Compare two byte strings in time independent of where they first differ
/// (their lengths are not secret: a routing secret has a fixed length).
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// The active install of `(channel_type, platform_org_id, org_id)` on `conn`.
async fn fetch_active_in(
    conn: &mut AnyConnection,
    channel_type: &str,
    platform_org_id: &str,
    org_id: &str,
) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
    let sql = portable_conn(
        conn,
        &format!(
            "SELECT {INSTALL_COLUMNS} FROM chat_org_installs \
             WHERE channel_type = ? AND platform_org_id = ? AND org_id = ? \
               AND revoked_at IS NULL"
        ),
    );
    let row = sqlx::query(&sql)
        .bind(channel_type)
        .bind(platform_org_id)
        .bind(org_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row.map(row_to_install))
}

/// Install `id` on `conn`, restricted to `org_id`'s when one is named.
async fn fetch_by_id_in(
    conn: &mut AnyConnection,
    org_id: Option<&str>,
    id: i64,
) -> Result<Option<ChatOrgInstall>, ChatOrgInstallError> {
    let template = match org_id {
        Some(_) => {
            format!("SELECT {INSTALL_COLUMNS} FROM chat_org_installs WHERE id = ? AND org_id = ?")
        }
        None => format!("SELECT {INSTALL_COLUMNS} FROM chat_org_installs WHERE id = ?"),
    };
    let sql = portable_conn(conn, &template);
    let mut query = sqlx::query(&sql).bind(id);
    if let Some(org_id) = org_id {
        query = query.bind(org_id);
    }
    let row = query.fetch_optional(&mut *conn).await?;
    Ok(row.map(row_to_install))
}

/// Overwrite install `id`'s metadata on `conn` (restricted to `org_id`'s
/// when one is named); returns the number of rows updated.
async fn store_metadata_in(
    conn: &mut AnyConnection,
    org_id: Option<&str>,
    id: i64,
    metadata: &serde_json::Value,
) -> Result<u64, ChatOrgInstallError> {
    let template = match org_id {
        Some(_) => "UPDATE chat_org_installs SET install_metadata = ? WHERE id = ? AND org_id = ?",
        None => "UPDATE chat_org_installs SET install_metadata = ? WHERE id = ?",
    };
    let sql = portable_conn(conn, template);
    let mut query = sqlx::query(&sql).bind(metadata.to_string()).bind(id);
    if let Some(org_id) = org_id {
        query = query.bind(org_id);
    }
    Ok(query.execute(&mut *conn).await?.rows_affected())
}

/// Revoke install `id` on `conn` (restricted to `org_id`'s when one is
/// named) unless it is already revoked.
async fn revoke_in(
    conn: &mut AnyConnection,
    org_id: Option<&str>,
    id: i64,
) -> Result<(), ChatOrgInstallError> {
    let template = match org_id {
        Some(_) => {
            "UPDATE chat_org_installs SET revoked_at = ? \
             WHERE id = ? AND org_id = ? AND revoked_at IS NULL"
        }
        None => "UPDATE chat_org_installs SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL",
    };
    let sql = portable_conn(conn, template);
    let mut query = sqlx::query(&sql).bind(Utc::now().to_rfc3339()).bind(id);
    if let Some(org_id) = org_id {
        query = query.bind(org_id);
    }
    query.execute(&mut *conn).await?;
    Ok(())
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
        org_id: row.try_get("org_id").unwrap_or_default(),
        installed_by_ah_user_id: row.try_get("installed_by_ah_user_id").unwrap_or_default(),
        installed_at: row.try_get("installed_at").unwrap_or_default(),
        revoked_at: row.try_get("revoked_at").ok(),
        install_metadata: row.try_get("install_metadata").ok(),
        enterprise_id: row.try_get("enterprise_id").ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
    const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

    /// A fresh in-memory SQLite database (no tenant transaction context, as a
    /// single-database deployment opens it) with one channel per organization.
    async fn fresh_db() -> Arc<Database> {
        let db = Arc::new(Database::open_in_memory().await.expect("open db"));
        for org in [ORG_A, ORG_B] {
            sqlx::query(
                "INSERT INTO channels (id, org_id, channel_type, created_at, updated_at) \
                 VALUES (?, ?, 'github', 'now', 'now')",
            )
            .bind(format!("chan-{org}"))
            .bind(org)
            .execute(db.pool())
            .await
            .expect("seed channel");
        }
        db
    }

    fn params(org: &str, secret: &str) -> CreateOrgInstallParams {
        CreateOrgInstallParams {
            channel_id: format!("chan-{org}"),
            channel_type: "github".to_string(),
            platform_org_id: "acme".to_string(),
            platform_base_url: None,
            access_token_enc: vec![1, 2, 3],
            org_id: org.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({ "webhook_secret": secret })),
            enterprise_id: None,
        }
    }

    /// The organization-scoped operations act on their organization's
    /// install only: another organization's id reads as missing, updates
    /// nothing and revokes nothing, on either store scope.
    #[tokio::test(flavor = "multi_thread")]
    async fn org_scoped_operations_never_reach_another_organizations_install() {
        for store in [
            ChatOrgInstallStore::new(fresh_db().await),
            ChatOrgInstallStore::for_database(fresh_db().await),
        ] {
            let a = store.create(params(ORG_A, "route-a")).await.expect("create A");
            let b = store.create(params(ORG_B, "route-b")).await.expect("create B");
            assert_ne!(a.id, b.id);
            assert_eq!(a.access_token_enc, vec![1, 2, 3]);

            let own = store.get_in_org(ORG_A, a.id).await.expect("own").expect("present");
            assert_eq!(own, a);
            assert_eq!(store.get_in_org(ORG_B, a.id).await.expect("foreign"), None);

            let foreign_update = store
                .update_install_metadata_in_org(ORG_B, a.id, &serde_json::json!({ "x": 1 }))
                .await;
            assert!(matches!(foreign_update, Err(ChatOrgInstallError::NotFound)));
            store.revoke_in_org(ORG_B, a.id).await.expect("foreign revoke is a no-op");
            let unchanged = store.get_in_org(ORG_A, a.id).await.expect("re-read").expect("row");
            assert!(unchanged.is_active());
            assert_eq!(unchanged.install_metadata, a.install_metadata);

            store
                .update_install_metadata_in_org(ORG_A, a.id, &serde_json::json!({ "x": 2 }))
                .await
                .expect("own update");
            store.revoke_in_org(ORG_A, a.id).await.expect("own revoke");
            let revoked = store.get_in_org(ORG_A, a.id).await.expect("re-read").expect("row");
            assert!(!revoked.is_active());
            assert_eq!(revoked.metadata_json(), serde_json::json!({ "x": 2 }));
            assert!(
                store.list_active_for_tenant("github", ORG_A).await.expect("list A").is_empty()
            );
            assert_eq!(
                store.list_active_for_tenant("github", ORG_B).await.expect("list B"),
                vec![b]
            );
        }
    }

    /// The single-database store serves the lookups that name no
    /// organization; the request-scoped store refuses every one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn request_scoped_store_refuses_lookups_that_name_no_organization() {
        let open = ChatOrgInstallStore::new(fresh_db().await);
        let a = open.create(params(ORG_A, "route-a")).await.expect("create A");
        assert_eq!(
            open.find_by_webhook_secret("github", "route-a").await.expect("by secret"),
            Some(a.clone())
        );
        assert_eq!(open.get_by_id(a.id).await.expect("by id"), Some(a.clone()));

        let scoped = ChatOrgInstallStore::for_database(fresh_db().await);
        let a = scoped.create(params(ORG_A, "route-a")).await.expect("create A");
        let refused = |result: Result<(), ChatOrgInstallError>| {
            matches!(result, Err(ChatOrgInstallError::Scope(_)))
        };
        assert!(refused(
            scoped.find_by_webhook_secret("github", "route-a").await.map(drop)
        ));
        assert!(refused(
            scoped.find_by_installation_id("github", 1).await.map(drop)
        ));
        assert!(refused(
            scoped.find_by_event("slack", Some("E1"), Some("T1")).await.map(drop)
        ));
        assert!(refused(
            scoped.list_active_by_channel_type("github").await.map(drop)
        ));
        assert!(refused(scoped.get_by_id(a.id).await.map(drop)));
        assert!(refused(scoped.revoke(a.id).await));
        assert!(refused(
            scoped.update_install_metadata(a.id, &serde_json::json!({})).await
        ));
        assert!(refused(scoped.update_last_error(a.id, None).await));
        assert!(refused(
            scoped.update_endpoint(a.id, Some("https://x"), None).await
        ));
        assert!(refused(
            scoped.record_webhook_delivery_result(a.id, true).await.map(drop)
        ));
        assert!(refused(scoped.get_webhook_health(a.id).await.map(drop)));
        assert!(scoped.get_in_org(ORG_A, a.id).await.expect("own").expect("row").is_active());
    }

    /// The webhook resolutions of a single-database deployment
    /// (External-Conversation-Routing.md "Webhook receivers"): a GitHub
    /// delivery resolves by its forge installation id to every active install
    /// carrying it (operator decision 2026-11-18, "apply in each, rows
    /// decide"): one, none for an unknown id, both while two organizations'
    /// installs carry it, in install id order, and a revoked one no longer; a
    /// GitLab delivery resolves only when the install id and routing secret
    /// both match an active GitLab install. The real-hosted resolution through
    /// the definers is proved in `ah-rest-server`'s
    /// `hosted_chat_org_installs_are_org_scoped_and_serve_placement_info`.
    #[tokio::test(flavor = "multi_thread")]
    async fn webhook_resolutions_need_one_install_and_the_whole_key() {
        let store = ChatOrgInstallStore::new(fresh_db().await);
        let github = |org: &str, account: &str, installation: u64| CreateOrgInstallParams {
            platform_org_id: account.to_string(),
            install_metadata: Some(serde_json::json!({ "installation_id": installation })),
            ..params(org, "")
        };
        let a = store.create(github(ORG_A, "acme", 4242)).await.expect("A");
        let b = store.create(github(ORG_B, "acme", 4343)).await.expect("B");
        let gitlab = store
            .create(CreateOrgInstallParams {
                channel_type: "gitlab".to_string(),
                platform_org_id: "hush".to_string(),
                ..params(ORG_B, "gl-route")
            })
            .await
            .expect("B's GitLab install");
        let id = |found: Option<ChatOrgInstall>| found.map(|install| install.id);
        let ids = |found: Vec<ChatOrgInstall>| {
            found
                .into_iter()
                .map(|install| (install.id, install.org_id))
                .collect::<Vec<_>>()
        };

        assert_eq!(
            ids(store.find_for_github_delivery(4242).await.expect("A")),
            vec![(a.id, ORG_A.to_string())]
        );
        assert_eq!(
            ids(store.find_for_github_delivery(4343).await.expect("B")),
            vec![(b.id, ORG_B.to_string())]
        );
        assert_eq!(
            ids(store.find_for_github_delivery(999).await.expect("unknown")),
            vec![]
        );

        let twice = store.create(github(ORG_B, "acme-elsewhere", 4242)).await.expect("twice");
        assert_eq!(
            ids(store.find_for_github_delivery(4242).await.expect("linked twice")),
            vec![(a.id, ORG_A.to_string()), (twice.id, ORG_B.to_string())],
            "an installation two organizations link resolves to both"
        );
        store.revoke(twice.id).await.expect("revoke");
        assert_eq!(
            ids(store.find_for_github_delivery(4242).await.expect("A")),
            vec![(a.id, ORG_A.to_string())]
        );

        let gitlab_found = |install_id: i64, secret: &'static str| {
            let store = store.clone();
            async move { id(store.find_for_gitlab_webhook(install_id, secret).await.expect("gl")) }
        };
        assert_eq!(gitlab_found(gitlab.id, "gl-route").await, Some(gitlab.id));
        assert_eq!(gitlab_found(gitlab.id, "gl-routE").await, None);
        assert_eq!(gitlab_found(gitlab.id, "gl-rout").await, None);
        assert_eq!(gitlab_found(gitlab.id, "").await, None);
        assert_eq!(
            gitlab_found(a.id, "gl-route").await,
            None,
            "another network's install"
        );
        assert_eq!(gitlab_found(gitlab.id + 100, "gl-route").await, None);
        store.revoke(gitlab.id).await.expect("revoke GitLab");
        assert_eq!(
            gitlab_found(gitlab.id, "gl-route").await,
            None,
            "a revoked install"
        );
    }
}
