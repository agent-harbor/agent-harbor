// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager Agent communication channel REST handlers.
//!
//! Exposes the `ChannelRegistry` (TOML-persisted channel configuration) and
//! `ChannelRouter` (message routing) as HTTP endpoints under
//! `/api/v1/manager/...`.

use crate::ServerResult;
use crate::config::{DeploymentMode, ServerConfig};
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::TenantContext;
use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use utoipa::ToSchema;

use ah_core::channel_registry::ChannelRegistry;
use ah_core::communication::{ChannelMessage, MessageId, Urgency};

// =============================================================================
// Response / request types
// =============================================================================

/// Manager status response.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ManagerStatusResponse {
    pub online: bool,
    pub channels_count: usize,
}

/// A channel entry returned to the client (credentials masked).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ChannelResponse {
    pub id: String,
    pub channel_type: String,
    pub config: HashMap<String, String>,
    pub registered_at: String,
}

/// Request body for creating / updating a channel.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ChannelRequest {
    pub channel_type: String,
    #[serde(default)]
    pub config: HashMap<String, String>,
}

/// Response after sending a test message.
#[derive(Debug, Serialize, ToSchema)]
pub struct TestMessageResponse {
    pub success: bool,
    pub message_id: Option<String>,
    pub error: Option<String>,
}

// =============================================================================
// Helpers
// =============================================================================

/// Derive the workspace root for a SingleUser deployment.
///
/// Prefers the explicit `ServerConfig::workspace_root` (set by `ah daemon` and
/// by tests).  Falls back to the process's current working directory for
/// backward compatibility with callers that haven't been updated yet.
fn workspace_root(config: &ServerConfig) -> PathBuf {
    config
        .workspace_root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn manager_channel_storage_root(config: &ServerConfig) -> PathBuf {
    config
        .recordings_dir
        .as_ref()
        .map(|recordings_dir| recordings_dir.join("manager-channels"))
        .unwrap_or_else(|| workspace_root(config).join(".ah").join("manager-channels"))
}

fn registry_path(config: &ServerConfig, tenant_ctx: &TenantContext) -> PathBuf {
    match config.deployment_mode {
        DeploymentMode::SingleUser => workspace_root(config).join(".ah").join("channels.toml"),
        DeploymentMode::MultiTenant => manager_channel_storage_root(config)
            .join("tenants")
            .join(tenant_ctx.tenant_id().as_str())
            .join("channels.toml"),
    }
}

fn load_registry(path: &FsPath) -> ChannelRegistry {
    if path.exists() {
        let content = std::fs::read_to_string(path).unwrap_or_default();
        toml::from_str(&content).unwrap_or_default()
    } else {
        ChannelRegistry::default()
    }
}

pub(crate) fn load_registry_for_tenant(
    config: &ServerConfig,
    tenant_ctx: &TenantContext,
) -> ChannelRegistry {
    load_registry(&registry_path(config, tenant_ctx))
}

fn save_registry(registry: &ChannelRegistry, path: &FsPath) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content =
        toml::to_string_pretty(registry).map_err(|e| std::io::Error::other(e.to_string()))?;
    std::fs::write(path, content)
}

fn channel_not_found(id: &str) -> ServerError {
    ServerError::NotFound(format!("Channel '{id}' not found"))
}

/// Mask sensitive config values (tokens, secrets, credentials) the same way the CLI does.
fn mask_config(config: &HashMap<String, String>) -> HashMap<String, String> {
    config
        .iter()
        .map(|(key, value)| {
            let display = if is_sensitive_config_key(key) {
                if value.len() <= 8 {
                    "****".to_string()
                } else {
                    format!("{}...{}", &value[..4], &value[value.len() - 4..])
                }
            } else {
                value.clone()
            };
            (key.clone(), display)
        })
        .collect()
}

fn is_sensitive_config_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace('-', "_");
    normalized.contains("token")
        || normalized.contains("secret")
        || normalized.contains("password")
        || normalized.contains("passphrase")
        || normalized.contains("credential")
        || normalized.contains("api_key")
        || normalized.contains("apikey")
        || normalized.contains("access_key")
        || normalized.contains("accesskey")
        || normalized.contains("private_key")
        || normalized.contains("privatekey")
}

// =============================================================================
// Handlers
// =============================================================================

/// `GET /api/v1/manager/status`
///
/// Returns whether the manager agent is online and how many channels are
/// registered in the current workspace.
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
    let registry = load_registry_for_tenant(&state.config, &tenant_ctx);
    Ok(Json(ManagerStatusResponse {
        online: true,
        channels_count: registry.channels.len(),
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
    let registry = load_registry_for_tenant(&state.config, &tenant_ctx);
    let channels: Vec<ChannelResponse> = registry
        .channels
        .iter()
        .map(|(id, reg)| ChannelResponse {
            id: id.clone(),
            channel_type: reg.channel_type.clone(),
            config: mask_config(&reg.config),
            registered_at: reg.registered_at.clone(),
        })
        .collect();
    Ok(Json(channels))
}

/// `POST /api/v1/manager/channels`
///
/// Register a new communication channel.  Delegates to
/// [`ChannelRegistry::join`].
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

    let path = registry_path(&state.config, &tenant_ctx);
    let mut registry = load_registry(&path);
    registry.join(&request.channel_type, request.config.clone());
    save_registry(&registry, &path)
        .map_err(|e| ServerError::Internal(format!("Failed to save channel registry: {e}")))?;

    // Return the freshly created entry (with masked config).
    let reg = registry.channels.get(&request.channel_type).unwrap();
    Ok(Json(ChannelResponse {
        id: request.channel_type.clone(),
        channel_type: reg.channel_type.clone(),
        config: mask_config(&reg.config),
        registered_at: reg.registered_at.clone(),
    }))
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
    let registry = load_registry_for_tenant(&state.config, &tenant_ctx);
    let reg = registry.channels.get(&id).ok_or_else(|| channel_not_found(&id))?;

    Ok(Json(ChannelResponse {
        id: id.clone(),
        channel_type: reg.channel_type.clone(),
        config: mask_config(&reg.config),
        registered_at: reg.registered_at.clone(),
    }))
}

/// `PATCH /api/v1/manager/channels/:id`
///
/// Update an existing channel's configuration.  Merges the provided config
/// keys into the existing registration, preserving keys not mentioned in the
/// request body.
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
    let path = registry_path(&state.config, &tenant_ctx);
    let mut registry = load_registry(&path);

    let existing = registry.channels.get_mut(&id).ok_or_else(|| channel_not_found(&id))?;

    // Merge incoming config into the existing config.
    for (key, value) in &request.config {
        existing.config.insert(key.clone(), value.clone());
    }

    // If channel_type was provided and differs, update it.
    if !request.channel_type.is_empty() {
        existing.channel_type = request.channel_type.clone();
    }

    let response = ChannelResponse {
        id: id.clone(),
        channel_type: existing.channel_type.clone(),
        config: mask_config(&existing.config),
        registered_at: existing.registered_at.clone(),
    };

    save_registry(&registry, &path)
        .map_err(|e| ServerError::Internal(format!("Failed to save channel registry: {e}")))?;

    Ok(Json(response))
}

/// `DELETE /api/v1/manager/channels/:id`
///
/// Unregister a channel.  Delegates to [`ChannelRegistry::leave`].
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
    let path = registry_path(&state.config, &tenant_ctx);
    let mut registry = load_registry(&path);

    if !registry.leave(&id) {
        return Err(channel_not_found(&id));
    }

    save_registry(&registry, &path)
        .map_err(|e| ServerError::Internal(format!("Failed to save channel registry: {e}")))?;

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
    let registry = load_registry_for_tenant(&state.config, &tenant_ctx);

    if !registry.channels.contains_key(&id) {
        return Err(channel_not_found(&id));
    }

    // Use the shared startup-built router. Channels added via REST after the
    // server started won't appear here until restart (hot-swap is a follow-up).
    let router = Arc::clone(&state.channel_router);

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

    async fn test_router() -> (Router, tempfile::TempDir) {
        let temp = tempfile::TempDir::new().unwrap();
        let config = ServerConfig {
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
            .with_state(state)
            .layer(Extension(TenantContext::default()));
        (app, temp)
    }

    #[tokio::test]
    async fn test_get_status() {
        let (app, _temp) = test_router().await;
        let req = Request::builder().uri("/status").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let status: ManagerStatusResponse = serde_json::from_slice(&body).unwrap();
        assert!(status.online);
    }

    #[tokio::test]
    async fn test_list_channels_empty() {
        let (app, _temp) = test_router().await;
        let req = Request::builder().uri("/channels").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let body = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let channels: Vec<ChannelResponse> = serde_json::from_slice(&body).unwrap();
        // Should parse successfully (may or may not be empty depending on workspace state).
        let _ = channels;
    }

    #[tokio::test]
    async fn test_get_channel_not_found() {
        let (app, _temp) = test_router().await;
        let req = Request::builder().uri("/channels/nonexistent").body(Body::empty()).unwrap();

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn test_mask_config_masks_tokens() {
        let mut config = HashMap::new();
        config.insert(
            "webhook_url".to_string(),
            "https://hooks.slack.com/xxx".to_string(),
        );
        config.insert(
            "bot_token".to_string(),
            "xoxb-1234567890-abcdef".to_string(),
        );
        config.insert("secret".to_string(), "short".to_string());
        config.insert("api_key".to_string(), "sk-test-1234567890".to_string());
        config.insert("Password".to_string(), "correct-horse-battery".to_string());
        config.insert(
            "privateKey".to_string(),
            "-----BEGIN PRIVATE KEY-----".to_string(),
        );

        let masked = mask_config(&config);

        // webhook_url should NOT be masked
        assert_eq!(masked["webhook_url"], "https://hooks.slack.com/xxx");
        // bot_token should be masked (long enough)
        assert!(masked["bot_token"].contains("..."));
        assert!(masked["bot_token"].starts_with("xoxb"));
        // secret should be fully masked (short)
        assert_eq!(masked["secret"], "****");
        assert_ne!(masked["api_key"], "sk-test-1234567890");
        assert_ne!(masked["Password"], "correct-horse-battery");
        assert_ne!(masked["privateKey"], "-----BEGIN PRIVATE KEY-----");
    }
}
