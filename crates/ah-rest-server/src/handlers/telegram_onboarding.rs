// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M2 (Telegram-Chat initiative): REST endpoints for the deep-link
//! onboarding flow.
//!
//! Endpoints:
//! - `POST /api/v1/telegram/start-tokens` — mint a fresh start token for
//!   the authenticated user.  Response carries the `t.me/<bot>?start=<token>`
//!   URL the web UI renders directly.
//! - `GET /api/v1/telegram/bindings` — list the authed user's bindings.
//! - `DELETE /api/v1/telegram/bindings/{telegram_user_id}` — revoke.
//!   Revoked bindings stop routing immediately (no caching layer).
//!
//! All endpoints are tenant-scoped via [`TenantContext`].  The
//! `ah_user_id` claim baked into start tokens is sourced from the
//! request's tenant context.

use crate::channel_inbound::TELEGRAM_START_TOKEN_SCOPE;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{StartTokenClaims, TelegramUserBinding};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

/// Request body for `POST /api/v1/telegram/start-tokens`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct CreateStartTokenRequest {
    /// Optional override for the token TTL in seconds.  Capped server-
    /// side at 1 hour to limit replay window.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    /// M5: optional branded-bot channels row id the token must be
    /// consumed against.  When `Some`, the dispatcher rejects the
    /// token if the inbound `/start` arrives on any other row.  When
    /// `None`, the token routes through the platform bot (M2 default).
    ///
    /// Validation: when set, the row must exist, be owned by the
    /// caller's tenant, and have a non-platform purpose (i.e. a
    /// branded bot).  Any of those checks failing returns 400 / 404.
    #[serde(default)]
    pub channel_id: Option<String>,
}

/// Response from `POST /api/v1/telegram/start-tokens`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateStartTokenResponse {
    /// The raw JWT.
    pub token: String,
    /// Pre-rendered `t.me/<bot>?start=<token>` URL ready for the web UI.
    pub deep_link: String,
    /// Telegram bot username (e.g. `AgentHarborBot`).
    pub bot_username: String,
    /// Unix-seconds expiry.
    pub expires_at: i64,
}

const MAX_TTL_SECS: i64 = 60 * 60;
const DEFAULT_TTL_SECS: i64 = 15 * 60;

/// `POST /api/v1/telegram/start-tokens`.
pub async fn create_start_token(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateStartTokenRequest>,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    // M5: when `channel_id` is set, mint a branded-bot-scoped start
    // token; otherwise fall through to the M2 platform-bot path.
    let (api, bot_channel_id) = if let Some(channel_id) = req.channel_id.as_deref() {
        let masked = state
            .channel_store
            .get(&tenant, channel_id)
            .await
            .map_err(|e| ServerError::Internal(format!("channel_store.get: {e}")))?
            .ok_or_else(|| ServerError::NotFound(format!("channel '{channel_id}' not found")))?;
        if masked.record.channel_type != "telegram" {
            return Err(ServerError::BadRequest(format!(
                "channel '{channel_id}' is not a telegram channel"
            )));
        }
        if masked.record.purpose.as_deref() == Some("platform") {
            return Err(ServerError::BadRequest(
                "platform-bot channels do not accept tenant-scoped start tokens; \
                 omit `channel_id` to use the shared platform bot"
                    .to_string(),
            ));
        }
        // Resolve the API client used to fetch the bot username for
        // the deep link.  Tests inject a per-row resolver; production
        // would build a RealTelegramApiClient from the row's token.
        let row = crate::bot_supervisor::supervisor_row_for_handler(&masked.record, channel_id);
        let api = resolve_row_api_client(&state, &tenant, &row).await?;
        (api, Some(channel_id.to_string()))
    } else {
        let Some(api) = state.platform_telegram_client.clone() else {
            return Err(ServerError::NotImplemented(
                "platform Telegram bot is not configured".to_string(),
            ));
        };
        (api, None)
    };

    let bot = api
        .get_me()
        .await
        .map_err(|e| ServerError::Internal(format!("getMe on bot failed: {e}")))?;

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    // The authenticated user id: derive from the TenantContext — the
    // single-user mode default is "default-user".  Multi-tenant
    // deployments would carry the user id on `TenantContext` or via a
    // separate auth extractor; until that lands we use the tenant id
    // itself as a stable per-user identifier (each platform user gets
    // its own tenant in M1 single-user, and in M3+ this becomes a JWT
    // sub claim).
    let ah_user_id = tenant.tenant_id().as_str().to_string();
    let claims = StartTokenClaims {
        tenant_id: tenant.tenant_id().as_str().to_string(),
        ah_user_id,
        scope: TELEGRAM_START_TOKEN_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    Ok(Json(CreateStartTokenResponse {
        deep_link: format!("https://t.me/{}?start={}", bot.username, token),
        bot_username: bot.username,
        token,
        expires_at: claims.exp,
    }))
}

/// Resolve the Telegram API client to use for branded-bot administration.
///
/// Mirrors the resolution chain used by the supervisor's per-bot worker
/// and the M4 transport-switch handler: per-row resolver (tests) →
/// platform-bot client (rare fallback) → real client built from the
/// row's revealed token (production).
async fn resolve_row_api_client(
    state: &AppState,
    tenant: &TenantContext,
    row: &ah_bot_manager::SupervisorChannelRow,
) -> Result<std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>, ServerError> {
    if let Some(resolver) = state.telegram_api_per_row.as_ref() {
        return Ok(resolver.resolve(row));
    }
    if let Some(api) = state.platform_telegram_client.clone() {
        return Ok(api);
    }
    let token = state
        .channel_store
        .reveal_token(tenant, &row.id)
        .await
        .map_err(|e| ServerError::Internal(format!("reveal_token: {e}")))?
        .ok_or_else(|| {
            ServerError::BadRequest(format!("channel '{}' has no bot token configured", row.id))
        })?;
    Ok(
        std::sync::Arc::new(ah_bot_manager::RealTelegramApiClient::new(token))
            as std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>,
    )
}

/// JSON view of [`TelegramUserBinding`] for REST responses.
#[derive(Debug, Clone, Serialize)]
pub struct BindingView {
    pub telegram_user_id: String,
    pub telegram_chat_id: String,
    pub tenant_id: String,
    pub ah_user_id: String,
    pub bound_at: String,
    pub revoked_at: Option<String>,
    pub last_seen_at: Option<String>,
}

impl From<TelegramUserBinding> for BindingView {
    fn from(b: TelegramUserBinding) -> Self {
        Self {
            telegram_user_id: b.telegram_user_id,
            telegram_chat_id: b.telegram_chat_id,
            tenant_id: b.tenant_id,
            ah_user_id: b.ah_user_id,
            bound_at: b.bound_at,
            revoked_at: b.revoked_at,
            last_seen_at: b.last_seen_at,
        }
    }
}

/// Response from `GET /api/v1/telegram/bindings`.
#[derive(Debug, Clone, Serialize)]
pub struct ListBindingsResponse {
    pub bindings: Vec<BindingView>,
}

/// `GET /api/v1/telegram/bindings`.
pub async fn list_bindings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
) -> Result<Json<ListBindingsResponse>, ServerError> {
    let ah_user_id = tenant.tenant_id().as_str();
    let bindings = state
        .telegram_bindings
        .list_for_user(ah_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list bindings: {e}")))?;
    Ok(Json(ListBindingsResponse {
        bindings: bindings.into_iter().map(BindingView::from).collect(),
    }))
}

/// `DELETE /api/v1/telegram/bindings/{telegram_user_id}`.
///
/// Returns 404 when the binding does not belong to the authed user.
pub async fn delete_binding(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(telegram_user_id): Path<String>,
) -> Result<StatusCode, ServerError> {
    let binding = state
        .telegram_bindings
        .get(&telegram_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("get binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("binding not found".to_string()));
    };
    if binding.ah_user_id != tenant.tenant_id().as_str() {
        // Hide cross-tenant existence as 404.
        return Err(ServerError::NotFound("binding not found".to_string()));
    }
    state
        .telegram_bindings
        .revoke(&telegram_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("revoke binding: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}
