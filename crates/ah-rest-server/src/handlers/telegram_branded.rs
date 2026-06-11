// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M5 branded-bot administration REST handlers.
//!
//! M5 of the Telegram-Chat initiative: the team-admin-facing endpoints
//! that wrap the Telegram Bot API admin surface (`setMyName` /
//! `setMyDescription` / `setMyShortDescription` / `setMyCommands` /
//! `setMyDefaultAdministratorRights`) against a tenant-owned branded
//! bot row.
//!
//! Each endpoint is tenant-scoped via [`TenantContext`].  The target
//! row must:
//!  * exist in the caller's tenant,
//!  * be of `channel_type = "telegram"`, and
//!  * have a non-platform `purpose` (platform-bot administration is
//!    an operator concern owned by the deployment, not a tenant API).
//!
//! Bot API limitations: the Telegram Bot API does not expose direct
//! programmatic controls for several "privacy" knobs that a team admin
//! might expect to configure (group-message visibility, inline-query
//! support, group-join policy).  Those are configured by the human
//! talking to @BotFather once at provisioning time.  This module's
//! `PUT /privacy` endpoint therefore wraps the one programmatic
//! privacy-adjacent admin call — `setMyDefaultAdministratorRights` —
//! which controls the default admin permissions the bot requests when
//! added to groups / channels.  See the request type doc comment for
//! the gap discussion.

use crate::ServerResult;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::MaskedChannel;
use ah_local_db::TenantContext;
use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

// =============================================================================
// Request / response types
// =============================================================================

/// Request body for `PUT /api/v1/channels/{id}/profile`.
///
/// All fields optional: any subset can be sent and each present field
/// triggers exactly one Bot API call (`setMyName`, `setMyDescription`,
/// `setMyShortDescription`).
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChannelProfileRequest {
    /// New display name (calls `setMyName`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New long description shown on the bot profile (calls
    /// `setMyDescription`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// New short description shown on the bot profile card (calls
    /// `setMyShortDescription`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_description: Option<String>,
}

/// One slash command entry in the `setMyCommands` payload.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct BotCommandSpec {
    /// Command name without the leading slash (e.g. `"start"`).
    pub command: String,
    /// Human-readable description shown in the Telegram UI.
    pub description: String,
}

/// Request body for `PUT /api/v1/channels/{id}/commands`.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChannelCommandsRequest {
    /// Full replacement list of slash commands.
    #[serde(default)]
    pub commands: Vec<BotCommandSpec>,
}

/// Request body for `PUT /api/v1/channels/{id}/privacy`.
///
/// The Telegram Bot API does **not** expose direct programmatic
/// controls for some of the "privacy" toggles a team admin might wish
/// to set — specifically:
///
/// * `join_groups` (whether the bot can be added to groups at all)
/// * `can_read_all_group_messages` (the so-called "privacy mode")
/// * `supports_inline_queries`
///
/// These are configured via @BotFather at provisioning time and have
/// no Bot API mutator.  We surface them on the request payload as
/// **advisory** fields so the team's UI can record the intent / display
/// it back, but presence of these fields does NOT trigger a Bot API
/// call (there is no Bot API method to call).  The team admin must
/// re-run the corresponding `/setjoingroups`, `/setprivacy`, and
/// `/setinline` commands in @BotFather to mutate them.
///
/// The one privacy-adjacent control that IS programmatically
/// configurable is `setMyDefaultAdministratorRights`, which dictates
/// the default admin permissions the bot requests when added to a
/// group or channel.  That call is wired below.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct ChannelPrivacyRequest {
    /// Default administrator rights (calls
    /// `setMyDefaultAdministratorRights`).
    #[schema(value_type = Object)]
    pub default_administrator_rights: ah_bot_manager::ChatAdministratorRights,
    /// Advisory — see the struct-level doc comment.  No Bot API call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_groups: Option<bool>,
    /// Advisory — see the struct-level doc comment.  No Bot API call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_read_all_group_messages: Option<bool>,
    /// Advisory — see the struct-level doc comment.  No Bot API call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_inline_queries: Option<bool>,
}

/// Generic success response for the branded-bot admin endpoints.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ChannelAdminResponse {
    /// Always `true` when the Bot API call succeeded.
    pub ok: bool,
}

// =============================================================================
// Helpers
// =============================================================================

fn channel_not_found(id: &str) -> ServerError {
    ServerError::NotFound(format!("Channel '{id}' not found"))
}

/// Tenant-scoped row lookup for the branded-bot admin endpoints.
///
/// Reproduces the access-control gates the M5 admin endpoints share:
/// the row must exist in the caller's tenant AND must NOT be a
/// platform-bot row (operator-only concern).
async fn load_branded_bot_row(
    state: &AppState,
    tenant: &TenantContext,
    id: &str,
) -> ServerResult<MaskedChannel> {
    let masked = state
        .channel_store
        .get(tenant, id)
        .await
        .map_err(|e| ServerError::Internal(format!("channel store: {e}")))?
        .ok_or_else(|| channel_not_found(id))?;
    if masked.record.channel_type != "telegram" {
        return Err(ServerError::BadRequest(format!(
            "channel '{id}' is not a telegram channel (type='{}')",
            masked.record.channel_type
        )));
    }
    if masked.record.purpose.as_deref() == Some("platform") {
        return Err(ServerError::Forbidden(
            "platform-bot administration is an operator concern, not a tenant API".to_string(),
        ));
    }
    Ok(masked)
}

/// Resolve the Telegram API client to use for branded-bot
/// administration.  Mirrors the resolution chain used by the M4
/// transport-switch handler.
async fn resolve_branded_api_client(
    state: &AppState,
    tenant: &TenantContext,
    record: &ah_bot_manager::ChannelRecord,
) -> ServerResult<std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>> {
    let row = crate::bot_supervisor::supervisor_row_for_handler(record, &record.id);
    if let Some(resolver) = state.telegram_api_per_row.as_ref() {
        return Ok(resolver.resolve(&row));
    }
    // Production fallback: build a RealTelegramApiClient from the row's
    // bot token.  The platform-bot client is intentionally NOT used
    // here — branded bots own their own credentials.
    let token = state
        .channel_store
        .reveal_token(tenant, &record.id)
        .await
        .map_err(|e| ServerError::Internal(format!("reveal_token: {e}")))?
        .ok_or_else(|| {
            ServerError::BadRequest(format!(
                "channel '{}' has no bot token configured",
                record.id
            ))
        })?;
    Ok(
        std::sync::Arc::new(ah_bot_manager::RealTelegramApiClient::new(token))
            as std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>,
    )
}

// =============================================================================
// Handlers
// =============================================================================

/// `PUT /api/v1/channels/{id}/profile`
///
/// Apply any combination of `setMyName` / `setMyDescription` /
/// `setMyShortDescription` to the branded bot owned by the calling
/// tenant.  Calls are independent: each present field triggers exactly
/// one Bot API call; absent fields are not touched.
#[utoipa::path(
    put,
    path = "/api/v1/channels/{id}/profile",
    params(("id" = String, Path, description = "Channel identifier")),
    request_body = ChannelProfileRequest,
    responses(
        (status = 200, description = "Bot profile updated", body = ChannelAdminResponse),
        (status = 403, description = "Platform-bot administration is operator-only"),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn put_channel_profile(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ChannelProfileRequest>,
) -> ServerResult<Json<ChannelAdminResponse>> {
    let masked = load_branded_bot_row(&state, &tenant_ctx, &id).await?;
    let api = resolve_branded_api_client(&state, &tenant_ctx, &masked.record).await?;

    if let Some(name) = req.name.as_deref() {
        api.set_my_name(name)
            .await
            .map_err(|e| ServerError::Internal(format!("setMyName failed: {e}")))?;
    }
    if let Some(description) = req.description.as_deref() {
        api.set_my_description(description)
            .await
            .map_err(|e| ServerError::Internal(format!("setMyDescription failed: {e}")))?;
    }
    if let Some(short_description) = req.short_description.as_deref() {
        api.set_my_short_description(short_description)
            .await
            .map_err(|e| ServerError::Internal(format!("setMyShortDescription failed: {e}")))?;
    }
    Ok(Json(ChannelAdminResponse { ok: true }))
}

/// `PUT /api/v1/channels/{id}/commands`
///
/// Replace the branded bot's slash-command menu via `setMyCommands`.
#[utoipa::path(
    put,
    path = "/api/v1/channels/{id}/commands",
    params(("id" = String, Path, description = "Channel identifier")),
    request_body = ChannelCommandsRequest,
    responses(
        (status = 200, description = "Bot commands updated", body = ChannelAdminResponse),
        (status = 403, description = "Platform-bot administration is operator-only"),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn put_channel_commands(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ChannelCommandsRequest>,
) -> ServerResult<Json<ChannelAdminResponse>> {
    let masked = load_branded_bot_row(&state, &tenant_ctx, &id).await?;
    let api = resolve_branded_api_client(&state, &tenant_ctx, &masked.record).await?;
    let commands: Vec<(String, String)> =
        req.commands.into_iter().map(|c| (c.command, c.description)).collect();
    api.set_my_commands(&commands)
        .await
        .map_err(|e| ServerError::Internal(format!("setMyCommands failed: {e}")))?;
    Ok(Json(ChannelAdminResponse { ok: true }))
}

/// `PUT /api/v1/channels/{id}/privacy`
///
/// Apply `setMyDefaultAdministratorRights` to the branded bot.  See
/// [`ChannelPrivacyRequest`] for the full discussion of which Bot API
/// privacy controls are and aren't programmatically configurable.
#[utoipa::path(
    put,
    path = "/api/v1/channels/{id}/privacy",
    params(("id" = String, Path, description = "Channel identifier")),
    request_body = ChannelPrivacyRequest,
    responses(
        (status = 200, description = "Bot privacy updated", body = ChannelAdminResponse),
        (status = 403, description = "Platform-bot administration is operator-only"),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn put_channel_privacy(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ChannelPrivacyRequest>,
) -> ServerResult<Json<ChannelAdminResponse>> {
    let masked = load_branded_bot_row(&state, &tenant_ctx, &id).await?;
    let api = resolve_branded_api_client(&state, &tenant_ctx, &masked.record).await?;
    api.set_my_default_administrator_rights(&req.default_administrator_rights)
        .await
        .map_err(|e| {
            ServerError::Internal(format!("setMyDefaultAdministratorRights failed: {e}"))
        })?;
    Ok(Json(ChannelAdminResponse { ok: true }))
}
