// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager Agent communication-channel REST handlers.
//!
//! Backs the `ah manager channels …` CLI and the WebUI's "Manager →
//! Channels" page.  Reads and writes go through the M1 DB-backed
//! [`ah_bot_manager::ChannelStore`] — there is no filesystem registry
//! left.  Tokens are encrypted at rest under the per-tenant DEK and the
//! masked form is returned to API callers; `reveal_token` is intentionally
//! not exposed over HTTP (only the per-bot supervisor inside the server
//! process consumes plaintext).

use crate::ServerResult;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    ChannelChangeEvent, ChannelStoreError, ChannelUpdate as StoreChannelUpdate,
    CreateChannelParams, MaskedChannel, SupervisorChannelRow,
};
use ah_core::communication::{ChannelMessage, MessageId, Urgency};
use ah_local_db::TenantContext;
use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use utoipa::ToSchema;

/// `config` map key under which a Telegram channel's
/// `X-Telegram-Bot-Api-Secret-Token` value is stored.  Set when the
/// transport flips to `webhook`; read by the inbound webhook handler to
/// authenticate each delivery.  Stored in the non-sensitive `config`
/// map (it is a verification secret, not a credential that grants API
/// access) so no schema migration is required.
pub const TELEGRAM_SECRET_TOKEN_KEY: &str = "telegram_secret_token";

// =============================================================================
// Response / request types
// =============================================================================

/// Manager status response.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ManagerStatusResponse {
    /// Whether the manager agent is online.
    pub online: bool,
    /// Number of channels registered for the current tenant.
    pub channels_count: usize,
    /// Whether the evaluation scheduler runs, and why not.
    pub evaluation: crate::evaluation_scheduler::EvaluationStatus,
    /// The organization the Manager runs for: the caller's.
    #[serde(default)]
    pub tenant: String,
    /// The executor an unpinned Manager session runs on (`manager.executor`);
    /// absent when the standard selection decides
    /// (`specs/Manager-Agent.md` FM-AREQ51).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
}

/// A channel entry returned to the client (credentials masked).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ChannelResponse {
    /// Stable id.
    pub id: String,
    /// Channel type.
    pub channel_type: String,
    /// Channel-specific config (non-sensitive keys verbatim, secrets masked).
    pub config: HashMap<String, String>,
    /// RFC3339 registration timestamp.
    pub registered_at: String,
}

/// Request body for creating / updating a channel.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChannelRequest {
    /// Channel type (`"telegram"`, `"slack"`, `"email"`).
    pub channel_type: String,
    /// Channel-specific config (may include `bot_token`, `chat_id`,
    /// `agent`, `workspace`, `model`, …).
    #[serde(default)]
    pub config: HashMap<String, String>,
}

/// Response after sending a test message.
#[derive(Debug, Serialize, ToSchema)]
pub struct TestMessageResponse {
    /// Whether the test message was delivered.
    pub success: bool,
    /// The router-assigned message id on success.
    pub message_id: Option<String>,
    /// Optional error string on failure.
    pub error: Option<String>,
}

// =============================================================================
// Helpers
// =============================================================================

fn channel_not_found(id: &str) -> ServerError {
    ServerError::NotFound(format!("Channel '{id}' not found"))
}

fn map_store_error(id_for_not_found: Option<&str>, err: ChannelStoreError) -> ServerError {
    match err {
        ChannelStoreError::NotFound(id) => {
            ServerError::NotFound(format!("Channel '{id}' not found"))
        }
        ChannelStoreError::Manager(inner) => {
            // Distinguish the "channel id is malformed / empty" class
            // from operational errors so the surface is at least a bit
            // diagnostic in tests.
            if let Some(id) = id_for_not_found {
                tracing::warn!(channel_id = %id, error = %inner, "channel store error");
            } else {
                tracing::warn!(error = %inner, "channel store error");
            }
            ServerError::Internal(format!("channel store error: {inner}"))
        }
    }
}

fn channel_response_from_masked(masked: MaskedChannel) -> ChannelResponse {
    let mut config = masked.record.config;
    // Promote the dedicated columns into the config map so the existing
    // CLI / WebUI shapes (which read `chat_id`, `agent`, `workspace`,
    // `model` from `config`) keep working.
    if let Some(chat_id) = masked.record.chat_id {
        config.insert("chat_id".to_string(), chat_id);
    }
    if let Some(agent) = masked.record.agent {
        config.insert("agent".to_string(), agent);
    }
    if let Some(workspace) = masked.record.workspace_path {
        config.insert("workspace".to_string(), workspace);
    }
    if let Some(model) = masked.record.model {
        config.insert("model".to_string(), model);
    }
    if let Some(purpose) = masked.record.purpose {
        config.insert("purpose".to_string(), purpose);
    }
    if !masked.token_masked.is_empty() {
        // Surface the masked token under the channel-conventional key.
        let key = match masked.record.channel_type.as_str() {
            "telegram" | "slack" => "bot_token",
            "email" => "smtp_pass",
            _ => "token",
        };
        config.insert(key.to_string(), masked.token_masked);
    }
    ChannelResponse {
        id: masked.record.id,
        channel_type: masked.record.channel_type,
        config,
        registered_at: masked.record.created_at,
    }
}

fn create_params_from_request(req: ChannelRequest) -> CreateChannelParams {
    let ChannelRequest {
        channel_type,
        mut config,
    } = req;
    // Extract the dedicated columns from the config map.
    let chat_id = config.remove("chat_id");
    let agent = config.remove("agent");
    let workspace_path = config.remove("workspace");
    let model = config.remove("model");
    let purpose = config.remove("purpose");
    let transport = config.remove("transport");
    let production = config
        .remove("production")
        .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
        .unwrap_or(false);
    let token = extract_token(&channel_type, &mut config);
    CreateChannelParams {
        id: None,
        channel_type,
        chat_id,
        purpose,
        token,
        agent,
        workspace_path,
        model,
        config,
        transport,
        production,
    }
}

fn update_payload_from_request(req: ChannelRequest) -> (StoreChannelUpdate, Option<String>) {
    let ChannelRequest {
        channel_type,
        mut config,
    } = req;
    let chat_id = config.remove("chat_id").map(Some);
    let agent = config.remove("agent").map(Some);
    let workspace_path = config.remove("workspace").map(Some);
    let model = config.remove("model").map(Some);
    let purpose = config.remove("purpose").map(Some);
    let status = config.remove("status");
    let transport = config.remove("transport");
    let production =
        config.remove("production").map(|v| v.eq_ignore_ascii_case("true") || v == "1");
    let channel_type_opt = if channel_type.is_empty() {
        None
    } else {
        Some(channel_type.clone())
    };
    // The PATCH body's `config` map is merged into the existing config;
    // dedicated columns above are handled separately.
    let token = extract_token(&channel_type, &mut config);
    let update = StoreChannelUpdate {
        channel_type: channel_type_opt,
        chat_id,
        purpose,
        status,
        agent,
        workspace_path,
        model,
        config_merge: config,
        transport,
        webhook_secret: None,
        webhook_url: None,
        production,
    };
    (update, token)
}

/// Pull the channel's secret out of the loose config map so it can flow
/// through the dedicated [`ChannelStore::set_token`] path.
fn extract_token(channel_type: &str, config: &mut HashMap<String, String>) -> Option<String> {
    let key = match channel_type {
        "telegram" | "slack" => "bot_token",
        "email" => "smtp_pass",
        _ => "token",
    };
    config.remove(key)
}

// =============================================================================
// Handlers
// =============================================================================

/// `GET /api/v1/manager/status`
///
/// Returns whether the manager agent is online, how many channels are
/// registered for the current tenant, and whether the evaluation scheduler
/// runs (and why not).
#[utoipa::path(
    get,
    path = "/api/v1/manager/status",
    responses(
        (status = 200, description = "Manager status", body = ManagerStatusResponse)
    )
)]
pub async fn get_status(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<ManagerStatusResponse>> {
    let channels = state
        .channel_store
        .list(&tenant_ctx)
        .await
        .map_err(|e| map_store_error(None, e))?;
    // The caller's own Manager, installed now when the tenant has none yet.
    let tenant = tenant_ctx.org_id().as_str();
    crate::manager_fresh_spawn::ensure_installed(&state, tenant).await;
    Ok(Json(ManagerStatusResponse {
        online: true,
        channels_count: channels.len(),
        evaluation: crate::evaluation_scheduler::evaluation_status(
            &crate::manager_fresh_spawn::state_of_tenant(&state, tenant),
        ),
        tenant: tenant.to_string(),
        executor: state.config.manager_executor.clone(),
    }))
}

/// `GET /api/v1/manager/channels`
///
/// Lists all registered communication channels with sensitive credentials
/// masked.
#[utoipa::path(
    get,
    path = "/api/v1/manager/channels",
    responses(
        (status = 200, description = "List of registered channels", body = Vec<ChannelResponse>)
    )
)]
pub async fn list_channels(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<Vec<ChannelResponse>>> {
    let masked = state
        .channel_store
        .list(&tenant_ctx)
        .await
        .map_err(|e| map_store_error(None, e))?;
    let resp: Vec<ChannelResponse> = masked.into_iter().map(channel_response_from_masked).collect();
    Ok(Json(resp))
}

/// `POST /api/v1/manager/channels`
///
/// Register a new communication channel.  The request's plaintext token
/// is extracted from the `config` map, encrypted under the tenant DEK,
/// and persisted in `channel_secrets`; the response carries only the
/// masked form.
#[utoipa::path(
    post,
    path = "/api/v1/manager/channels",
    request_body = ChannelRequest,
    responses(
        (status = 200, description = "Channel registered", body = ChannelResponse)
    )
)]
pub async fn create_channel(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<ChannelRequest>,
) -> ServerResult<Json<ChannelResponse>> {
    if request.channel_type.is_empty() {
        return Err(ServerError::BadRequest(
            "channel_type is required".to_string(),
        ));
    }
    let params = create_params_from_request(request);

    // M5: enforce the per-tenant branded-bot quota.  A branded bot is a
    // `telegram` row whose `purpose != "platform"`.  Platform bots
    // (purpose = "platform") are operator-provisioned and excluded
    // from the cap.
    let is_branded_telegram =
        params.channel_type == "telegram" && params.purpose.as_deref() != Some("platform");
    if is_branded_telegram {
        let cap = state.config.max_branded_bots_per_tenant;
        let current = state
            .channel_store
            .count_branded_bots_for_tenant(&tenant_ctx)
            .await
            .map_err(|e| map_store_error(None, e))?;
        if current >= cap {
            return Err(ServerError::TooManyRequests(format!(
                "branded-bot quota exhausted: tenant already has {current} branded \
                 telegram bots (cap is {cap}). Delete an existing bot before \
                 adding another, or ask an operator to raise \
                 ServerConfig::max_branded_bots_per_tenant."
            )));
        }
    }

    let created = state
        .channel_store
        .create(&tenant_ctx, &params)
        .await
        .map_err(|e| map_store_error(None, e))?;
    Ok(Json(channel_response_from_masked(created)))
}

/// `GET /api/v1/manager/channels/:id`
///
/// Get details for a specific channel.
#[utoipa::path(
    get,
    path = "/api/v1/manager/channels/{id}",
    params(("id" = String, Path, description = "Channel identifier")),
    responses(
        (status = 200, description = "Channel details", body = ChannelResponse),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn get_channel(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ChannelResponse>> {
    let masked = state
        .channel_store
        .get(&tenant_ctx, &id)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?
        .ok_or_else(|| channel_not_found(&id))?;
    Ok(Json(channel_response_from_masked(masked)))
}

/// `PATCH /api/v1/manager/channels/:id`
///
/// Update an existing channel.  The request's `config` is **merge-applied**
/// (non-mentioned keys are preserved).  A `bot_token`/`smtp_pass` value in
/// the request overwrites the encrypted secret.
#[utoipa::path(
    patch,
    path = "/api/v1/manager/channels/{id}",
    params(("id" = String, Path, description = "Channel identifier")),
    request_body = ChannelRequest,
    responses(
        (status = 200, description = "Channel updated", body = ChannelResponse),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn update_channel(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ChannelRequest>,
) -> ServerResult<Json<ChannelResponse>> {
    let (mut update, token) = update_payload_from_request(request);

    // Snapshot the row BEFORE we apply changes so we can detect a
    // transport flip and call Telegram's setWebhook / deleteWebhook
    // appropriately.
    let pre = state
        .channel_store
        .get(&tenant_ctx, &id)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?
        .ok_or_else(|| channel_not_found(&id))?;

    // M4 transport flip: detect whether the PATCH is asking to change
    // transport, and if so:
    //   - to `webhook`: generate a fresh secret (if none persisted yet),
    //     compute the public URL, call setWebhook, and stamp both
    //     columns in the update payload.
    //   - to `long_poll`: call deleteWebhook and NULL the webhook_url
    //     column.
    let mut transport_flip: Option<TransportFlip> = None;
    if let Some(new_transport) = update.transport.clone() {
        let prev_transport = pre.record.transport.clone();
        if new_transport != prev_transport && pre.record.channel_type == "telegram" {
            transport_flip = Some(
                handle_transport_flip(
                    &state,
                    &tenant_ctx,
                    &pre.record.id,
                    &pre.record,
                    &new_transport,
                    &mut update,
                )
                .await?,
            );
        }
    }

    let updated = state
        .channel_store
        .update(&tenant_ctx, &id, &update)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?;
    if let Some(plaintext) = token {
        state
            .channel_store
            .set_token(&tenant_ctx, &id, Some(plaintext.as_str()))
            .await
            .map_err(|e| map_store_error(Some(&id), e))?;
    }

    // After the row is persisted, publish the supervisor event that
    // tells the running worker to respawn under the new transport.
    if let Some(flip) = transport_flip {
        let event = ChannelChangeEvent::StatusChanged {
            channel_id: pre.record.id.clone(),
            new_status: updated.record.status.clone(),
        };
        // Best-effort publish; the backstop poller catches anything
        // dropped on the broadcast queue.
        let _ = state.channel_change_notifier.publish(event).await;
        tracing::info!(
            channel_id = %pre.record.id,
            new_transport = %flip.new_transport,
            "channel transport flipped"
        );
    }

    // Re-fetch so the response includes the freshly-masked token.
    let refreshed = state
        .channel_store
        .get(&tenant_ctx, &id)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?
        .unwrap_or(updated);
    Ok(Json(channel_response_from_masked(refreshed)))
}

/// Records that a transport flip was applied so the PATCH handler can
/// publish the supervisor event after the row commit succeeds.
struct TransportFlip {
    new_transport: String,
}

/// Apply the side effects of a transport flip:
///   - For `→ webhook`: mint a secret if absent, compute the public
///     URL, call `setWebhook` on the appropriate API client, and stamp
///     `webhook_secret` + `webhook_url` into `update` so the persisted
///     row reflects the configured state.
///   - For `→ long_poll`: call `deleteWebhook`, then stamp
///     `webhook_url = None` into `update`.  The secret is kept (it
///     would let the operator flip back to webhook reusing the same
///     URL Telegram already knows about, if it hasn't been forgotten).
async fn handle_transport_flip(
    state: &AppState,
    _tenant_ctx: &TenantContext,
    channel_id: &str,
    pre_record: &ah_bot_manager::ChannelRecord,
    new_transport: &str,
    update: &mut StoreChannelUpdate,
) -> Result<TransportFlip, ServerError> {
    // Resolve the API client we'll call setWebhook / deleteWebhook on.
    // Tests inject a per-row mock via state.telegram_api_per_row; in
    // production the supervisor builds a real client from the row's
    // token at worker spawn time and the REST handler builds its own
    // here.  We use the platform-bot override as a last-resort fallback
    // for the shared-bot case.
    let row_for_resolver = supervisor_row_from_record(channel_id, pre_record);
    let api = if let Some(resolver) = state.telegram_api_per_row.as_ref() {
        resolver.resolve(&row_for_resolver)
    } else if let Some(api) = state.platform_telegram_client.clone() {
        api
    } else {
        return Err(ServerError::Internal(
            "transport flip requires a Telegram API client (telegram_api_per_row or platform_telegram_client)".to_string(),
        ));
    };

    match new_transport {
        "webhook" => {
            // Reuse an existing secret if the row already has one
            // (operator may have flipped to long_poll then back).
            // Otherwise mint a fresh 32-hex-char value.
            let secret = pre_record.webhook_secret.clone().unwrap_or_else(generate_webhook_secret);
            let url = state.config.public_url_for_webhook(&secret).ok_or_else(|| {
                ServerError::BadRequest(
                    "cannot flip transport to webhook: ServerConfig.public_base_url is unset"
                        .to_string(),
                )
            })?;
            // Mint (or reuse) Telegram's `X-Telegram-Bot-Api-Secret-Token`
            // value.  Unlike the URL-path secret, this is never exposed by
            // a TLS-terminating proxy or access log, so the inbound handler
            // uses it as the real authentication of each delivery body.
            let secret_token = pre_record
                .config
                .get(TELEGRAM_SECRET_TOKEN_KEY)
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(generate_webhook_secret);
            api.set_webhook(&url, Some(&secret_token))
                .await
                .map_err(|e| ServerError::Internal(format!("setWebhook failed: {e}")))?;
            update.webhook_secret = Some(Some(secret));
            update.webhook_url = Some(Some(url));
            update.config_merge.insert(TELEGRAM_SECRET_TOKEN_KEY.to_string(), secret_token);
        }
        "long_poll" => {
            api.delete_webhook()
                .await
                .map_err(|e| ServerError::Internal(format!("deleteWebhook failed: {e}")))?;
            // Keep the secret so re-flipping back is cheap; only NULL
            // the URL.
            update.webhook_url = Some(None);
        }
        other => {
            return Err(ServerError::BadRequest(format!(
                "invalid transport value: {other:?}"
            )));
        }
    }
    Ok(TransportFlip {
        new_transport: new_transport.to_string(),
    })
}

fn supervisor_row_from_record(
    channel_id: &str,
    rec: &ah_bot_manager::ChannelRecord,
) -> SupervisorChannelRow {
    SupervisorChannelRow {
        id: channel_id.to_string(),
        org_id: String::new(), // resolver is not allowed to leak across tenants in tests; the row id is what indexes the per-row map
        channel_type: rec.channel_type.clone(),
        chat_id: rec.chat_id.clone(),
        purpose: rec.purpose.clone(),
        status: rec.status.clone(),
        agent: rec.agent.clone(),
        workspace_path: rec.workspace_path.clone(),
        model: rec.model.clone(),
        config: rec.config.clone(),
        transport: rec.transport.clone(),
        webhook_secret: rec.webhook_secret.clone(),
        webhook_url: rec.webhook_url.clone(),
        production: rec.production,
    }
}

/// Generate a 32-hex-character random secret for use as the unguessable
/// component of the webhook URL.  Backed by `uuid::Uuid::new_v4().simple()`
/// (32 hex chars, no hyphens) so we don't pull a new rand_chacha dep in
/// just for this.
fn generate_webhook_secret() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `DELETE /api/v1/manager/channels/:id`
///
/// Unregister a channel and drop its `channel_secrets` row.
#[utoipa::path(
    delete,
    path = "/api/v1/manager/channels/{id}",
    params(("id" = String, Path, description = "Channel identifier")),
    responses(
        (status = 200, description = "Channel unregistered"),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn delete_channel(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<serde_json::Value>> {
    state
        .channel_store
        .delete(&tenant_ctx, &id)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?;
    Ok(Json(serde_json::json!({ "removed": id })))
}

/// `POST /api/v1/manager/channels/:id/test`
///
/// Send a test message through the specified channel to verify connectivity.
#[utoipa::path(
    post,
    path = "/api/v1/manager/channels/{id}/test",
    params(("id" = String, Path, description = "Channel identifier")),
    responses(
        (status = 200, description = "Test result", body = TestMessageResponse),
        (status = 404, description = "Channel not found")
    )
)]
pub async fn test_channel(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<TestMessageResponse>> {
    // Confirm the channel exists in this tenant before routing — without
    // this, an unknown `id` would be accepted and the test message would
    // silently fall through to the global router (which may have a
    // built-in CLI channel).
    let _ = state
        .channel_store
        .get(&tenant_ctx, &id)
        .await
        .map_err(|e| map_store_error(Some(&id), e))?
        .ok_or_else(|| channel_not_found(&id))?;

    // Build a tenant-scoped router on demand from the DB-backed channel
    // registry so a channel created via the REST API after server
    // startup is immediately reachable.  The startup-built
    // `state.channel_router` is a snapshot for the single-bot dispatcher
    // (M3 supervisor will replace it with a hot-swappable per-tenant
    // view); using it here would silently route the test message to the
    // built-in CLI channel for every freshly-created channel.
    let router = crate::dependencies::build_tenant_channel_router_from_store(
        state.channel_store.as_ref(),
        &tenant_ctx,
    )
    .await;

    let message = ChannelMessage {
        id: MessageId::new(),
        content: format!(
            "Agent Harbor test message for channel '{id}' at {}",
            chrono::Utc::now().to_rfc3339()
        ),
        urgency: Urgency::Low,
        title: Some("Test Message".to_string()),
        category: Some("test".to_string()),
        conversation: None,
    };

    match router.route(&message) {
        Ok(msg_id) => Ok(Json(TestMessageResponse {
            success: true,
            message_id: Some(msg_id.0),
            error: None,
        })),
        Err(e) => Ok(Json(TestMessageResponse {
            success: false,
            message_id: None,
            error: Some(e.to_string()),
        })),
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::{delete, get, patch, post},
    };
    use tower::ServiceExt;

    async fn test_router() -> (Router, AppState) {
        let temp = tempfile::TempDir::new().unwrap();
        let config = crate::config::ServerConfig {
            recordings_dir: Some(temp.path().join("recordings")),
            ..Default::default()
        };
        let state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .unwrap()
            .into_state();
        let app = Router::new()
            .route("/status", get(get_status))
            .route("/channels", get(list_channels))
            .route("/channels", post(create_channel))
            .route("/channels/:id", get(get_channel))
            .route("/channels/:id", patch(update_channel))
            .route("/channels/:id", delete(delete_channel))
            .route("/channels/:id/test", post(test_channel))
            .with_state(state.clone())
            .layer(Extension(TenantContext::default()));
        (app, state)
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_status() {
        let (app, _state) = test_router().await;
        let req = Request::builder().uri("/status").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let status: ManagerStatusResponse = serde_json::from_slice(&body).unwrap();
        assert!(status.online);
        assert_eq!(status.channels_count, 0);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_list_channels_empty() {
        let (app, _state) = test_router().await;
        let req = Request::builder().uri("/channels").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let channels: Vec<ChannelResponse> = serde_json::from_slice(&body).unwrap();
        assert!(channels.is_empty());
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_get_channel_not_found() {
        let (app, _state) = test_router().await;
        let req = Request::builder().uri("/channels/nonexistent").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// `manager_channels_handler_uses_db_store` — POST / GET / PATCH /
    /// DELETE round-trip the data through `DbChannelStore` (no filesystem).
    /// The token never leaks in plaintext on the wire.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn manager_channels_handler_uses_db_store() {
        let (app, state) = test_router().await;

        let secret_token = "123456789:THIS_IS_THE_SECRET_TELEGRAM_BOT_TOKEN";

        // ---- POST /channels ----
        let body = serde_json::json!({
            "channel_type": "telegram",
            "config": {
                "bot_token": secret_token,
                "chat_id": "42",
                "agent": "mock-agent",
            },
        });
        let req = Request::builder()
            .uri("/channels")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "POST /channels must succeed");
        let resp_body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let created: ChannelResponse = serde_json::from_slice(&resp_body).unwrap();
        assert_eq!(created.channel_type, "telegram");
        let id = created.id.clone();
        // The response must NOT contain the plaintext token.
        let masked_token = created.config.get("bot_token").expect("masked bot_token");
        assert_ne!(
            masked_token, secret_token,
            "POST response must mask the token"
        );
        assert!(
            masked_token.contains("..."),
            "masked token must use ellipsis form, got {masked_token}"
        );
        assert!(
            !serde_json::to_string(&created).unwrap().contains(secret_token),
            "POST response JSON must not contain the plaintext token"
        );
        // chat_id and agent are surfaced through the config map.
        assert_eq!(
            created.config.get("chat_id").map(String::as_str),
            Some("42")
        );
        assert_eq!(
            created.config.get("agent").map(String::as_str),
            Some("mock-agent")
        );

        // The DbChannelStore must have actually stored the secret.  Read
        // back via the privileged reveal_token path to verify.
        let tenant_ctx = TenantContext::default();
        let revealed =
            state.channel_store.reveal_token(&tenant_ctx, &id).await.expect("reveal_token");
        assert_eq!(revealed.as_deref(), Some(secret_token));

        // ---- GET /channels/:id ----
        let req = Request::builder().uri(format!("/channels/{id}")).body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let fetched: ChannelResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(fetched.id, id);
        let masked_token = fetched.config.get("bot_token").expect("masked bot_token");
        assert!(!body_contains(&body, secret_token));
        assert!(masked_token.contains("..."), "GET must also mask the token");

        // ---- GET /channels ----
        let req = Request::builder().uri("/channels").body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let listed: Vec<ChannelResponse> = serde_json::from_slice(&body).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!body_contains(&body, secret_token), "list must mask tokens");

        // ---- PATCH /channels/:id (update agent, leave token unchanged) ----
        let body = serde_json::json!({
            "channel_type": "telegram",
            "config": {
                "agent": "claude",
            },
        });
        let req = Request::builder()
            .uri(format!("/channels/{id}"))
            .method("PATCH")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "PATCH must succeed");
        let resp_body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let updated: ChannelResponse = serde_json::from_slice(&resp_body).unwrap();
        assert_eq!(
            updated.config.get("agent").map(String::as_str),
            Some("claude")
        );
        // The token was not in the PATCH body so it must remain unchanged.
        let revealed_after = state
            .channel_store
            .reveal_token(&tenant_ctx, &id)
            .await
            .expect("reveal_token after patch");
        assert_eq!(revealed_after.as_deref(), Some(secret_token));

        // ---- DELETE /channels/:id ----
        let req = Request::builder()
            .uri(format!("/channels/{id}"))
            .method("DELETE")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // After delete the channel must be gone — both via REST and DB.
        let req = Request::builder().uri(format!("/channels/{id}")).body(Body::empty()).unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let after_delete = state
            .channel_store
            .reveal_token(&tenant_ctx, &id)
            .await
            .expect("reveal_token after delete");
        assert!(after_delete.is_none());
    }

    fn body_contains(body: &axum::body::Bytes, needle: &str) -> bool {
        std::str::from_utf8(body).map(|s| s.contains(needle)).unwrap_or(false)
    }
}
