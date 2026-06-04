// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 (Telegram-Chat initiative): REST endpoints for the network-
//! agnostic deep-link onboarding flow.
//!
//! Endpoints:
//! - `POST /api/v1/chat/start-tokens` — mint a fresh start token for
//!   the authenticated user on the given `network`.  Response carries a
//!   pre-rendered deep-link URL the WebUI displays directly.
//! - `GET /api/v1/chat/bindings` — list the authed user's bindings.
//!   Supports optional `?network=` and `?tenant_id=` query filters.
//! - `GET /api/v1/chat/bindings/{id}` — fetch one row by primary key.
//! - `DELETE /api/v1/chat/bindings/{id}` — revoke by primary key.
//!
//! All endpoints are tenant-scoped via [`TenantContext`].  The
//! `ah_user_id` claim baked into start tokens is sourced from the
//! request's tenant context.
//!
//! Renamed from `telegram_onboarding.rs` in M6 with the route + body
//! shape changes documented in `External-Conversation-Routing.md`.

use crate::channel_inbound::CHAT_USER_BIND_SCOPE;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    ChatUserBinding, ConversationalChannel, OnboardingStrategy, OrgInstall, StartTokenClaims,
};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Networks the M6 onboarding flow accepts.  Cleanly enumerated so the
/// handler returns a deterministic 400 for unknown values rather than
/// minting a token that can never be used.
const SUPPORTED_NETWORKS: &[&str] = &["telegram"];

/// Request body for `POST /api/v1/chat/start-tokens`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateStartTokenRequest {
    /// Network this token is bound to (`"telegram"`, `"slack"`, ...).
    /// M6 only accepts `"telegram"`.
    pub network: String,
    /// Optional override for the token TTL in seconds.  Capped server-
    /// side at 1 hour to limit replay window.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    /// Optional branded-bot channels row id the token must be consumed
    /// against.  When `Some`, the dispatcher rejects the token if the
    /// inbound `/start` arrives on any other row.  When `None`, the
    /// token routes through the platform bot.
    ///
    /// Validation: when set, the row must exist, be owned by the
    /// caller's tenant, and have a `channel_type` matching the
    /// requested `network`.
    #[serde(default)]
    pub channel_id: Option<String>,
}

/// Response from `POST /api/v1/chat/start-tokens`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateStartTokenResponse {
    /// The raw JWT.
    pub token: String,
    /// Pre-rendered deep-link URL ready for the web UI to display.
    /// Network-specific: Telegram is `t.me/<bot>?start=<token>`.
    pub deep_link: String,
    /// URL that opens an existing private chat with the bot for the
    /// authenticated user.  Used by the WebUI's "Open chat" affordance
    /// post-binding.  Network-specific: Telegram is `t.me/<bot>`.
    pub open_chat_url: String,
    /// Unix-seconds expiry.
    pub expires_at: i64,
}

const MAX_TTL_SECS: i64 = 60 * 60;
const DEFAULT_TTL_SECS: i64 = 15 * 60;

/// `POST /api/v1/chat/start-tokens`.
pub async fn create_start_token(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateStartTokenRequest>,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    // Validate the network.  M6 only ships Telegram; future networks
    // arrive as separate ConversationalChannel implementations and get
    // added to SUPPORTED_NETWORKS at the same time.
    if !SUPPORTED_NETWORKS.contains(&req.network.as_str()) {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: {:?}",
            req.network, SUPPORTED_NETWORKS
        )));
    }

    // M5: when `channel_id` is set, mint a branded-bot-scoped start
    // token; otherwise fall through to the platform-bot path.
    let (api, bot_channel_id) = if let Some(channel_id) = req.channel_id.as_deref() {
        let masked = state
            .channel_store
            .get(&tenant, channel_id)
            .await
            .map_err(|e| ServerError::Internal(format!("channel_store.get: {e}")))?
            .ok_or_else(|| ServerError::NotFound(format!("channel '{channel_id}' not found")))?;
        if masked.record.channel_type != req.network {
            return Err(ServerError::BadRequest(format!(
                "channel '{channel_id}' is type '{}' but request network is '{}'",
                masked.record.channel_type, req.network,
            )));
        }
        if masked.record.purpose.as_deref() == Some("platform") {
            return Err(ServerError::BadRequest(
                "platform-bot channels do not accept tenant-scoped start tokens; \
                 omit `channel_id` to use the shared platform bot"
                    .to_string(),
            ));
        }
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
    let ah_user_id = tenant.tenant_id().as_str().to_string();
    let claims = StartTokenClaims {
        network: req.network.clone(),
        tenant_id: tenant.tenant_id().as_str().to_string(),
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // Render the deep-link via the ConversationalChannel trait so the
    // URL math lives on the per-network adapter rather than baked into
    // the REST layer.  M6 only supports Telegram; future networks add
    // a branch to `render_onboarding_urls`.
    let install = OrgInstall {
        id: claims.bot_channel_id.clone().unwrap_or_else(|| "platform-bot".to_string()),
        channel_type: req.network.clone(),
        bot_handle: bot.username.clone(),
        tenant_id: tenant.tenant_id().as_str().to_string(),
        extra: HashMap::new(),
    };
    let (deep_link, open_chat_url) = render_onboarding_urls(req.network.as_str(), &install, &token)
        .ok_or_else(|| {
            ServerError::Internal(format!(
                "no ConversationalChannel impl for network '{}'",
                req.network
            ))
        })?;

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link,
        open_chat_url,
        expires_at: claims.exp,
    }))
}

/// Per-network rendering of the deep-link and "open chat" URLs.  M6
/// only supports Telegram; future networks add a branch here when
/// their `ConversationalChannel` impl lands.
fn render_onboarding_urls(
    network: &str,
    install: &OrgInstall,
    jwt: &str,
) -> Option<(String, String)> {
    match network {
        "telegram" => {
            // The trait shape doesn't require us to construct a real
            // client — Telegram's URL math is pure-function of
            // (bot_handle, jwt).  Using a throwaway RealTelegramApiClient
            // here is the cleanest way to share the impl with the
            // doctest and prevent drift if the format changes.
            let client = ah_bot_manager::RealTelegramApiClient::new("not-used");
            let strategy = ConversationalChannel::user_onboarding(&client, install, jwt);
            let OnboardingStrategy::DeepLink { url } = strategy else {
                return None;
            };
            let open_chat = ConversationalChannel::open_user_chat_url(&client, install);
            Some((url, open_chat))
        }
        _ => None,
    }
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

/// JSON view of [`ChatUserBinding`] for REST responses.  M6: carries
/// `channel_type`, `platform_user_id`, and `platform_chat_id` (the
/// old M2 shape had `telegram_user_id` / `telegram_chat_id`).
#[derive(Debug, Clone, Serialize)]
pub struct BindingView {
    /// Numeric primary key — use this for `GET` / `DELETE` of single
    /// rows.
    pub id: i64,
    /// Chat platform identifier.
    pub channel_type: String,
    /// Platform-side user id rendered as text.
    pub platform_user_id: String,
    /// Platform-side chat id (the private chat between the user and
    /// the bot).
    pub platform_chat_id: String,
    /// Owning tenant.
    pub tenant_id: String,
    /// AH user id.
    pub ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked, or `None` while active.
    pub revoked_at: Option<String>,
    /// Last time the dispatcher saw inbound traffic.
    pub last_seen_at: Option<String>,
}

impl From<ChatUserBinding> for BindingView {
    fn from(b: ChatUserBinding) -> Self {
        Self {
            id: b.id,
            channel_type: b.channel_type,
            platform_user_id: b.platform_user_id,
            platform_chat_id: b.platform_chat_id,
            tenant_id: b.tenant_id,
            ah_user_id: b.ah_user_id,
            bound_at: b.bound_at,
            revoked_at: b.revoked_at,
            last_seen_at: b.last_seen_at,
        }
    }
}

/// Response from `GET /api/v1/chat/bindings`.
#[derive(Debug, Clone, Serialize)]
pub struct ListBindingsResponse {
    /// The matching bindings in `bound_at` ASC order.
    pub bindings: Vec<BindingView>,
}

/// Query parameters for `GET /api/v1/chat/bindings`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ListBindingsQuery {
    /// Optional channel-type filter (`"telegram"`, `"slack"`, ...).
    #[serde(default)]
    pub network: Option<String>,
    /// Optional tenant filter.  Cross-tenant rows are already excluded
    /// by the ah_user_id scope; this filter is for callers that want
    /// to limit a multi-tenant user's view to one tenant.
    #[serde(default)]
    pub tenant_id: Option<String>,
}

/// `GET /api/v1/chat/bindings`.
pub async fn list_bindings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<ListBindingsQuery>,
) -> Result<Json<ListBindingsResponse>, ServerError> {
    let ah_user_id = tenant.tenant_id().as_str();
    let bindings = state
        .chat_bindings
        .list_for_user(
            ah_user_id,
            query.network.as_deref(),
            query.tenant_id.as_deref(),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("list bindings: {e}")))?;
    Ok(Json(ListBindingsResponse {
        bindings: bindings.into_iter().map(BindingView::from).collect(),
    }))
}

/// `GET /api/v1/chat/bindings/{id}`.
pub async fn get_binding(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<Json<BindingView>, ServerError> {
    let binding = state
        .chat_bindings
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("get binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("binding not found".to_string()));
    };
    if binding.ah_user_id != tenant.tenant_id().as_str() {
        return Err(ServerError::NotFound("binding not found".to_string()));
    }
    Ok(Json(BindingView::from(binding)))
}

/// `DELETE /api/v1/chat/bindings/{id}`.
///
/// Returns 404 when the binding does not belong to the authed user.
pub async fn delete_binding(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    let binding = state
        .chat_bindings
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("get binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("binding not found".to_string()));
    };
    if binding.ah_user_id != tenant.tenant_id().as_str() {
        return Err(ServerError::NotFound("binding not found".to_string()));
    }
    state
        .chat_bindings
        .revoke_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("revoke binding: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}
