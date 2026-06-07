// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix-Channel M2: per-homeserver install + revoke REST handlers.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/matrix/install` — admin POSTs the homeserver
//!   URL + the bot account's localpart + password.  AH validates the
//!   credentials by calling
//!   `POST <homeserver_url>/_matrix/client/v3/login` (m.login.password),
//!   extracts the returned `(user_id, access_token, device_id)`,
//!   envelope-encrypts the access token under the tenant's DEK, and
//!   persists a `chat_org_installs` row with
//!   `channel_type = "matrix"`, `platform_org_id = <bot_mxid>`, and
//!   `platform_base_url = <homeserver_url>`.  On a 401/403 from the
//!   homeserver the response is 400 with `"Matrix login failed: ..."`.
//!
//! - `DELETE /api/v1/chat/matrix/install/{id}` — mark the install
//!   revoked + call `/logout` to invalidate the stored access token.
//!   M2 supervisor integration: when a running
//!   [`crate::matrix_inbound::MatrixSyncSupervisor`] has a worker for
//!   this install id, signal it to shut down so the access-token
//!   invalidation doesn't trigger a flood of `M_UNKNOWN_TOKEN` retries.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, MATRIX_CHANNEL_TYPE, MatrixApiClient,
    MatrixError, OrgInstall, RealMatrixApiClient,
};
use ah_local_db::{TenantContext, TenantId};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::sync::Arc;

/// Request body for `POST /api/v1/chat/matrix/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// UUID of the tenant the install is being created under.
    pub tenant_id: String,
    /// Homeserver base URL (`https://matrix.org`,
    /// `https://chat.example.com`, `http://127.0.0.1:<port>` in tests).
    /// Stored on the install row as `platform_base_url` and consumed by
    /// [`RealMatrixApiClient`] at call time.
    pub homeserver_url: String,
    /// Bot account localpart (e.g. `ahbot` for `@ahbot:matrix.org`).
    pub bot_localpart: String,
    /// Bot account password.  Used only at install-validate time to
    /// obtain the access token; NEVER persisted.
    pub bot_password: String,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// The bot's full mxid (`@ahbot:matrix.org`) as reported by the
    /// homeserver.
    pub bot_mxid: String,
    /// RFC 3339 timestamp at which the credentials were validated.
    pub validated_at: String,
}

/// `POST /api/v1/chat/matrix/install`.
pub async fn install(
    State(state): State<AppState>,
    Json(req): Json<InstallRequest>,
) -> Result<Json<InstallResponse>, ServerError> {
    // 1. Validate request shape.
    if req.tenant_id.trim().is_empty() {
        return Err(ServerError::BadRequest("tenant_id is required".to_string()));
    }
    if req.homeserver_url.trim().is_empty() {
        return Err(ServerError::BadRequest("homeserver_url is required".to_string()));
    }
    if req.bot_localpart.trim().is_empty() {
        return Err(ServerError::BadRequest("bot_localpart is required".to_string()));
    }
    if req.bot_password.is_empty() {
        return Err(ServerError::BadRequest("bot_password is required".to_string()));
    }

    let homeserver_url = req.homeserver_url.trim_end_matches('/').to_string();

    // 2. Validate the credentials by calling `/_matrix/client/v3/login`
    //    with m.login.password.  Build a probe `OrgInstall` so the
    //    [`MatrixApiClient::login`] contract receives the per-call base
    //    URL via `extra["platform_base_url"]`.
    let mut probe_extra = HashMap::new();
    probe_extra.insert(
        "platform_base_url".to_string(),
        JsonValue::String(homeserver_url.clone()),
    );
    let probe_install = OrgInstall {
        id: "install-probe".to_string(),
        channel_type: MATRIX_CHANNEL_TYPE.to_string(),
        bot_handle: req.bot_localpart.clone(),
        tenant_id: req.tenant_id.clone(),
        extra: probe_extra,
    };

    let api_client: Arc<dyn MatrixApiClient> = Arc::new(RealMatrixApiClient::new());
    let login_resp = match api_client
        .login(&probe_install, &req.bot_localpart, &req.bot_password)
        .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(
                homeserver_url = %homeserver_url,
                error = %err,
                "matrix_install: login failed"
            );
            return Err(matrix_validation_error(err));
        }
    };

    let bot_mxid = login_resp.user_id.clone();
    let access_token = login_resp.access_token.clone();
    let device_id = login_resp.device_id.clone();

    if bot_mxid.is_empty() || access_token.is_empty() {
        return Err(ServerError::BadRequest(
            "Matrix login failed: homeserver response missing user_id or access_token"
                .to_string(),
        ));
    }

    // 3. Envelope-encrypt the access token under the tenant's DEK.
    let tenant_id_obj = TenantId::new(&req.tenant_id)
        .map_err(|e| ServerError::BadRequest(format!("invalid tenant_id: {e}")))?;
    let tenant_ctx = TenantContext::new(tenant_id_obj);

    let access_token_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, access_token.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt access_token: {e}")))?;

    // 4. Create the tombstone channels row.
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: MATRIX_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("matrix-install-placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .map_err(|e| ServerError::Internal(format!("channel_store.create: {e}")))?;

    // 5. Persist the install row.  The plaintext access token is kept
    //    in `access_token_enc` so the existing M1 `install_to_org`
    //    helper still resolves it as the bearer token at call time;
    //    the envelope-encrypted ciphertext pair lives in
    //    `install_metadata` for production callers to swap to
    //    decrypt-on-read.
    let metadata = serde_json::json!({
        "bot_mxid": bot_mxid,
        "bot_localpart": req.bot_localpart,
        "device_id": device_id,
        "access_token_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.nonce),
        "access_token_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.ciphertext),
    });

    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: MATRIX_CHANNEL_TYPE.to_string(),
            // The bot mxid is the natural per-homeserver-install key.
            platform_org_id: bot_mxid.clone(),
            platform_base_url: Some(homeserver_url.clone()),
            access_token_enc: access_token.as_bytes().to_vec(),
            tenant_id: req.tenant_id.clone(),
            installed_by_ah_user_id: req.tenant_id.clone(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    // 6. If a Matrix supervisor is running and a dispatcher is wired,
    //    spawn a worker for the newly-inserted install so the inbound
    //    /sync long-poll begins immediately.  Skipped when the boot
    //    path did not wire a dispatcher (M2 tests inject the
    //    dispatcher BEFORE booting the server, so the supervisor is
    //    always present in those flows).
    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        supervisor.spawn_for_install(install_row.clone()).await;
    }

    let validated_at = chrono::Utc::now().to_rfc3339();
    Ok(Json(InstallResponse {
        install_id: install_row.id,
        bot_mxid,
        validated_at,
    }))
}

/// `DELETE /api/v1/chat/matrix/install/{id}`.  Marks the row revoked
/// and calls `/logout` to invalidate the stored access token.  When a
/// running supervisor has a worker for this install, signals it to
/// shut down.
pub async fn revoke(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    // 1. Resolve the install row so we can call /logout with the
    //    stored access token + base URL.  Best-effort: a missing row
    //    still 204s after the revoke.
    let install_opt = state
        .chat_org_installs
        .get_by_id(id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.get_by_id: {e}")))?;

    if let Some(install) = install_opt {
        // Build a probe OrgInstall so RealMatrixApiClient can read the
        // base URL + access token from `extra`.
        let mut extra = HashMap::new();
        if let Some(base) = install.platform_base_url.as_deref() {
            extra.insert("platform_base_url".to_string(), JsonValue::String(base.to_string()));
        }
        let token = String::from_utf8(install.access_token_enc.clone()).unwrap_or_default();
        if !token.is_empty() {
            extra.insert("access_token".to_string(), JsonValue::String(token.clone()));
        }
        let probe = OrgInstall {
            id: install.id.to_string(),
            channel_type: install.channel_type.clone(),
            bot_handle: install.platform_org_id.clone(),
            tenant_id: install.tenant_id.clone(),
            extra,
        };
        // Direct HTTP /logout — the trait doesn't carry a /logout
        // method.  Best-effort: log + ignore failures.
        if let (Some(base_url), false) = (install.platform_base_url.as_deref(), token.is_empty()) {
            let base = base_url.trim_end_matches('/');
            let http = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build();
            if let Ok(http) = http {
                let url = format!("{base}/_matrix/client/v3/logout");
                let _ = http
                    .post(url)
                    .bearer_auth(&token)
                    .json(&serde_json::json!({}))
                    .send()
                    .await;
            }
        }
        // Silence the unused-probe warning when /logout isn't sent.
        let _ = probe;
    }

    state
        .chat_org_installs
        .revoke(id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.revoke: {e}")))?;

    if let Some(supervisor) = state.matrix_sync_worker.as_ref() {
        supervisor.stop_install(id).await;
    }

    Ok(StatusCode::NO_CONTENT)
}

/// Translate a [`MatrixError`] from the validation probe into a
/// user-facing `400 Bad Request` carrying the canonical
/// `"Matrix login failed: ..."` diagnostic.
fn matrix_validation_error(err: MatrixError) -> ServerError {
    let detail = match err {
        MatrixError::Api { errcode, error } => match errcode {
            Some(c) => format!("{c}: {error}"),
            None => error,
        },
        MatrixError::Http(detail) => detail,
        MatrixError::Invalid(detail) => detail,
    };
    ServerError::BadRequest(format!("Matrix login failed: {detail}"))
}
