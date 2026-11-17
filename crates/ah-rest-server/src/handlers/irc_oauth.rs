// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC-Channel M2: per-server install REST handler.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/irc/install` — admin POSTs the IRC server
//!   address + bot nick / realname + SASL credentials.  AH validates by
//!   opening a real TCP connection to the IRC server, performing the
//!   handshake + SASL PLAIN auth via `RealIrcApiClient::connect`, and
//!   then immediately disconnecting.  On success: the SASL password is
//!   envelope-encrypted under the tenant's DEK and a
//!   `chat_org_installs` row is inserted with
//!   `channel_type = "irc"` and
//!   `platform_org_id = "<server_host>:<server_port>"`.  On failure
//!   the response is 400 with a `"SASL authentication failed"`
//!   diagnostic.
//!
//! - `DELETE /api/v1/chat/irc/install/{id}` — mark the install
//!   revoked; if the running `IrcGatewaySupervisor` has a worker for
//!   this install id, signal it to shut down (the supervisor's
//!   `stop_install` consumes the cancellation token).

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, IRC_CHANNEL_TYPE, IrcApiClient, IrcError,
    OrgInstall, RealIrcApiClient,
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::collections::HashMap;

/// Request body for `POST /api/v1/chat/irc/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// Tenant the install is being created under.
    pub org_id: String,
    /// IRC server hostname (e.g. `irc.libera.chat`).
    pub server_host: String,
    /// IRC server port (typically 6667 plain, 6697 TLS).
    pub server_port: u16,
    /// Whether to use TLS.  Stored in the install metadata.  M2's
    /// validation path still uses plain TCP (TLS lands in M3); this
    /// flag is recorded so the supervisor can switch transports later.
    #[serde(default)]
    pub use_tls: bool,
    /// SASL PLAIN authcid (the account name on the IRC server).
    pub sasl_username: String,
    /// SASL PLAIN password.  Envelope-encrypted under the tenant's
    /// DEK before storage.
    pub sasl_password: String,
    /// The IRC nick the bot registers as during the IRC handshake.
    pub bot_nick: String,
    /// IRC realname (the free-form text in the `USER` command).
    /// Defaults to `bot_nick`.
    #[serde(default)]
    pub bot_realname: Option<String>,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// RFC 3339 timestamp at which the SASL credentials were
    /// validated.
    pub validated_at: String,
}

/// `POST /api/v1/chat/irc/install`.
pub async fn install(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Json(req): Json<InstallRequest>,
) -> Result<Json<InstallResponse>, ServerError> {
    // 1. Validate request shape.
    if req.org_id.trim().is_empty() {
        return Err(ServerError::BadRequest("org_id is required".to_string()));
    }
    // `org_id` arrives in an attacker-controlled request body and decides
    // *both* which tenant's data key encrypts the credentials below and
    // which tenant owns the resulting `chat_org_installs` row. Authorize it
    // against the tenant the middleware resolved from the caller's
    // credential. This happens before the upstream validation probe on
    // purpose: an unauthorized caller must not be able to use this endpoint
    // as a credential-checking oracle or as an outbound-connection
    // primitive either.
    let org_id = super::chat_install_access::require_org_access(&tenant, &req.org_id)?;
    if req.server_host.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "server_host is required".to_string(),
        ));
    }
    if req.server_port == 0 {
        return Err(ServerError::BadRequest(
            "server_port is required".to_string(),
        ));
    }
    if req.sasl_username.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "sasl_username is required".to_string(),
        ));
    }
    if req.sasl_password.is_empty() {
        return Err(ServerError::BadRequest(
            "sasl_password is required".to_string(),
        ));
    }
    if req.bot_nick.trim().is_empty() {
        return Err(ServerError::BadRequest("bot_nick is required".to_string()));
    }

    let bot_realname = req.bot_realname.clone().unwrap_or_else(|| req.bot_nick.clone());

    // 2. Validate the credentials by opening a real TCP connection and
    //    running the IRC handshake + SASL PLAIN auth.  On success we
    //    immediately disconnect — this is just a credential probe.
    let client = RealIrcApiClient::new();
    let mut extra = HashMap::new();
    extra.insert(
        "server_host".to_string(),
        JsonValue::String(req.server_host.clone()),
    );
    extra.insert(
        "server_port".to_string(),
        JsonValue::Number(serde_json::Number::from(req.server_port)),
    );
    extra.insert("use_tls".to_string(), JsonValue::Bool(req.use_tls));
    extra.insert(
        "bot_nick".to_string(),
        JsonValue::String(req.bot_nick.clone()),
    );
    extra.insert(
        "bot_realname".to_string(),
        JsonValue::String(bot_realname.clone()),
    );
    extra.insert(
        "sasl_username".to_string(),
        JsonValue::String(req.sasl_username.clone()),
    );
    extra.insert(
        "sasl_password".to_string(),
        JsonValue::String(req.sasl_password.clone()),
    );
    let probe_install = OrgInstall {
        id: "install-probe".to_string(),
        channel_type: IRC_CHANNEL_TYPE.to_string(),
        bot_handle: req.bot_nick.clone(),
        org_id: req.org_id.clone(),
        extra,
    };

    match client.connect(&probe_install).await {
        Ok(mut conn) => {
            // Best-effort disconnect; ignore errors.
            let _ = conn.disconnect().await;
        }
        Err(err) => {
            tracing::warn!(
                server = %req.server_host,
                error = %err,
                "irc_install: validation failed"
            );
            let msg = match err {
                IrcError::Auth(detail) => {
                    format!("SASL authentication failed: {detail}")
                }
                IrcError::Io(detail) => {
                    format!("SASL authentication failed: IO error: {detail}")
                }
                IrcError::Protocol(detail) => {
                    format!("SASL authentication failed: protocol error: {detail}")
                }
                IrcError::Disconnected => {
                    "SASL authentication failed: connection closed unexpectedly".to_string()
                }
            };
            return Err(ServerError::BadRequest(msg));
        }
    }

    // 3. Encrypt the SASL password (and username, for completeness)
    //    under the tenant's DEK.
    let tenant_ctx = TenantContext::new(org_id);

    let sasl_password_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.sasl_password.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt sasl_password: {e}")))?;
    let sasl_username_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.sasl_username.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt sasl_username: {e}")))?;

    // 4. Create the tombstone channels row (every install rolls up to a
    //    channels row — the registry invariant).
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: IRC_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"irc-install-placeholder").into_owned()),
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

    // 5. Persist the install row.  We carry the plaintext SASL
    //    username + password in install_metadata so the supervisor's
    //    `install_to_org` path still wires them through to the
    //    `RealIrcApiClient::connect` flow (which expects strings on
    //    `OrgInstall.extra`).  The encrypted ciphertexts live
    //    alongside so production callers can swap to decrypt-on-read.
    let metadata = serde_json::json!({
        "server_host": req.server_host,
        "server_port": req.server_port,
        "use_tls": req.use_tls,
        "bot_nick": req.bot_nick,
        "bot_realname": bot_realname,
        "sasl_username": req.sasl_username,
        "sasl_password": req.sasl_password,
        "sasl_username_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&sasl_username_wrapped.nonce),
        "sasl_username_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&sasl_username_wrapped.ciphertext),
        "sasl_password_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&sasl_password_wrapped.nonce),
        "sasl_password_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&sasl_password_wrapped.ciphertext),
    });

    let platform_org_id = format!("{}:{}", req.server_host, req.server_port);
    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: IRC_CHANNEL_TYPE.to_string(),
            platform_org_id,
            platform_base_url: None,
            // The access_token column is unused for IRC — SASL creds
            // live in install_metadata.  Marker bytes so the column is
            // non-empty (NOT NULL in the schema).
            access_token_enc: b"irc-install".to_vec(),
            // Store the canonical, authorized tenant id rather than the raw
            // body string, so the row is one `require_install` can match.
            org_id: tenant_ctx.org_id().as_str().to_string(),
            installed_by_ah_user_id: req.org_id.clone(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    let validated_at = chrono::Utc::now().to_rfc3339();
    Ok(Json(InstallResponse {
        install_id: install_row.id,
        validated_at,
    }))
}

/// `DELETE /api/v1/chat/irc/install/{id}`.
pub async fn revoke(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    super::chat_install_access::require_install(&state, &tenant, "irc", id).await?;
    state
        .chat_org_installs
        .revoke_in_org(tenant.org_id().as_str(), id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.revoke_in_org: {e}")))?;
    // IRC-Channel M2: signal the per-install gateway worker to stop.
    if let Some(supervisor) = state.irc_supervisor.as_ref() {
        supervisor.stop_install(id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
