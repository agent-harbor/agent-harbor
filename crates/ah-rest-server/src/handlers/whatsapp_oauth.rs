// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WhatsApp-Channel M2: per-tenant phone-number install REST handler.
//!
//! Unlike Slack / GitHub / GitLab which use OAuth dances, the
//! WhatsApp Cloud API install flow is a direct credential POST: the
//! tenant operator pastes the `phone_number_id`, `business_account_id`,
//! a long-lived `access_token`, the App Secret used for
//! `X-Hub-Signature-256` verification, and the `verify_token` they
//! configured in Meta's app dashboard.  AH validates the credentials
//! by calling `GET <base>/<phone_number_id>` and asserting the
//! response is for the supplied business account, then persists the
//! install row with envelope-encrypted secrets.
//!
//! Endpoint:
//!
//! - `POST /api/v1/chat/whatsapp/install` — admin POSTs the credentials
//!   above.  On success AH returns the install id, the canonical
//!   webhook URL to paste into Meta's dashboard, and the validation
//!   timestamp.  On failure (invalid access token, mismatched business
//!   account) AH returns 400 with a diagnostic.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, OrgInstall, RealWhatsAppApiClient,
    WhatsAppApiClient,
};
use ah_local_db::TenantContext;
use axum::{Json, extract::State};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const WHATSAPP_CHANNEL_TYPE: &str = "whatsapp";

/// Request body for `POST /api/v1/chat/whatsapp/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// Tenant the install is being created under.
    pub org_id: String,
    /// Meta's `phone_number_id` for the WhatsApp Business phone — used
    /// to construct outbound `POST /<phone_number_id>/messages` URLs
    /// and as the lookup key on the validation `GET`.
    pub phone_number_id: String,
    /// Meta's WhatsApp Business Account id (the parent of the
    /// phone number).  We assert the validation response is for this
    /// account.
    pub business_account_id: String,
    /// Long-lived (System User) bearer token for the Cloud API.
    /// Envelope-encrypted under the tenant's DEK before storage.
    pub access_token: String,
    /// Meta App Secret used to verify the `X-Hub-Signature-256`
    /// header on inbound webhook deliveries.  Envelope-encrypted
    /// under the tenant's DEK before storage.
    pub app_secret: String,
    /// Per-install `hub.verify_token` AH echoes during Meta's
    /// webhook-verification handshake.
    pub verify_token: String,
    /// When set, override the AH-managed per-install webhook secret.
    /// Useful for tests that need to predict the routing token;
    /// production omits.
    #[serde(default)]
    pub webhook_secret_override: Option<String>,
    /// When `true`, the dispatcher sends a friendly hint reply to
    /// unbound senders pointing them at the `/bind <token>` flow.
    /// When `false` (default), unbound senders are silently dropped.
    #[serde(default)]
    pub send_unbound_hint: bool,
    /// Pre-approved Meta template name the dispatcher should fall
    /// back to when the agent attempts a free-form reply outside the
    /// 24-hour session window.  When unset, out-of-window replies are
    /// dropped with a WARN log.
    #[serde(default)]
    pub agent_reply_template: Option<String>,
    /// BCP 47 language code to render the fallback template against
    /// (e.g. `"en_US"`).  Defaults to `"en_US"`.
    #[serde(default)]
    pub agent_reply_template_language: Option<String>,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// The canonical webhook URL the operator pastes into Meta's
    /// WhatsApp app dashboard.  When [`super::super::config::ServerConfig::public_base_url`]
    /// is unset, this is a placeholder + the `webhook_secret` so the
    /// operator can still construct the URL by prepending their
    /// public hostname.
    pub webhook_url: String,
    /// RFC 3339 timestamp at which the access token was validated.
    pub validated_at: String,
}

/// `POST /api/v1/chat/whatsapp/install`.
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
    if req.phone_number_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "phone_number_id is required".to_string(),
        ));
    }
    if req.business_account_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "business_account_id is required".to_string(),
        ));
    }
    if req.access_token.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "access_token is required".to_string(),
        ));
    }
    if req.app_secret.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "app_secret is required".to_string(),
        ));
    }
    if req.verify_token.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "verify_token is required".to_string(),
        ));
    }

    // 2. Validate the access token by calling
    //    `GET <base>/<phone_number_id>`.  The Cloud API responds with
    //    the business profile snapshot when the token is valid, or 401
    //    when it isn't.  We resolve the per-row client when one is
    //    injected (tests) so wiremock can intercept; otherwise we use
    //    a freshly-constructed real client.
    let api_client: std::sync::Arc<dyn WhatsAppApiClient> =
        match state.whatsapp_api_per_row.as_ref() {
            Some(resolver) => {
                // The per-row resolver is keyed by install row, but at
                // install time we haven't inserted yet — construct a stub
                // `ChatOrgInstall` carrying the same `phone_number_id` so
                // the resolver lands on the right client.  The test
                // resolver (`SingleWhatsAppClientResolver`) ignores the
                // input so this is safe.
                resolver.resolve(&stub_install_for_resolver(&req))
            }
            None => std::sync::Arc::new(RealWhatsAppApiClient::new()),
        };

    let probe_install = build_probe_install(&req);
    let profile = match api_client.get_business_profile(&probe_install).await {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(
                phone_number_id = %req.phone_number_id,
                error = %err,
                "whatsapp_install: get_business_profile failed"
            );
            return Err(ServerError::BadRequest(format!(
                "WhatsApp Cloud API rejected the access token: {err}"
            )));
        }
    };

    // The Cloud API's GET /<phone_number_id> response doesn't always
    // echo `business_account_id` (it lives on the parent edge), so we
    // assert on the returned `id` matching the supplied phone number
    // id — this catches token-for-wrong-number mistakes — and we
    // trust the operator's `business_account_id` for tagging.  If the
    // upstream returns no `id`, fall through (the
    // `BusinessProfile::phone_number_id` default mirrors back the
    // request).
    if !profile.phone_number_id.is_empty() && profile.phone_number_id != req.phone_number_id {
        return Err(ServerError::BadRequest(format!(
            "validation returned phone_number_id='{}' but request asked for '{}'",
            profile.phone_number_id, req.phone_number_id
        )));
    }

    // 3. Encrypt access_token + app_secret under the tenant's DEK.
    let tenant_ctx = TenantContext::new(org_id);

    let access_token_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.access_token.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt access_token: {e}")))?;
    let app_secret_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.app_secret.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt app_secret: {e}")))?;

    let webhook_secret =
        req.webhook_secret_override.clone().unwrap_or_else(ah_bot_manager::fresh_jti);

    // 4. Create the tombstone channels row (every install rolls up to
    // a channels row — the registry invariant).
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(req.access_token.clone()),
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

    // 5. Persist the install row.  We carry:
    //    * `app_secret` (plaintext + encrypted) — the webhook handler
    //      reads the plaintext for signature verification; M2 retains
    //      it for the M1 flow.  TODO M3: drop plaintext copy.
    //    * `access_token` plaintext mirror so the M1 `install_to_org`
    //      path still works (the helper assumes UTF-8 access token
    //      bytes in `access_token_enc`).  Production M3 will swap this
    //      for a decrypt-on-read mode.
    let agent_reply_template = req.agent_reply_template.clone();
    let agent_reply_template_language =
        req.agent_reply_template_language.clone().unwrap_or_else(|| "en_US".to_string());

    let metadata = serde_json::json!({
        "webhook_secret": webhook_secret,
        "app_secret": req.app_secret,
        "verify_token": req.verify_token,
        "phone_number_id": req.phone_number_id,
        "business_account_id": req.business_account_id,
        "display_phone_number": profile.display_phone_number,
        "verified_name": profile.verified_name,
        "send_unbound_hint": req.send_unbound_hint,
        "agent_reply_template": agent_reply_template,
        "agent_reply_template_language": agent_reply_template_language,
        "access_token_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.nonce),
        "access_token_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&access_token_wrapped.ciphertext),
        "app_secret_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&app_secret_wrapped.nonce),
        "app_secret_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&app_secret_wrapped.ciphertext),
    });

    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
            // Slack stashes the team id here; WhatsApp's analogue is
            // the `phone_number_id` (per-install routing key).
            platform_org_id: req.phone_number_id.clone(),
            platform_base_url: None,
            // Mirror the access token bytes so M1's `install_to_org`
            // path still resolves the bearer at outbound time.  The
            // encrypted nonce/ciphertext pair lives in install_metadata.
            access_token_enc: req.access_token.as_bytes().to_vec(),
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

/// Construct a `ChatOrgInstall` stub the per-row resolver can use to
/// pick a wiremock-targeting test client at install-validate time.
fn stub_install_for_resolver(req: &InstallRequest) -> ah_bot_manager::ChatOrgInstall {
    ah_bot_manager::ChatOrgInstall {
        id: -1,
        channel_id: "stub".to_string(),
        channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
        platform_org_id: req.phone_number_id.clone(),
        platform_base_url: None,
        access_token_enc: req.access_token.as_bytes().to_vec(),
        org_id: req.org_id.clone(),
        installed_by_ah_user_id: req.org_id.clone(),
        installed_at: chrono::Utc::now().to_rfc3339(),
        revoked_at: None,
        install_metadata: Some(
            serde_json::json!({
                "phone_number_id": req.phone_number_id,
                "app_secret": req.app_secret,
                "business_account_id": req.business_account_id,
            })
            .to_string(),
        ),
        enterprise_id: None,
    }
}

/// Construct the `OrgInstall` the Cloud API client expects, carrying
/// the access_token + phone_number_id in the `extra` map.
fn build_probe_install(req: &InstallRequest) -> OrgInstall {
    let mut extra = HashMap::new();
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String(req.access_token.clone()),
    );
    extra.insert(
        "phone_number_id".to_string(),
        serde_json::Value::String(req.phone_number_id.clone()),
    );
    OrgInstall {
        id: "install-probe".to_string(),
        channel_type: WHATSAPP_CHANNEL_TYPE.to_string(),
        bot_handle: String::new(),
        org_id: req.org_id.clone(),
        extra,
    }
}

fn compose_webhook_url(state: &AppState, webhook_secret: &str) -> String {
    if let Some(base) = state.config.public_base_url.as_deref() {
        let base = base.trim_end_matches('/');
        return format!("{base}/api/v1/chat/whatsapp/webhook/{webhook_secret}");
    }
    // Fallback: render the path so the operator can prepend their
    // public hostname themselves.
    format!("/api/v1/chat/whatsapp/webhook/{webhook_secret}")
}

// ---------------------------------------------------------------------------
// M3: per-install observability endpoint
// ---------------------------------------------------------------------------

/// Query string parameters for
/// `GET /api/v1/chat/whatsapp/metrics?install_id=<id>`.
#[derive(Debug, Clone, Deserialize)]
pub struct MetricsQuery {
    /// Install row id whose counters to surface.  Required.
    pub install_id: i64,
}

/// Response body of the metrics endpoint.  Counter triple: session
/// vs template messages sent + rate-limit 429 hits.  All counters
/// are monotonically increasing since process start (in-memory; M4
/// will add persistence).
#[derive(Debug, Clone, Serialize)]
pub struct MetricsResponse {
    /// Install id the counters are for (echoed for clarity).
    pub install_id: i64,
    /// Free-form text messages sent through the Cloud API.
    pub session_messages_sent: u64,
    /// Pre-approved template messages sent through the Cloud API.
    pub template_messages_sent: u64,
    /// Cloud API 429 responses observed against this install.
    pub rate_limit_hits: u64,
}

/// `GET /api/v1/chat/whatsapp/metrics?install_id=<id>` — surface the
/// per-install observability counters maintained by the M3 production
/// dispatcher.  Counters are in-memory + reset on AH restart.
///
/// `install_id` is a caller-supplied sequential primary key, so it is
/// trivially enumerable and cannot itself be the authorization. The
/// counters describe another tenant's messaging volume, which is not
/// ours to disclose, so the install is resolved through
/// [`super::chat_install_access::require_install`] first: an id outside
/// the caller's tenant, or one belonging to a different network, is
/// indistinguishable from an id that does not exist.
pub async fn metrics(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    axum::extract::Query(query): axum::extract::Query<MetricsQuery>,
) -> Result<Json<MetricsResponse>, ServerError> {
    super::chat_install_access::require_install(
        &state,
        &tenant,
        WHATSAPP_CHANNEL_TYPE,
        query.install_id,
    )
    .await?;
    let (session, template, rl) = state.whatsapp_metrics.snapshot(query.install_id);
    Ok(Json(MetricsResponse {
        install_id: query.install_id,
        session_messages_sent: session,
        template_messages_sent: template,
        rate_limit_hits: rl,
    }))
}
