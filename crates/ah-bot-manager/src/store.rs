// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tenant-scoped channel registry.
//!
//! This module replaces the old `.ah/channels.toml` filesystem registry.
//! Every channel row carries a `org_id`; queries filter on it
//! automatically so callers cannot accidentally read another tenant's
//! data.  Tokens are never persisted in plaintext: they live in
//! `channel_secrets` wrapped under the per-tenant DEK (envelope
//! encryption via [`crate::TenantDataKeyManager`]).
//!
//! # Token masking
//!
//! `list` and `get` always return masked tokens via [`MaskedChannel`].
//! The privileged [`ChannelStore::reveal_token`] method is the only path
//! that decrypts plaintext, and it's intended to be called only by the
//! per-bot supervisor worker at startup (and by audited admin tooling).

use ah_local_db::dialect::portable_conn;
use ah_local_db::{Database, TenantContext};
use async_trait::async_trait;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sqlx::{Any, AnyConnection, Row};
use std::collections::HashMap;
use std::sync::Arc;
use thiserror::Error;

use crate::data_keys::TenantDataKeyManager;
use crate::error::BotManagerError;

/// A write that changes nothing: on SQLite, the statement that takes the
/// database's writer for a `channels` transaction that reads before it
/// writes (`crate::sqlite_writer`).
const SQLITE_CHANNELS_WRITER_LOCK: &str = "UPDATE channels SET id = id WHERE 1 = 0";

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// Full channel record as stored in the database.  Does **not** carry the
/// plaintext token — callers must go through [`ChannelStore::reveal_token`]
/// for that.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelRecord {
    /// Stable UUID for this channel (string form).
    pub id: String,
    /// Channel type (`"telegram"`, `"slack"`, `"email"`).
    pub channel_type: String,
    /// Telegram `chat_id` or other channel-specific conversation key.
    /// Nullable so M2's deep-link onboarding can leave the column unset
    /// at provisioning time and bind it dynamically later.
    pub chat_id: Option<String>,
    /// M2 marker for the shared platform bot (`"platform"`).  Future
    /// purposes (per-team branded bots, etc.) reuse the column.
    pub purpose: Option<String>,
    /// `"active" | "paused" | "errored"`.
    pub status: String,
    /// Agent the inbound dispatcher should spawn (e.g. `"claude"`).
    pub agent: Option<String>,
    /// Workspace path the agent runs in.
    pub workspace_path: Option<String>,
    /// Model override.
    pub model: Option<String>,
    /// Catch-all for channel-specific non-sensitive config.  Stored as
    /// JSON; preserved verbatim across `update` calls unless the caller
    /// passes a new value.
    pub config: HashMap<String, String>,
    /// RFC3339.
    pub created_at: String,
    /// RFC3339.
    pub updated_at: String,
    /// Most recent fatal-worker error context (M3).  Populated by the
    /// per-bot worker on token conflicts and other unrecoverable
    /// failures.  Carries the human-readable reason string; the
    /// timestamp lives in `last_error_at`.
    pub last_error: Option<String>,
    /// RFC3339 timestamp paired with [`Self::last_error`] (M3).
    pub last_error_at: Option<String>,
    /// M4 transport selector: `"long_poll"` (default) or `"webhook"`.
    /// Drives whether the per-bot worker runs a polling task or simply
    /// owns the dispatcher and accepts pushes from the webhook handler.
    pub transport: String,
    /// M4 random per-bot secret used to construct an unguessable webhook
    /// URL.  Populated on the first transport flip to `"webhook"` and
    /// retained across subsequent flips so the URL is stable for any
    /// in-flight requests Telegram is mid-delivery on.
    pub webhook_secret: Option<String>,
    /// M4 last webhook URL we told Telegram to call.  NULLed back to
    /// `None` after `deleteWebhook` so the observability surface shows
    /// "no active webhook".
    pub webhook_url: Option<String>,
    /// M4 production marker.  When `true`, the supervisor refuses to
    /// start a long-poll worker for this row unless the operator has set
    /// `AH_ALLOW_PROD_LONGPOLL=1` in the process environment.
    pub production: bool,
}

/// Channel record returned by `list` / `get`, with the token masked.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaskedChannel {
    /// Full row metadata.
    #[serde(flatten)]
    pub record: ChannelRecord,
    /// Masked representation of the bot token / webhook secret.  Empty
    /// string when no `channel_secrets` row exists yet.  Format:
    /// `"<first4>...<last4>"` for tokens longer than 8 chars, else
    /// `"****"`.  Never carries plaintext.
    pub token_masked: String,
}

/// Parameters for creating a new channel.
#[derive(Debug, Clone, Default)]
pub struct CreateChannelParams {
    /// If `None`, a fresh UUID is generated.
    pub id: Option<String>,
    /// Required.
    pub channel_type: String,
    /// Optional.  M2 leaves this `None` at provisioning time.
    pub chat_id: Option<String>,
    /// Optional M2 marker.
    pub purpose: Option<String>,
    /// Optional plaintext token / secret.  When provided, encrypted under
    /// the tenant DEK and persisted in `channel_secrets`.
    pub token: Option<String>,
    /// Agent override.
    pub agent: Option<String>,
    /// Workspace path override.
    pub workspace_path: Option<String>,
    /// Model override.
    pub model: Option<String>,
    /// Non-sensitive config (webhook URL, SMTP host, …).
    pub config: HashMap<String, String>,
    /// M4: initial transport (`"long_poll"` or `"webhook"`).  When
    /// `None`, the DB default (`"long_poll"`) applies.
    pub transport: Option<String>,
    /// M4 production marker.  Defaults to `false`.
    pub production: bool,
}

/// Update payload for `ChannelStore::update`.  Each field is `Some(_)` to
/// overwrite or `None` to leave the existing value in place.
#[derive(Debug, Clone, Default)]
pub struct ChannelUpdate {
    /// Replace `channel_type`.
    pub channel_type: Option<String>,
    /// Replace `chat_id`.
    pub chat_id: Option<Option<String>>,
    /// Replace `purpose`.
    pub purpose: Option<Option<String>>,
    /// Replace `status` (allowed values: `active`, `paused`, `errored`).
    pub status: Option<String>,
    /// Replace `agent`.
    pub agent: Option<Option<String>>,
    /// Replace `workspace_path`.
    pub workspace_path: Option<Option<String>>,
    /// Replace `model`.
    pub model: Option<Option<String>>,
    /// Merge-update non-sensitive config keys.  Each entry is added to
    /// the existing JSON map (overwriting any colliding key); keys
    /// already in the row but not mentioned here are preserved.
    pub config_merge: HashMap<String, String>,
    /// M4: replace `transport` (`"long_poll"` | `"webhook"`).
    pub transport: Option<String>,
    /// M4: replace `webhook_secret`.  Use `Some(Some(s))` to set,
    /// `Some(None)` to clear.
    pub webhook_secret: Option<Option<String>>,
    /// M4: replace `webhook_url`.  Use `Some(Some(s))` to set,
    /// `Some(None)` to clear.
    pub webhook_url: Option<Option<String>>,
    /// M4: replace `production`.
    pub production: Option<bool>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors specific to channel store operations.
#[derive(Debug, Error)]
pub enum ChannelStoreError {
    /// No channel row with the given id exists in the current tenant.
    #[error("channel '{0}' not found")]
    NotFound(String),
    /// Bubbled up from the bot-manager layer (envelope crypto, DB, etc.).
    #[error(transparent)]
    Manager(#[from] BotManagerError),
}

impl ChannelStoreError {
    /// Whether a later attempt may succeed (see
    /// [`BotManagerError::is_transient`]). A missing channel is not transient.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::NotFound(_) => false,
            Self::Manager(error) => error.is_transient(),
        }
    }
}

impl From<sqlx::Error> for ChannelStoreError {
    fn from(err: sqlx::Error) -> Self {
        Self::Manager(BotManagerError::from(err))
    }
}

impl From<serde_json::Error> for ChannelStoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Manager(BotManagerError::from(err))
    }
}

impl From<ah_local_db::Error> for ChannelStoreError {
    fn from(err: ah_local_db::Error) -> Self {
        Self::Manager(BotManagerError::from(err))
    }
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Tenant-scoped registry of communication channels.
///
/// `Send + Sync` so it can live in `Arc<dyn ChannelStore>` on `AppState`.
#[async_trait]
pub trait ChannelStore: Send + Sync {
    /// Create a new channel row.  When `params.token` is `Some`, the
    /// token is encrypted under the tenant DEK (lazily created if
    /// missing) and persisted in `channel_secrets`.
    async fn create(
        &self,
        tenant: &TenantContext,
        params: &CreateChannelParams,
    ) -> Result<MaskedChannel, ChannelStoreError>;

    /// Look up a single channel by id within `tenant`.  Token always masked.
    async fn get(
        &self,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<MaskedChannel>, ChannelStoreError>;

    /// List every channel in `tenant`.  Tokens masked.
    async fn list(&self, tenant: &TenantContext) -> Result<Vec<MaskedChannel>, ChannelStoreError>;

    /// Apply an [`ChannelUpdate`] to an existing channel.  Returns
    /// [`ChannelStoreError::NotFound`] when the id is unknown.  Does
    /// **not** update the token; use [`Self::set_token`] for that.
    async fn update(
        &self,
        tenant: &TenantContext,
        id: &str,
        update: &ChannelUpdate,
    ) -> Result<MaskedChannel, ChannelStoreError>;

    /// Delete a channel and its `channel_secrets` row.
    async fn delete(&self, tenant: &TenantContext, id: &str) -> Result<(), ChannelStoreError>;

    /// Replace (or set, when absent) the encrypted token for an existing
    /// channel.  Pass `None` to delete the secret.
    async fn set_token(
        &self,
        tenant: &TenantContext,
        id: &str,
        plaintext: Option<&str>,
    ) -> Result<(), ChannelStoreError>;

    /// **Privileged** — return the plaintext token for a channel.  Intended
    /// for the per-bot worker at startup and audited admin tooling only.
    /// Returns `Ok(None)` when no secret has been stored.
    async fn reveal_token(
        &self,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<String>, ChannelStoreError>;

    /// List every channel row across all tenants whose status is
    /// `"active"`, ordered by `created_at ASC`.  Used by the per-bot
    /// supervisor to spawn workers without needing per-tenant fan-out.
    /// M1 uses this to pick the first row for the single-bot dispatcher;
    /// M3 introduces the full multi-bot supervisor.
    async fn list_for_supervisor(&self) -> Result<Vec<SupervisorChannelRow>, ChannelStoreError>;

    /// Record a worker-fatal error reason on the channel row.  Used by the
    /// M3 per-bot worker's token-conflict guard (and any other fatal
    /// path) to populate the `last_error`/`last_error_at` columns surfaced
    /// by the observability endpoint.
    async fn set_last_error(
        &self,
        tenant: &TenantContext,
        id: &str,
        reason: &str,
    ) -> Result<(), ChannelStoreError>;

    /// Tenant-scoped aggregate stats for the `/api/v1/manager/bots/stats`
    /// endpoint (M3): joins each channel row with its `channel_messages`
    /// rollup.  Tokens are never touched by this query — the supervisor
    /// surface is metadata-only.
    async fn list_stats(
        &self,
        tenant: &TenantContext,
    ) -> Result<Vec<ChannelStats>, ChannelStoreError>;

    /// M4: cross-tenant lookup of the channel id and tenant that own a
    /// given `webhook_secret`.  Used by the webhook handler to route an
    /// incoming Telegram Update to the correct per-bot worker without
    /// requiring callers to pass the tenant on the URL.  Returns `None`
    /// when no row carries the supplied secret (including the secret
    /// being empty or the column being NULL).
    async fn find_by_webhook_secret(
        &self,
        secret: &str,
    ) -> Result<Option<SupervisorChannelRow>, ChannelStoreError>;

    /// M5: count the number of branded (non-platform) Telegram channels
    /// already registered for `tenant`.  Used by
    /// `POST /api/v1/manager/channels` to enforce the
    /// `ServerConfig::max_branded_bots_per_tenant` quota.  Platform-bot
    /// rows (purpose = "platform") and non-telegram rows are excluded
    /// from the count.
    async fn count_branded_bots_for_tenant(
        &self,
        tenant: &TenantContext,
    ) -> Result<u32, ChannelStoreError>;
}

/// A single row returned by [`ChannelStore::list_for_supervisor`].
///
/// Carries the `org_id` explicitly (since this is the cross-tenant
/// supervisor view) so the supervisor can build a tenant-scoped
/// dispatcher from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorChannelRow {
    /// Channel id.
    pub id: String,
    /// UUID of the tenant that owns this channel.
    pub org_id: String,
    /// Channel type.
    pub channel_type: String,
    /// Telegram `chat_id` (M0/M1).  M2's deep-link flow leaves this `None`.
    pub chat_id: Option<String>,
    /// M2 marker.
    pub purpose: Option<String>,
    /// Status (always `"active"` for rows returned here).
    pub status: String,
    /// Agent override.
    pub agent: Option<String>,
    /// Workspace path override.
    pub workspace_path: Option<String>,
    /// Model override.
    pub model: Option<String>,
    /// Non-sensitive config.
    pub config: HashMap<String, String>,
    /// M4 transport selector.
    pub transport: String,
    /// M4 unguessable webhook URL secret (populated for `transport =
    /// "webhook"` rows; may also linger on rows that have flipped back
    /// to `long_poll`).
    pub webhook_secret: Option<String>,
    /// M4 last URL we told Telegram to call.  `None` for `long_poll`
    /// rows.
    pub webhook_url: Option<String>,
    /// M4 production marker.  Defense-in-depth check happens in the
    /// per-bot worker before any long-poll task spawns.
    pub production: bool,
}

/// Per-channel statistics surfaced through the M3 observability endpoint
/// (`GET /api/v1/manager/bots/stats`).
///
/// Joins channel metadata (id, tenant, type, status, last_error/at) with
/// rolled-up `channel_messages` counts and the latest message timestamp
/// for the tenant-scoped manager surface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChannelStats {
    /// Channel id.
    pub channel_id: String,
    /// Tenant owner.
    pub org_id: String,
    /// Channel type.
    pub channel_type: String,
    /// Current row status (`active` | `paused` | `errored`).
    pub status: String,
    /// Total `channel_messages` rows tagged with this channel's
    /// (channel_type, org_id) — both inbound and outbound directions.
    pub message_count: i64,
    /// Latest message timestamp (Unix seconds) for the channel.  `None`
    /// when no message history exists.
    pub last_message_at: Option<i64>,
    /// Most recent worker-fatal error reason, if any.
    pub last_error: Option<String>,
    /// Companion RFC3339 timestamp for [`Self::last_error`].
    pub last_error_at: Option<String>,
}

// ---------------------------------------------------------------------------
// DB-backed impl
// ---------------------------------------------------------------------------

/// SQL-backed [`ChannelStore`] implementation.
///
/// Holds an `Arc<Database>` and an `Arc<TenantDataKeyManager>`; both are
/// constructed once at server startup and reused across requests.
pub struct DbChannelStore {
    db: Arc<Database>,
    dek_manager: Arc<TenantDataKeyManager>,
    request_scoped: bool,
}

impl DbChannelStore {
    /// Construct a new store.
    pub fn new(db: Arc<Database>, dek_manager: Arc<TenantDataKeyManager>) -> Self {
        Self {
            db,
            dek_manager,
            request_scoped: false,
        }
    }

    /// Construct the request-side channel store. Every tenant operation is
    /// established through the authenticated org-context provider.
    pub fn for_database(db: Arc<Database>, dek_manager: Arc<TenantDataKeyManager>) -> Self {
        Self {
            db,
            dek_manager,
            request_scoped: true,
        }
    }

    /// Construct the explicitly background-scoped supervisor store.
    pub fn for_background_database(
        db: Arc<Database>,
        dek_manager: Arc<TenantDataKeyManager>,
    ) -> Self {
        Self::new(db, dek_manager)
    }

    async fn begin_tenant_operation(
        &self,
        tenant: &TenantContext,
    ) -> Result<sqlx::Transaction<'_, Any>, ChannelStoreError> {
        if self.request_scoped {
            Ok(self.db.begin_tenant_tx(tenant.org_id().as_str()).await?)
        } else {
            Ok(self.db.pool().begin().await?)
        }
    }

    async fn begin_worker_operation(
        &self,
    ) -> Result<sqlx::Transaction<'_, Any>, ChannelStoreError> {
        if self.request_scoped {
            return Err(ChannelStoreError::Manager(BotManagerError::other(
                "cross-tenant channel lookup refused on request-scoped store",
            )));
        }
        Ok(self.db.pool().begin().await?)
    }

    /// Mask a plaintext token the same way the REST handler does.
    fn mask_token(plaintext: &str) -> String {
        if plaintext.len() <= 8 {
            "****".to_string()
        } else {
            format!(
                "{}...{}",
                &plaintext[..4],
                &plaintext[plaintext.len() - 4..]
            )
        }
    }

    async fn fetch_masked_in_tx(
        &self,
        conn: &mut AnyConnection,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<MaskedChannel>, ChannelStoreError> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT id, channel_type, chat_id, purpose, status, agent,
                   workspace_path, model, config_json, created_at, updated_at,
                   last_error, last_error_at,
                   transport, webhook_secret, webhook_url, production
            FROM channels
            WHERE id = ? AND org_id = ?
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;

        let Some(row) = row else { return Ok(None) };
        let record = Self::row_to_record(&row)?;
        let token_masked = self.compute_masked_token_in_tx(conn, tenant, &record.id).await?;
        Ok(Some(MaskedChannel {
            record,
            token_masked,
        }))
    }

    async fn compute_masked_token_in_tx(
        &self,
        conn: &mut AnyConnection,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<String, ChannelStoreError> {
        // Decrypt under the tenant DEK so we can compute "<first4>…<last4>".
        // Returning the masked form (rather than just "***") makes it
        // trivial for operators to confirm "yes that's the right bot" via
        // the manager UI without ever exposing the plaintext to network
        // serialization.
        match self.reveal_token_in_tx(conn, tenant, id).await? {
            Some(plaintext) => Ok(Self::mask_token(&plaintext)),
            None => Ok(String::new()),
        }
    }

    fn row_to_record(row: &sqlx::any::AnyRow) -> Result<ChannelRecord, ChannelStoreError> {
        let config_json: String = row.try_get("config_json")?;
        let config: HashMap<String, String> = if config_json.is_empty() {
            HashMap::new()
        } else {
            serde_json::from_str(&config_json)?
        };
        // `production` stored as INTEGER 0/1 in SQLite, BOOLEAN in PG —
        // try the bool decode first and fall back to the int form.
        let production = row.try_get::<bool, _>("production").unwrap_or_else(|_| {
            row.try_get::<i64, _>("production").map(|n| n != 0).unwrap_or(false)
        });
        Ok(ChannelRecord {
            id: row.try_get("id")?,
            channel_type: row.try_get("channel_type")?,
            chat_id: row.try_get("chat_id")?,
            purpose: row.try_get("purpose")?,
            status: row.try_get("status")?,
            agent: row.try_get("agent")?,
            workspace_path: row.try_get("workspace_path")?,
            model: row.try_get("model")?,
            config,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
            last_error: row.try_get("last_error").ok(),
            last_error_at: row.try_get("last_error_at").ok(),
            transport: row.try_get("transport")?,
            webhook_secret: row.try_get("webhook_secret")?,
            webhook_url: row.try_get("webhook_url")?,
            production,
        })
    }

    async fn reveal_token_in_tx(
        &self,
        conn: &mut AnyConnection,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<String>, ChannelStoreError> {
        let sql = portable_conn(
            conn,
            r#"
            SELECT nonce, ciphertext
            FROM channel_secrets
            WHERE channel_id = ? AND org_id = ?
            "#,
        );
        let row = sqlx::query(&sql)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let nonce: Vec<u8> = row.try_get("nonce")?;
        let ciphertext: Vec<u8> = row.try_get("ciphertext")?;
        let wrapped = crate::cipher::WrappedSecret { nonce, ciphertext };
        let plaintext = self
            .dek_manager
            .decrypt_for_tenant_in_tx(conn, tenant.org_id().as_str(), &wrapped)
            .await?;
        let s = String::from_utf8(plaintext).map_err(|e| {
            ChannelStoreError::Manager(BotManagerError::other(format!(
                "channel_secrets row for {id} is not valid UTF-8: {e}"
            )))
        })?;
        Ok(Some(s))
    }
}

#[async_trait]
impl ChannelStore for DbChannelStore {
    async fn create(
        &self,
        tenant: &TenantContext,
        params: &CreateChannelParams,
    ) -> Result<MaskedChannel, ChannelStoreError> {
        if params.channel_type.is_empty() {
            return Err(ChannelStoreError::Manager(BotManagerError::other(
                "channel_type is required",
            )));
        }
        let id = params.id.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let now = Utc::now().to_rfc3339();
        let config_json = serde_json::to_string(&params.config)?;
        let mut tx = self.begin_tenant_operation(tenant).await?;

        let transport = params.transport.clone().unwrap_or_else(|| "long_poll".to_string());
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            INSERT INTO channels
                (id, org_id, channel_type, chat_id, purpose, status,
                 agent, workspace_path, model, config_json,
                 created_at, updated_at, transport, production)
            VALUES (?, ?, ?, ?, ?, 'active', ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        );
        sqlx::query(&sql)
            .bind(&id)
            .bind(tenant.org_id().as_str())
            .bind(&params.channel_type)
            .bind(&params.chat_id)
            .bind(&params.purpose)
            .bind(&params.agent)
            .bind(&params.workspace_path)
            .bind(&params.model)
            .bind(&config_json)
            .bind(&now)
            .bind(&now)
            .bind(&transport)
            .bind(if params.production { 1i64 } else { 0i64 })
            .execute(tx.as_mut())
            .await?;

        if let Some(plaintext) = params.token.as_deref() {
            self.set_token_in_tx(tx.as_mut(), tenant, &id, Some(plaintext)).await?;
        }

        let channel =
            self.fetch_masked_in_tx(tx.as_mut(), tenant, &id).await?.ok_or_else(|| {
                ChannelStoreError::Manager(BotManagerError::other(format!(
                    "create: channel {id} not visible after INSERT"
                )))
            })?;
        tx.commit().await?;
        Ok(channel)
    }

    async fn get(
        &self,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<MaskedChannel>, ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let channel = self.fetch_masked_in_tx(tx.as_mut(), tenant, id).await?;
        tx.commit().await?;
        Ok(channel)
    }

    async fn list(&self, tenant: &TenantContext) -> Result<Vec<MaskedChannel>, ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, channel_type, chat_id, purpose, status, agent,
                   workspace_path, model, config_json, created_at, updated_at,
                   last_error, last_error_at,
                   transport, webhook_secret, webhook_url, production
            FROM channels
            WHERE org_id = ?
            ORDER BY created_at ASC, id ASC
            "#,
        );
        let rows = sqlx::query(&sql).bind(tenant.org_id().as_str()).fetch_all(tx.as_mut()).await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows.iter() {
            let record = Self::row_to_record(row)?;
            let token_masked =
                self.compute_masked_token_in_tx(tx.as_mut(), tenant, &record.id).await?;
            out.push(MaskedChannel {
                record,
                token_masked,
            });
        }
        tx.commit().await?;
        Ok(out)
    }

    async fn update(
        &self,
        tenant: &TenantContext,
        id: &str,
        update: &ChannelUpdate,
    ) -> Result<MaskedChannel, ChannelStoreError> {
        // Load the existing row so we can merge `config_merge` and only
        // overwrite the columns the caller mentioned.
        let mut tx = self.begin_tenant_operation(tenant).await?;
        // Write first: the read below is followed by the UPDATE, and a
        // deferred SQLite transaction that read first fails at once with
        // SQLITE_BUSY when another connection holds the write lock
        // (`crate::sqlite_writer`).
        crate::sqlite_writer::take_writer(tx.as_mut(), SQLITE_CHANNELS_WRITER_LOCK).await?;
        let existing = self
            .fetch_masked_in_tx(tx.as_mut(), tenant, id)
            .await?
            .ok_or_else(|| ChannelStoreError::NotFound(id.to_string()))?
            .record;

        let channel_type = update.channel_type.clone().unwrap_or(existing.channel_type);
        let chat_id = update.chat_id.clone().unwrap_or(existing.chat_id);
        let purpose = update.purpose.clone().unwrap_or(existing.purpose);
        let status = update.status.clone().unwrap_or(existing.status);
        let agent = update.agent.clone().unwrap_or(existing.agent);
        let workspace_path = update.workspace_path.clone().unwrap_or(existing.workspace_path);
        let model = update.model.clone().unwrap_or(existing.model);
        let transport = update.transport.clone().unwrap_or(existing.transport);
        let webhook_secret = update.webhook_secret.clone().unwrap_or(existing.webhook_secret);
        let webhook_url = update.webhook_url.clone().unwrap_or(existing.webhook_url);
        let production = update.production.unwrap_or(existing.production);

        let mut merged_config = existing.config;
        for (k, v) in &update.config_merge {
            merged_config.insert(k.clone(), v.clone());
        }
        let config_json = serde_json::to_string(&merged_config)?;

        let now = Utc::now().to_rfc3339();
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE channels
            SET channel_type = ?,
                chat_id = ?,
                purpose = ?,
                status = ?,
                agent = ?,
                workspace_path = ?,
                model = ?,
                config_json = ?,
                updated_at = ?,
                transport = ?,
                webhook_secret = ?,
                webhook_url = ?,
                production = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        sqlx::query(&sql)
            .bind(&channel_type)
            .bind(&chat_id)
            .bind(&purpose)
            .bind(&status)
            .bind(&agent)
            .bind(&workspace_path)
            .bind(&model)
            .bind(&config_json)
            .bind(&now)
            .bind(&transport)
            .bind(&webhook_secret)
            .bind(&webhook_url)
            .bind(if production { 1i64 } else { 0i64 })
            .bind(id)
            .bind(tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;

        let channel = self.fetch_masked_in_tx(tx.as_mut(), tenant, id).await?.ok_or_else(|| {
            ChannelStoreError::Manager(BotManagerError::other(format!(
                "update: channel {id} vanished after UPDATE"
            )))
        })?;
        tx.commit().await?;
        Ok(channel)
    }

    async fn delete(&self, tenant: &TenantContext, id: &str) -> Result<(), ChannelStoreError> {
        // FOREIGN KEY ... ON DELETE CASCADE handles the channel_secrets row
        // for SQLite when foreign_keys=ON.  We DELETE the secret row
        // explicitly as well to keep behaviour consistent across backends
        // and across PRAGMA states.
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let delete_secret_sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM channel_secrets WHERE channel_id = ? AND org_id = ?",
        );
        sqlx::query(&delete_secret_sql)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;

        let delete_channel_sql = portable_conn(
            tx.as_mut(),
            "DELETE FROM channels WHERE id = ? AND org_id = ?",
        );
        let result = sqlx::query(&delete_channel_sql)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(ChannelStoreError::NotFound(id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn set_token(
        &self,
        tenant: &TenantContext,
        id: &str,
        plaintext: Option<&str>,
    ) -> Result<(), ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        self.set_token_in_tx(tx.as_mut(), tenant, id, plaintext).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn reveal_token(
        &self,
        tenant: &TenantContext,
        id: &str,
    ) -> Result<Option<String>, ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let plaintext = self.reveal_token_in_tx(tx.as_mut(), tenant, id).await?;
        tx.commit().await?;
        Ok(plaintext)
    }

    async fn list_for_supervisor(&self) -> Result<Vec<SupervisorChannelRow>, ChannelStoreError> {
        let mut tx = self.begin_worker_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, org_id, channel_type, chat_id, purpose, status, agent,
                   workspace_path, model, config_json,
                   transport, webhook_secret, webhook_url, production
            FROM channels
            WHERE status = 'active'
            ORDER BY created_at ASC, id ASC
            "#,
        );
        let rows = sqlx::query(&sql).fetch_all(tx.as_mut()).await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows.iter() {
            let config_json: String = row.try_get("config_json")?;
            let config: HashMap<String, String> = if config_json.is_empty() {
                HashMap::new()
            } else {
                serde_json::from_str(&config_json)?
            };
            let production = row.try_get::<bool, _>("production").unwrap_or_else(|_| {
                row.try_get::<i64, _>("production").map(|n| n != 0).unwrap_or(false)
            });
            out.push(SupervisorChannelRow {
                id: row.try_get("id")?,
                org_id: row.try_get("org_id")?,
                channel_type: row.try_get("channel_type")?,
                chat_id: row.try_get("chat_id")?,
                purpose: row.try_get("purpose")?,
                status: row.try_get("status")?,
                agent: row.try_get("agent")?,
                workspace_path: row.try_get("workspace_path")?,
                model: row.try_get("model")?,
                config,
                transport: row.try_get("transport")?,
                webhook_secret: row.try_get("webhook_secret")?,
                webhook_url: row.try_get("webhook_url")?,
                production,
            });
        }
        tx.commit().await?;
        Ok(out)
    }

    async fn set_last_error(
        &self,
        tenant: &TenantContext,
        id: &str,
        reason: &str,
    ) -> Result<(), ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let now = Utc::now().to_rfc3339();
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            UPDATE channels
            SET last_error = ?,
                last_error_at = ?,
                updated_at = ?
            WHERE id = ? AND org_id = ?
            "#,
        );
        let result = sqlx::query(&sql)
            .bind(reason)
            .bind(&now)
            .bind(&now)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            return Err(ChannelStoreError::NotFound(id.to_string()));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn count_branded_bots_for_tenant(
        &self,
        tenant: &TenantContext,
    ) -> Result<u32, ChannelStoreError> {
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT COUNT(*) FROM channels
            WHERE org_id = ?
              AND channel_type = 'telegram'
              AND (purpose IS NULL OR purpose != 'platform')
            "#,
        );
        let count: (i64,) = sqlx::query_as(&sql)
            .bind(tenant.org_id().as_str())
            .fetch_one(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(count.0.max(0) as u32)
    }

    async fn find_by_webhook_secret(
        &self,
        secret: &str,
    ) -> Result<Option<SupervisorChannelRow>, ChannelStoreError> {
        if secret.is_empty() {
            return Ok(None);
        }
        let mut tx = self.begin_worker_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, org_id, channel_type, chat_id, purpose, status, agent,
                   workspace_path, model, config_json,
                   transport, webhook_secret, webhook_url, production
            FROM channels
            WHERE webhook_secret = ?
            "#,
        );
        let row = sqlx::query(&sql).bind(secret).fetch_optional(tx.as_mut()).await?;
        let Some(row) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let config_json: String = row.try_get("config_json")?;
        let config: HashMap<String, String> = if config_json.is_empty() {
            HashMap::new()
        } else {
            serde_json::from_str(&config_json)?
        };
        let production = row.try_get::<bool, _>("production").unwrap_or_else(|_| {
            row.try_get::<i64, _>("production").map(|n| n != 0).unwrap_or(false)
        });
        let channel = SupervisorChannelRow {
            id: row.try_get("id")?,
            org_id: row.try_get("org_id")?,
            channel_type: row.try_get("channel_type")?,
            chat_id: row.try_get("chat_id")?,
            purpose: row.try_get("purpose")?,
            status: row.try_get("status")?,
            agent: row.try_get("agent")?,
            workspace_path: row.try_get("workspace_path")?,
            model: row.try_get("model")?,
            config,
            transport: row.try_get("transport")?,
            webhook_secret: row.try_get("webhook_secret")?,
            webhook_url: row.try_get("webhook_url")?,
            production,
        };
        tx.commit().await?;
        Ok(Some(channel))
    }

    async fn list_stats(
        &self,
        tenant: &TenantContext,
    ) -> Result<Vec<ChannelStats>, ChannelStoreError> {
        let org_id = tenant.org_id().as_str();
        let mut tx = self.begin_tenant_operation(tenant).await?;
        let sql = portable_conn(
            tx.as_mut(),
            r#"
            SELECT id, org_id, channel_type, status, last_error, last_error_at
            FROM channels
            WHERE org_id = ?
            ORDER BY created_at ASC, id ASC
            "#,
        );
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(tx.as_mut()).await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows.iter() {
            let channel_id: String = row.try_get("id")?;
            let channel_type: String = row.try_get("channel_type")?;
            let status: String = row.try_get("status")?;
            let last_error: Option<String> = row.try_get("last_error").ok();
            let last_error_at: Option<String> = row.try_get("last_error_at").ok();

            let agg_sql = portable_conn(
                tx.as_mut(),
                r#"
                SELECT COUNT(*) AS msg_count, MAX(timestamp) AS last_ts
                FROM channel_messages
                WHERE org_id = ? AND channel_type = ?
                "#,
            );
            let agg = sqlx::query(&agg_sql)
                .bind(org_id)
                .bind(&channel_type)
                .fetch_one(tx.as_mut())
                .await?;
            let message_count: i64 = agg.try_get("msg_count").unwrap_or(0);
            let last_message_at: Option<i64> = agg.try_get("last_ts").ok();

            out.push(ChannelStats {
                channel_id,
                org_id: org_id.to_string(),
                channel_type,
                status,
                message_count,
                last_message_at,
                last_error,
                last_error_at,
            });
        }
        tx.commit().await?;
        Ok(out)
    }
}

impl DbChannelStore {
    async fn set_token_in_tx(
        &self,
        conn: &mut AnyConnection,
        tenant: &TenantContext,
        id: &str,
        plaintext: Option<&str>,
    ) -> Result<(), ChannelStoreError> {
        // Write first: the existence check below is followed by the
        // secret's writes, and a deferred SQLite transaction that read first
        // fails at once with SQLITE_BUSY when another connection holds the
        // write lock (`crate::sqlite_writer`). A no-op when the caller's
        // transaction already wrote.
        crate::sqlite_writer::take_writer(conn, SQLITE_CHANNELS_WRITER_LOCK).await?;
        // Confirm the channel exists in this tenant before touching the secret.
        let exists_sql = portable_conn(
            conn,
            "SELECT COUNT(*) FROM channels WHERE id = ? AND org_id = ?",
        );
        let exists: (i64,) = sqlx::query_as(&exists_sql)
            .bind(id)
            .bind(tenant.org_id().as_str())
            .fetch_one(&mut *conn)
            .await?;
        if exists.0 == 0 {
            return Err(ChannelStoreError::NotFound(id.to_string()));
        }

        match plaintext {
            None => {
                let sql = portable_conn(
                    conn,
                    "DELETE FROM channel_secrets WHERE channel_id = ? AND org_id = ?",
                );
                sqlx::query(&sql)
                    .bind(id)
                    .bind(tenant.org_id().as_str())
                    .execute(&mut *conn)
                    .await?;
            }
            Some(pt) => {
                let wrapped = self
                    .dek_manager
                    .encrypt_for_tenant_in_tx(conn, tenant.org_id().as_str(), pt.as_bytes())
                    .await?;
                let now = Utc::now().to_rfc3339();
                // UPSERT-style: SQLite + Postgres both support
                // ON CONFLICT DO UPDATE for this purpose.
                let sql = portable_conn(
                    conn,
                    r#"
                    INSERT INTO channel_secrets
                        (channel_id, org_id, nonce, ciphertext, created_at, updated_at)
                    VALUES (?, ?, ?, ?, ?, ?)
                    ON CONFLICT(channel_id) DO UPDATE SET
                        nonce = excluded.nonce,
                        ciphertext = excluded.ciphertext,
                        updated_at = excluded.updated_at
                    "#,
                );
                sqlx::query(&sql)
                    .bind(id)
                    .bind(tenant.org_id().as_str())
                    .bind(&wrapped.nonce)
                    .bind(&wrapped.ciphertext)
                    .bind(&now)
                    .bind(&now)
                    .execute(&mut *conn)
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenCipher;
    use ah_local_db::TenantId;
    use ah_local_db::dialect::portable;

    async fn fresh_store() -> (DbChannelStore, Arc<TenantDataKeyManager>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().await.expect("open db"));
        let cipher = Arc::new(TokenCipher::generate());
        let dek_manager = Arc::new(TenantDataKeyManager::new(db.clone(), cipher.clone()));
        let store = DbChannelStore::new(db.clone(), dek_manager.clone());
        (store, dek_manager, db)
    }

    fn tenant(uuid: &str) -> TenantContext {
        TenantContext::new(TenantId::new(uuid).expect("valid uuid"))
    }

    fn telegram_create_params(token: &str) -> CreateChannelParams {
        let mut config = HashMap::new();
        config.insert("bot_username".to_string(), "AhBot".to_string());
        CreateChannelParams {
            channel_type: "telegram".to_string(),
            chat_id: Some("42".to_string()),
            token: Some(token.to_string()),
            agent: Some("mock-agent".to_string()),
            config,
            ..Default::default()
        }
    }

    /// `db_channel_store_crud_round_trip` — `create` / `get` / `list` /
    /// `update` / `delete` round-trip with tenant scoping.
    #[tokio::test]
    async fn db_channel_store_crud_round_trip() {
        let (store, _dek, _db) = fresh_store().await;
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let tenant_b = tenant("22222222-2222-2222-2222-222222222222");

        // Create in tenant A.
        let created = store
            .create(
                &tenant_a,
                &telegram_create_params("123456789:secret-token-abcdef"),
            )
            .await
            .expect("create");
        assert_eq!(created.record.channel_type, "telegram");
        assert_eq!(created.record.chat_id.as_deref(), Some("42"));
        assert_eq!(created.record.status, "active");
        assert_eq!(created.record.agent.as_deref(), Some("mock-agent"));
        assert_eq!(
            created.record.config.get("bot_username").map(String::as_str),
            Some("AhBot")
        );

        let id = created.record.id.clone();

        // Get works in tenant A …
        let fetched_a = store.get(&tenant_a, &id).await.unwrap();
        assert!(fetched_a.is_some(), "channel must exist in its own tenant");

        // … but not in tenant B (tenant scoping).
        let fetched_b = store.get(&tenant_b, &id).await.unwrap();
        assert!(
            fetched_b.is_none(),
            "channel must not be visible to other tenants"
        );

        // List returns exactly one row for tenant A, zero for tenant B.
        let list_a = store.list(&tenant_a).await.unwrap();
        assert_eq!(list_a.len(), 1);
        let list_b = store.list(&tenant_b).await.unwrap();
        assert!(list_b.is_empty());

        // Update: change status to paused and merge an extra config key.
        let mut config_merge = HashMap::new();
        config_merge.insert("webhook_url".to_string(), "https://example".to_string());
        let updated = store
            .update(
                &tenant_a,
                &id,
                &ChannelUpdate {
                    status: Some("paused".to_string()),
                    config_merge,
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(updated.record.status, "paused");
        assert_eq!(
            updated.record.config.get("webhook_url").map(String::as_str),
            Some("https://example")
        );
        // Pre-existing config key must be preserved.
        assert_eq!(
            updated.record.config.get("bot_username").map(String::as_str),
            Some("AhBot")
        );

        // Cross-tenant update must NotFound.
        let cross = store
            .update(&tenant_b, &id, &ChannelUpdate::default())
            .await
            .expect_err("cross-tenant update must fail");
        assert!(matches!(cross, ChannelStoreError::NotFound(_)));

        // Delete in tenant A.
        store.delete(&tenant_a, &id).await.expect("delete");
        assert!(store.get(&tenant_a, &id).await.unwrap().is_none());

        // Deleting again returns NotFound.
        let again = store.delete(&tenant_a, &id).await.expect_err("second delete fails");
        assert!(matches!(again, ChannelStoreError::NotFound(_)));
    }

    /// `db_channel_store_token_never_leaks_in_list` — `list()` / `get()`
    /// return only masked tokens; `reveal_token()` is the sole path that
    /// exposes plaintext.
    #[tokio::test]
    async fn db_channel_store_token_never_leaks_in_list() {
        let (store, _dek, _db) = fresh_store().await;
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");

        let secret_token = "123456789:ABCDEFG_THIS_IS_THE_SECRET_TOKEN_xxxx";
        let created = store
            .create(&tenant_a, &telegram_create_params(secret_token))
            .await
            .expect("create");
        let id = created.record.id.clone();

        // After create, the masked form returned to the API caller must
        // not contain the plaintext.
        assert!(
            !created.token_masked.is_empty(),
            "masked token must be non-empty when a secret was provided"
        );
        assert!(
            !created.token_masked.contains(secret_token),
            "masked token must not contain the plaintext: {}",
            created.token_masked
        );
        assert!(
            created.token_masked.contains("..."),
            "masked token must use the ellipsis form when long, got {}",
            created.token_masked
        );

        // `list` and `get` must also return masked-only.
        let listed = store.list(&tenant_a).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].token_masked.contains(secret_token));
        assert!(listed[0].token_masked.contains("..."));

        let fetched = store.get(&tenant_a, &id).await.unwrap().unwrap();
        assert!(!fetched.token_masked.contains(secret_token));

        // The full plaintext is only available via `reveal_token`.
        let revealed = store.reveal_token(&tenant_a, &id).await.unwrap();
        assert_eq!(revealed.as_deref(), Some(secret_token));

        // Clearing the token via `set_token(None)` removes the secret
        // but leaves the channel row in place.
        store.set_token(&tenant_a, &id, None).await.expect("clear secret");
        let after_clear = store.get(&tenant_a, &id).await.unwrap().unwrap();
        assert_eq!(after_clear.token_masked, "");
        let revealed_after = store.reveal_token(&tenant_a, &id).await.unwrap();
        assert!(revealed_after.is_none());
    }

    /// `tenant_data_key_rotation_rewraps_all_channel_secrets` — placed
    /// here (rather than in `data_keys.rs`) because it needs the
    /// `channel_secrets` rows seeded via `DbChannelStore`.
    #[tokio::test]
    async fn tenant_data_key_rotation_rewraps_all_channel_secrets() {
        let (store, dek_manager, db) = fresh_store().await;
        let tenant_t = tenant("33333333-3333-3333-3333-333333333333");

        // Seed three channels for tenant T with distinct tokens.
        let token_1 = "111111111:bot-token-one";
        let token_2 = "222222222:bot-token-two";
        let token_3 = "333333333:bot-token-three";
        let id_1 = store
            .create(&tenant_t, &telegram_create_params(token_1))
            .await
            .expect("create 1")
            .record
            .id;
        let id_2 = store
            .create(&tenant_t, &telegram_create_params(token_2))
            .await
            .expect("create 2")
            .record
            .id;
        let id_3 = store
            .create(&tenant_t, &telegram_create_params(token_3))
            .await
            .expect("create 3")
            .record
            .id;

        // Snapshot the wrapped ciphertexts so we can prove they changed.
        async fn snapshot(db: &Database, org_id: &str, channel_id: &str) -> (Vec<u8>, Vec<u8>) {
            let sql = portable(
                db.pool(),
                "SELECT nonce, ciphertext FROM channel_secrets WHERE channel_id = ? AND org_id = ?",
            )
            .await
            .unwrap();
            let row = sqlx::query(&sql)
                .bind(channel_id)
                .bind(org_id)
                .fetch_one(db.pool())
                .await
                .unwrap();
            let nonce: Vec<u8> = row.try_get("nonce").unwrap();
            let ct: Vec<u8> = row.try_get("ciphertext").unwrap();
            (nonce, ct)
        }

        let before_1 = snapshot(&db, tenant_t.org_id().as_str(), &id_1).await;
        let before_2 = snapshot(&db, tenant_t.org_id().as_str(), &id_2).await;
        let before_3 = snapshot(&db, tenant_t.org_id().as_str(), &id_3).await;

        // Snapshot the wrapped DEK too — it should change after rotation.
        async fn dek_snapshot(db: &Database, org_id: &str) -> (Vec<u8>, Vec<u8>) {
            let sql = portable(
                db.pool(),
                "SELECT wrapped_dek_nonce, wrapped_dek_ciphertext FROM tenant_data_keys WHERE org_id = ?",
            )
            .await
            .unwrap();
            let row = sqlx::query(&sql).bind(org_id).fetch_one(db.pool()).await.unwrap();
            let nonce: Vec<u8> = row.try_get("wrapped_dek_nonce").unwrap();
            let ct: Vec<u8> = row.try_get("wrapped_dek_ciphertext").unwrap();
            (nonce, ct)
        }
        let dek_before = dek_snapshot(&db, tenant_t.org_id().as_str()).await;

        // Rotate.
        dek_manager.rotate_tenant_key(&tenant_t).await.expect("rotate");

        // After rotation: every channel_secrets row must have changed.
        let after_1 = snapshot(&db, tenant_t.org_id().as_str(), &id_1).await;
        let after_2 = snapshot(&db, tenant_t.org_id().as_str(), &id_2).await;
        let after_3 = snapshot(&db, tenant_t.org_id().as_str(), &id_3).await;
        assert_ne!(before_1, after_1, "channel 1 ciphertext must change");
        assert_ne!(before_2, after_2, "channel 2 ciphertext must change");
        assert_ne!(before_3, after_3, "channel 3 ciphertext must change");

        // The wrapped DEK changed too.
        let dek_after = dek_snapshot(&db, tenant_t.org_id().as_str()).await;
        assert_ne!(dek_before, dek_after, "wrapped DEK must change");

        // …but the plaintext tokens must still round-trip via the public API.
        assert_eq!(
            store.reveal_token(&tenant_t, &id_1).await.unwrap().as_deref(),
            Some(token_1)
        );
        assert_eq!(
            store.reveal_token(&tenant_t, &id_2).await.unwrap().as_deref(),
            Some(token_2)
        );
        assert_eq!(
            store.reveal_token(&tenant_t, &id_3).await.unwrap().as_deref(),
            Some(token_3)
        );
    }

    /// M4: the new transport/webhook columns default to the long-poll
    /// transport with no webhook URL or secret, and the production flag
    /// defaults to false.  Both create and update round-trip the columns.
    #[tokio::test]
    async fn channel_store_transport_columns_round_trip() {
        let (store, _dek, _db) = fresh_store().await;
        let tenant_a = tenant("66666666-6666-6666-6666-666666666666");

        // Defaults on insert.
        let created = store
            .create(
                &tenant_a,
                &telegram_create_params("token-default-transport"),
            )
            .await
            .expect("create");
        let id = created.record.id.clone();
        assert_eq!(
            created.record.transport, "long_poll",
            "transport column must default to long_poll"
        );
        assert!(created.record.webhook_secret.is_none());
        assert!(created.record.webhook_url.is_none());
        assert!(!created.record.production);

        // Explicit transport=webhook on update + populate secret/url.
        let updated = store
            .update(
                &tenant_a,
                &id,
                &ChannelUpdate {
                    transport: Some("webhook".to_string()),
                    webhook_secret: Some(Some("abcd1234".to_string())),
                    webhook_url: Some(Some("https://example.test/wh".to_string())),
                    production: Some(true),
                    ..Default::default()
                },
            )
            .await
            .expect("update");
        assert_eq!(updated.record.transport, "webhook");
        assert_eq!(updated.record.webhook_secret.as_deref(), Some("abcd1234"));
        assert_eq!(
            updated.record.webhook_url.as_deref(),
            Some("https://example.test/wh")
        );
        assert!(updated.record.production, "production flag must round-trip");

        // Re-fetch via get() to confirm the persisted row matches.
        let fetched = store.get(&tenant_a, &id).await.unwrap().expect("get");
        assert_eq!(fetched.record.transport, "webhook");
        assert_eq!(fetched.record.webhook_secret.as_deref(), Some("abcd1234"));
        assert_eq!(
            fetched.record.webhook_url.as_deref(),
            Some("https://example.test/wh")
        );
        assert!(fetched.record.production);

        // Flip back to long_poll, NULL the URL, keep the secret.
        let flipped = store
            .update(
                &tenant_a,
                &id,
                &ChannelUpdate {
                    transport: Some("long_poll".to_string()),
                    webhook_url: Some(None),
                    ..Default::default()
                },
            )
            .await
            .expect("flip update");
        assert_eq!(flipped.record.transport, "long_poll");
        assert!(
            flipped.record.webhook_url.is_none(),
            "webhook_url must be NULLed on flip back"
        );
        assert_eq!(
            flipped.record.webhook_secret.as_deref(),
            Some("abcd1234"),
            "secret must be preserved on flip back (cheap re-flip)"
        );

        // Cross-tenant lookup by webhook secret round-trips, including
        // returning the right org_id even when the caller has no
        // tenant context of their own.
        store
            .update(
                &tenant_a,
                &id,
                &ChannelUpdate {
                    transport: Some("webhook".to_string()),
                    webhook_url: Some(Some("https://example.test/wh".to_string())),
                    ..Default::default()
                },
            )
            .await
            .expect("re-flip to webhook");
        let by_secret = store.find_by_webhook_secret("abcd1234").await.expect("find_by_secret");
        let by_secret = by_secret.expect("must find row by secret");
        assert_eq!(by_secret.id, id);
        assert_eq!(by_secret.org_id, tenant_a.org_id().as_str());
        assert_eq!(by_secret.transport, "webhook");

        // Wrong secret returns None (and doesn't leak which tenants exist).
        assert!(store.find_by_webhook_secret("nope-not-a-real-secret").await.unwrap().is_none());
        // Empty secret returns None without touching the DB.
        assert!(store.find_by_webhook_secret("").await.unwrap().is_none());
    }

    /// `list_for_supervisor` returns only `active` rows, ordered by creation.
    #[tokio::test]
    async fn list_for_supervisor_filters_to_active_rows() {
        let (store, _dek, _db) = fresh_store().await;
        let tenant_a = tenant("44444444-4444-4444-4444-444444444444");
        let tenant_b = tenant("55555555-5555-5555-5555-555555555555");

        let a1 = store
            .create(&tenant_a, &telegram_create_params("token-a1"))
            .await
            .unwrap()
            .record
            .id;
        let _ = store.create(&tenant_a, &telegram_create_params("token-a2")).await.unwrap();
        let _ = store.create(&tenant_b, &telegram_create_params("token-b1")).await.unwrap();

        // Pause one row — supervisor must not see it.
        store
            .update(
                &tenant_a,
                &a1,
                &ChannelUpdate {
                    status: Some("paused".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let supervisor_rows = store.list_for_supervisor().await.unwrap();
        assert_eq!(
            supervisor_rows.len(),
            2,
            "supervisor must see only the two remaining 'active' rows"
        );
        assert!(supervisor_rows.iter().all(|r| r.status == "active"));
    }
    /// specs/State-Persistence.md, "A transaction that will write must write
    /// first": a channel update and a token write each takes the SQLite writer with its first statement, so a
    /// concurrent writer that commits while it waits delays it instead of
    /// failing it with SQLITE_BUSY (a deferred transaction that read first
    /// could not be promoted once that commit landed).
    #[tokio::test(flavor = "multi_thread")]
    async fn update_and_set_token_wait_for_a_concurrent_sqlite_writer() {
        use crate::sqlite_writer::test_support::{file_db, hold_writer, release_later};
        let dir = tempfile::tempdir().expect("temp dir");
        let db = file_db(&dir).await;
        let dek = Arc::new(TenantDataKeyManager::new(
            db.clone(),
            Arc::new(TokenCipher::generate()),
        ));
        let store = DbChannelStore::new(db.clone(), dek);
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let created = store
            .create(
                &tenant_a,
                &telegram_create_params("123456789:secret-token-abcdef"),
            )
            .await
            .expect("create");
        let id = created.record.id.clone();

        let blocker = hold_writer(&db, "CREATE TABLE writer_first_probe (x INTEGER)").await;
        let update = ChannelUpdate {
            status: Some("paused".to_string()),
            ..Default::default()
        };
        let (updated, ()) = tokio::join!(
            store.update(&tenant_a, &id, &update),
            release_later(blocker)
        );
        let updated = updated.unwrap_or_else(|error| {
            panic!("a write-first update must wait for the active writer: {error}")
        });
        assert_eq!(updated.record.status, "paused");

        let blocker = hold_writer(&db, "CREATE TABLE writer_first_probe_2 (x INTEGER)").await;
        let (set, ()) = tokio::join!(
            store.set_token(&tenant_a, &id, Some("987654321:another-token-xyz")),
            release_later(blocker)
        );
        set.unwrap_or_else(|error| {
            panic!("a write-first token write must wait for the active writer: {error}")
        });
    }
}
