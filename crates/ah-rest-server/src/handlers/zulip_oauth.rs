// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip-Channel M2: per-realm install REST handler.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/zulip/install` — admin POSTs the realm
//!   `base_url`, the bot account's `bot_email` + `bot_api_key`, and
//!   (optionally) flags like `allow_per_topic_bindings`.  AH validates
//!   the credentials by calling `<base_url>/api/v1/users/me` with HTTP
//!   Basic auth, extracts the bot's `user_id`, then envelope-encrypts
//!   the API key under the tenant's DEK and persists a
//!   `chat_org_installs` row with `channel_type = "zulip"` and
//!   `platform_org_id = <base_url>`.  On a 401/403 from Zulip the
//!   response is 400 with `"Zulip API key validation failed"`.
//!
//! - `DELETE /api/v1/chat/zulip/install/{id}` — mark the install
//!   revoked.  M3 wires the running EventQueue supervisor's shutdown
//!   signal here; M2 only sets `revoked_at`.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, OrgInstall, RealZulipApiClient,
    ZULIP_CHANNEL_TYPE, ZulipApiClient, ZulipError,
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

/// Request body for `POST /api/v1/chat/zulip/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// Tenant the install is being created under.
    pub org_id: String,
    /// Realm base URL — `https://<org>.zulipchat.com` (Cloud) or the
    /// self-hosted realm's URL.  Stored on the install row as both
    /// `platform_org_id` (lookup key) and `platform_base_url` (per-call
    /// URL prefix consumed by [`RealZulipApiClient`]).
    pub base_url: String,
    /// Bot account email (Zulip uses email as the SASL/Basic-auth
    /// authcid).
    pub bot_email: String,
    /// Bot account API key (40-character secret minted in the bot's
    /// settings page).  Envelope-encrypted under the tenant's DEK
    /// before storage.
    pub bot_api_key: String,
    /// Optional stream id to surface in the WebUI's DM-picker when a
    /// user runs the bare `/connect` Flow B trigger and has more than
    /// one workspace.  Not consumed by M2's flow itself.
    #[serde(default)]
    pub stream_for_dm_picker: Option<u64>,
    /// Optional opt-in to per-topic stream-binding overrides.  When
    /// `true` the dispatcher's binding lookup checks
    /// `<stream_id>:<topic>` first, falling back to the stream-level
    /// `<stream_id>` binding.  Defaults to `false`.
    #[serde(default)]
    pub allow_per_topic_bindings: bool,
    /// Optional override for the per-install webhook secret used to
    /// route inbound deliveries.  Tests pin this so the seeded webhook
    /// URL is stable; production omits it so a fresh JTI is minted.
    #[serde(default)]
    pub webhook_secret_override: Option<String>,
    /// Optional bot display name (Zulip's `full_name`).  Used by
    /// outbound `@**<bot>**` mention rendering.  Not required at
    /// install time — falls back to whatever the realm returns for
    /// `users/me`.
    #[serde(default)]
    pub bot_full_name: Option<String>,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// Pre-rendered webhook URL the operator pastes into Zulip's
    /// "Generic incoming" webhook integration form (carries the
    /// per-install secret in the path).
    pub webhook_url: String,
    /// RFC 3339 timestamp at which the credentials were validated.
    pub validated_at: String,
}

/// `POST /api/v1/chat/zulip/install`.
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
    if req.base_url.trim().is_empty() {
        return Err(ServerError::BadRequest("base_url is required".to_string()));
    }
    if req.bot_email.trim().is_empty() {
        return Err(ServerError::BadRequest("bot_email is required".to_string()));
    }
    if req.bot_api_key.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "bot_api_key is required".to_string(),
        ));
    }

    let base_url = req.base_url.trim_end_matches('/').to_string();

    // 2. Validate the credentials by calling `GET /api/v1/users/me`
    //    with HTTP Basic auth.  We resolve the per-row API client when
    //    one is injected (tests) so wiremock can intercept; otherwise
    //    we construct a fresh real client.
    let api_client: std::sync::Arc<dyn ZulipApiClient> = match state.zulip_api_per_row.as_ref() {
        Some(resolver) => {
            // The per-row resolver is keyed by install row, but at
            // install time we haven't inserted yet — construct a stub
            // `ChatOrgInstall` carrying the same `platform_base_url`
            // so the resolver lands on the right client.  Test
            // resolvers (`SingleZulipClientResolver`) ignore the input
            // and always return the same client, which is fine.
            resolver.resolve(&stub_install_for_resolver(&req, &base_url))
        }
        None => std::sync::Arc::new(RealZulipApiClient::new().with_base_url(base_url.clone())),
    };

    let probe_install = build_probe_install(&req, &base_url);
    let bot_user = match api_client.get_user_me(&probe_install).await {
        Ok(user) => user,
        Err(err) => {
            tracing::warn!(
                base_url = %base_url,
                error = %err,
                "zulip_install: get_user_me failed"
            );
            return Err(zulip_validation_error(err));
        }
    };

    // 3. Encrypt bot_api_key under the tenant's DEK.
    let tenant_ctx = TenantContext::new(org_id);

    let api_key_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.bot_api_key.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt bot_api_key: {e}")))?;

    let webhook_secret =
        req.webhook_secret_override.clone().unwrap_or_else(ah_bot_manager::fresh_jti);

    // 4. Create the tombstone channels row (every install rolls up to a
    //    channels row — the registry invariant).
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: ZULIP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(req.bot_api_key.clone()),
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

    // 5. Persist the install row.  We mirror the API key into
    //    `access_token_enc` as plaintext UTF-8 so the M1 `install_to_org`
    //    helper still resolves the bearer at outbound time.  The
    //    encrypted nonce + ciphertext pair lives in `install_metadata`
    //    so production callers can swap to decrypt-on-read.
    let bot_full_name = req.bot_full_name.clone().unwrap_or_else(|| bot_user.full_name.clone());

    let metadata = serde_json::json!({
        "webhook_secret": webhook_secret,
        "bot_email": req.bot_email,
        "bot_full_name": bot_full_name,
        "bot_user_id": bot_user.user_id,
        "allow_per_topic_bindings": req.allow_per_topic_bindings,
        "stream_for_dm_picker": req.stream_for_dm_picker,
        "bot_api_key_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&api_key_wrapped.nonce),
        "bot_api_key_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&api_key_wrapped.ciphertext),
    });

    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: ZULIP_CHANNEL_TYPE.to_string(),
            // Zulip's realm base URL is the natural per-install key.
            platform_org_id: base_url.clone(),
            platform_base_url: Some(base_url.clone()),
            access_token_enc: req.bot_api_key.as_bytes().to_vec(),
            // Store the canonical, authorized tenant id rather than the raw
            // body string, so the row is one `require_install` can match.
            org_id: tenant_ctx.org_id().as_str().to_string(),
            installed_by_ah_user_id: req.org_id.clone(),
            install_metadata: Some(metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    let webhook_url = compose_webhook_url(&state, &webhook_secret);
    let validated_at = chrono::Utc::now().to_rfc3339();
    Ok(Json(InstallResponse {
        install_id: install_row.id,
        webhook_url,
        validated_at,
    }))
}

/// `DELETE /api/v1/chat/zulip/install/{id}`.  Marks the row revoked.
/// M3 will additionally signal the EventQueue supervisor's per-install
/// worker to shut down; M2 just touches the DB.
pub async fn revoke(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    super::chat_install_access::require_install(&state, &tenant, "zulip", id).await?;
    state
        .chat_org_installs
        .revoke_in_org(tenant.org_id().as_str(), id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.revoke_in_org: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}

/// Build the `OrgInstall` the Zulip API client expects to authenticate
/// the validation probe (`platform_base_url`, `bot_email`,
/// `bot_api_key` all live in `extra`).
fn build_probe_install(req: &InstallRequest, base_url: &str) -> OrgInstall {
    let mut extra = HashMap::new();
    extra.insert(
        "platform_base_url".to_string(),
        JsonValue::String(base_url.to_string()),
    );
    extra.insert(
        "bot_email".to_string(),
        JsonValue::String(req.bot_email.clone()),
    );
    extra.insert(
        "bot_api_key".to_string(),
        JsonValue::String(req.bot_api_key.clone()),
    );
    OrgInstall {
        id: "install-probe".to_string(),
        channel_type: ZULIP_CHANNEL_TYPE.to_string(),
        bot_handle: req.bot_full_name.clone().unwrap_or_default(),
        org_id: req.org_id.clone(),
        extra,
    }
}

/// Construct a `ChatOrgInstall` stub the per-row resolver can use to
/// pick a wiremock-targeting test client at install-validate time.
fn stub_install_for_resolver(
    req: &InstallRequest,
    base_url: &str,
) -> ah_bot_manager::ChatOrgInstall {
    ah_bot_manager::ChatOrgInstall {
        id: -1,
        channel_id: "stub".to_string(),
        channel_type: ZULIP_CHANNEL_TYPE.to_string(),
        platform_org_id: base_url.to_string(),
        platform_base_url: Some(base_url.to_string()),
        access_token_enc: req.bot_api_key.as_bytes().to_vec(),
        org_id: req.org_id.clone(),
        installed_by_ah_user_id: req.org_id.clone(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        revoked_at: None,
        install_metadata: Some(
            serde_json::json!({
                "bot_email": req.bot_email,
            })
            .to_string(),
        ),
        enterprise_id: None,
    }
}

/// Translate a [`ZulipError`] from the validation probe into a
/// user-facing `400 Bad Request` carrying the canonical diagnostic.
fn zulip_validation_error(err: ZulipError) -> ServerError {
    let detail = match err {
        ZulipError::Api { code, message } => {
            // Zulip's INVALID_API_KEY / UNAUTHENTICATED responses
            // surface as `result: "error"` with a `code` field.  Treat
            // them all uniformly — the operator just needs to know the
            // API-key probe failed.
            match code.as_deref() {
                Some(c) => format!("code={c}: {message}"),
                None => message,
            }
        }
        ZulipError::Http(detail) => detail,
        ZulipError::Invalid(detail) => detail,
    };
    ServerError::BadRequest(format!("Zulip API key validation failed: {detail}"))
}

fn compose_webhook_url(state: &AppState, webhook_secret: &str) -> String {
    if let Some(base) = state.config.public_base_url.as_deref() {
        let base = base.trim_end_matches('/');
        return format!("{base}/api/v1/chat/zulip/webhook/{webhook_secret}");
    }
    format!("/api/v1/chat/zulip/webhook/{webhook_secret}")
}
