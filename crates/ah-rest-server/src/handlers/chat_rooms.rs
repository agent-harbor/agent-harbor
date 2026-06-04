// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M7 (Telegram-Chat initiative) — Slice 1: REST endpoints for the
//! network-agnostic group-room binding flow.
//!
//! Endpoints:
//! - `POST /api/v1/chat/room-tokens` — mint a room-bind JWT (Flow A);
//!   the WebUI hands the token to the user who then runs
//!   `/connect <token>` inside the chat room to establish the binding.
//! - `GET /api/v1/chat/rooms` — list bindings the running tenant can
//!   see, with optional `?network=`, `?workspace_id=`, `?tenant_id=`
//!   filters.
//! - `GET /api/v1/chat/rooms/{id}` — fetch one binding by primary key.
//! - `DELETE /api/v1/chat/rooms/{id}` — revoke by primary key.
//!
//! All endpoints are tenant-scoped via [`TenantContext`].  The
//! `ah_user_id` claim baked into room-tokens is sourced from the
//! request's tenant context.

use crate::channel_inbound::WorkspaceAccessCheck;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CHAT_ROOM_BIND_SCOPE, ChatRoomBinding, ChatRoomBindingListFilter, ConversationalChannel,
    OnboardingStrategy, OrgInstall, StartTokenClaims,
};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Networks the room-token endpoint accepts.  Slack-Chat M3 adds
/// `"slack"` to Telegram's M7 Slice 1 list; the Slack instructions
/// branch does not require a `platform_telegram_client` and uses
/// generic `@AgentHarborBot` text in place of the per-install bot
/// handle (which is per-tenant for Slack and not yet surfaced through
/// the room-token mint endpoint — the user types the handle they see
/// in their channel's member list).
const SUPPORTED_NETWORKS: &[&str] = &["telegram", "slack"];

const MAX_TTL_SECS: i64 = 60 * 60;
const DEFAULT_TTL_SECS: i64 = 15 * 60;

/// Request body for `POST /api/v1/chat/room-tokens`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateRoomTokenRequest {
    /// Network this token is bound to (`"telegram"`, `"slack"`, ...).
    /// M7 only accepts `"telegram"`.
    pub network: String,
    /// Workspace the room will be pinned to.  Required.
    pub workspace_id: String,
    /// Optional tenant override.  When `None`, defaults to the authed
    /// [`TenantContext`]'s tenant id.  When `Some` it must equal the
    /// authed tenant id (cross-tenant room-token mints are rejected
    /// 403).
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// Optional override for the token TTL in seconds.  Capped server-
    /// side at 1 hour to limit replay window.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
}

/// Response from `POST /api/v1/chat/room-tokens`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateRoomTokenResponse {
    /// The raw JWT.
    pub token: String,
    /// Pre-rendered, network-specific instructions the WebUI displays
    /// next to the token.  For Telegram these are
    /// `["Add @<bot> to your Telegram group.", "In the group, send: /connect <token>"]`.
    pub instructions: Vec<String>,
    /// Unix-seconds expiry.
    pub expires_at: i64,
}

/// `POST /api/v1/chat/room-tokens` — Flow A: mint a room-bind JWT.
pub async fn create_room_token(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateRoomTokenRequest>,
) -> Result<Json<CreateRoomTokenResponse>, ServerError> {
    // Validate the network.  M7 only ships Telegram; future networks
    // arrive with their `ConversationalChannel` impls.
    if !SUPPORTED_NETWORKS.contains(&req.network.as_str()) {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: {:?}",
            req.network, SUPPORTED_NETWORKS
        )));
    }

    if req.workspace_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "workspace_id cannot be empty".to_string(),
        ));
    }

    // Tenant scoping: default to the authed tenant, reject cross-
    // tenant mints.  This is a defense-in-depth check; the access
    // helper below would also catch it once Slice 3 lands the real
    // workspace-membership lookup.
    let authed_tenant_id = tenant.tenant_id().as_str().to_string();
    let tenant_id = req.tenant_id.unwrap_or_else(|| authed_tenant_id.clone());
    if tenant_id != authed_tenant_id {
        return Err(ServerError::Forbidden(format!(
            "cannot mint a room-token for tenant '{tenant_id}' from authed tenant '{authed_tenant_id}'"
        )));
    }

    let ah_user_id = authed_tenant_id.clone();

    // Slice 1 access check: gate on tenant membership only (any tenant
    // member can mint a room-token for any workspace in that tenant).
    // Slice 3 will tighten this to a real workspace-membership lookup
    // when the relevant trait surfaces — see the inline TODO.  We still
    // consult the [`WorkspaceAccessCheck`] hook here so tests can
    // simulate access revocation between mint and consume.
    let access_checker: Arc<dyn WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = access_checker
        .has_access(&tenant_id, &req.workspace_id, &ah_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("workspace access check: {e}")))?;
    if !allowed {
        return Err(ServerError::Forbidden(format!(
            "ah_user '{ah_user_id}' does not have access to workspace '{}'",
            req.workspace_id
        )));
    }
    // TODO(M7 Slice 2/3): replace the tenant-only check above with a
    // real workspace-membership lookup once the relevant trait is in
    // place.  For Slice 1 we deliberately stay coarse-grained — the
    // dispatcher-side re-check at `/connect` consume time is the
    // authoritative gate.

    // Resolve the bot identity for Telegram via getMe so the rendered
    // instructions can name the bot the user must add to the group.
    // Slack instructions don't need a getMe call — the user already
    // knows the bot handle from their workspace's app directory.
    let bot_username = if req.network == "telegram" {
        let Some(api) = state.platform_telegram_client.clone() else {
            return Err(ServerError::NotImplemented(
                "platform Telegram bot is not configured".to_string(),
            ));
        };
        let bot = api
            .get_me()
            .await
            .map_err(|e| ServerError::Internal(format!("getMe on bot failed: {e}")))?;
        bot.username
    } else {
        // Slack: the bot handle is per-install (per-workspace OAuth).
        // We don't surface a network-wide handle here; the WebUI's
        // Slack-specific copy refers to the install's bot handle.
        "AgentHarborBot".to_string()
    };

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: req.network.clone(),
        tenant_id: tenant_id.clone(),
        ah_user_id: ah_user_id.clone(),
        scope: CHAT_ROOM_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(req.workspace_id.clone()),
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("room-token sign failed: {e}")))?;

    // Render the per-network onboarding instructions via the
    // `ConversationalChannel` trait so the URL / command math lives on
    // the per-network adapter.
    let install = OrgInstall {
        id: "platform-bot".to_string(),
        channel_type: req.network.clone(),
        bot_handle: bot_username.clone(),
        tenant_id: tenant_id.clone(),
        extra: HashMap::new(),
    };
    let instructions = render_room_onboarding_instructions(req.network.as_str(), &install, &token)
        .ok_or_else(|| {
            ServerError::Internal(format!(
                "no ConversationalChannel impl for network '{}'",
                req.network
            ))
        })?;

    Ok(Json(CreateRoomTokenResponse {
        token,
        instructions,
        expires_at: claims.exp,
    }))
}

/// Per-network rendering of Flow A room-onboarding instructions.  M7
/// only ships Telegram; the trait's [`OnboardingStrategy`] enum lets
/// per-network adapters return their preferred shape (deep link,
/// OAuth URL, in-room button payload, …).
fn render_room_onboarding_instructions(
    network: &str,
    install: &OrgInstall,
    jwt: &str,
) -> Option<Vec<String>> {
    match network {
        "telegram" => {
            // For room-bind tokens the user already has the JWT in the
            // WebUI; the onboarding instructions are a literal pair
            // of steps rather than a deep link.  We still consult the
            // `ConversationalChannel` impl to discover the bot handle
            // format the network uses.
            let client = ah_bot_manager::RealTelegramApiClient::new("not-used");
            // user_onboarding gives us the deep-link form; we don't use
            // it for room binding, but reaching for the trait is the
            // simplest way to avoid drift if the rendering format ever
            // changes.  Verify it returns a DeepLink (Telegram's only
            // strategy in M7).
            let strategy = ConversationalChannel::user_onboarding(&client, install, jwt);
            if !matches!(strategy, OnboardingStrategy::DeepLink { .. }) {
                return None;
            }
            let bot_handle = install.bot_handle.trim();
            let bot_mention = if bot_handle.starts_with('@') || bot_handle.is_empty() {
                bot_handle.to_string()
            } else {
                format!("@{bot_handle}")
            };
            Some(vec![
                format!("Add {bot_mention} to your Telegram group."),
                format!("In the group, send: /connect {jwt}"),
            ])
        }
        "slack" => {
            // Slack-Chat M3: render `@<bot>` plus the `/connect`
            // command.  The bot handle defaults to `@AgentHarborBot`
            // when the install-specific handle wasn't propagated in.
            let bot_handle = install.bot_handle.trim();
            let bot_mention = if bot_handle.starts_with('@') || bot_handle.is_empty() {
                if bot_handle.is_empty() {
                    "@AgentHarborBot".to_string()
                } else {
                    bot_handle.to_string()
                }
            } else {
                format!("@{bot_handle}")
            };
            Some(vec![
                format!("Invite {bot_mention} to your Slack channel."),
                format!("In the channel, run: /connect {jwt}"),
            ])
        }
        _ => None,
    }
}

/// JSON view of [`ChatRoomBinding`] for REST responses.
#[derive(Debug, Clone, Serialize)]
pub struct RoomView {
    /// Numeric primary key — use this for `GET` / `DELETE` of single
    /// rows.
    pub id: i64,
    /// Chat platform identifier.
    pub channel_type: String,
    /// Platform-side chat id.
    pub platform_chat_id: String,
    /// Owning tenant.
    pub tenant_id: String,
    /// Workspace the room is pinned to.
    pub workspace_id: String,
    /// AH user id who authorized the binding.
    pub bound_by_ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked, or `None` while active.
    pub revoked_at: Option<String>,
}

impl From<ChatRoomBinding> for RoomView {
    fn from(b: ChatRoomBinding) -> Self {
        Self {
            id: b.id,
            channel_type: b.channel_type,
            platform_chat_id: b.platform_chat_id,
            tenant_id: b.tenant_id,
            workspace_id: b.workspace_id,
            bound_by_ah_user_id: b.bound_by_ah_user_id,
            bound_at: b.bound_at,
            revoked_at: b.revoked_at,
        }
    }
}

/// Response from `GET /api/v1/chat/rooms`.
#[derive(Debug, Clone, Serialize)]
pub struct ListRoomsResponse {
    /// The matching room bindings.
    pub rooms: Vec<RoomView>,
}

/// Query parameters for `GET /api/v1/chat/rooms`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ListRoomsQuery {
    /// Optional channel-type filter (`"telegram"`, `"slack"`, ...).
    #[serde(default)]
    pub network: Option<String>,
    /// Optional workspace filter (return rooms pinned to this workspace).
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Optional tenant filter.  Defaults to the authed tenant's view —
    /// when set, must equal the authed tenant id.
    #[serde(default)]
    pub tenant_id: Option<String>,
}

/// `GET /api/v1/chat/rooms`.
pub async fn list_rooms(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<ListRoomsQuery>,
) -> Result<Json<ListRoomsResponse>, ServerError> {
    let authed_tenant_id = tenant.tenant_id().as_str().to_string();
    // The privacy model: the running tenant can only see their own
    // rooms.  An explicit `tenant_id` query param must match the
    // authed tenant; otherwise we substitute the authed tenant so the
    // caller can't probe foreign-tenant data.
    let tenant_filter = match query.tenant_id.as_deref() {
        Some(other) if other != authed_tenant_id => {
            return Err(ServerError::Forbidden(format!(
                "cannot list rooms for tenant '{other}' from authed tenant '{authed_tenant_id}'"
            )));
        }
        _ => Some(authed_tenant_id.clone()),
    };

    let filter = ChatRoomBindingListFilter {
        ah_user_id: None,
        channel_type: query.network,
        tenant_id: tenant_filter,
        workspace_id: query.workspace_id,
    };
    let rooms = state
        .chat_room_bindings
        .list(filter)
        .await
        .map_err(|e| ServerError::Internal(format!("list room bindings: {e}")))?;
    Ok(Json(ListRoomsResponse {
        rooms: rooms.into_iter().map(RoomView::from).collect(),
    }))
}

/// `GET /api/v1/chat/rooms/{id}`.
pub async fn get_room(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<Json<RoomView>, ServerError> {
    let binding = state
        .chat_room_bindings
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("get room binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("room binding not found".to_string()));
    };
    // Privacy preservation matching the M2 pattern: cross-tenant rows
    // are surfaced as 404, not 403, so the caller cannot probe row ids.
    if binding.tenant_id != tenant.tenant_id().as_str() {
        return Err(ServerError::NotFound("room binding not found".to_string()));
    }
    Ok(Json(RoomView::from(binding)))
}

/// `DELETE /api/v1/chat/rooms/{id}` — revoke.
pub async fn delete_room(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    let binding = state
        .chat_room_bindings
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("get room binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("room binding not found".to_string()));
    };
    if binding.tenant_id != tenant.tenant_id().as_str() {
        return Err(ServerError::NotFound("room binding not found".to_string()));
    }
    state
        .chat_room_bindings
        .revoke_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("revoke room binding: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}
