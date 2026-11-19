// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Email-Channel M2: per-tenant mailbox install + revoke REST handlers.
//!
//! The file is named `email_oauth.rs` for consistency with the other
//! channels' OAuth handlers (`github_oauth.rs`, `gitlab_oauth.rs`,
//! `linear_oauth.rs`, `slack_oauth.rs`).  Email isn't strictly OAuth —
//! it's IMAP + SMTP credentials — but the surface area is parallel: an
//! admin POSTs credentials, AH validates them by attempting LOGIN /
//! NOOP, and persists an envelope-encrypted install row.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/email/install` — admin pastes IMAP + SMTP
//!   credentials.  AH validates by attempting `IMAP LOGIN` and
//!   `EHLO + AUTH PLAIN + NOOP + QUIT` against the supplied
//!   endpoints.  On success: encrypts both passwords with the tenant's
//!   DEK, inserts a `chat_org_installs` row with `channel_type="email"`,
//!   `platform_org_id=<bot_email_address>`, returns 200 with the
//!   install id + validation timestamp.  On failure: 400 with a
//!   diagnostic identifying which side (IMAP vs. SMTP) rejected.
//!
//! - `DELETE /api/v1/chat/email/install/{id}` — mark the install
//!   revoked.  M2 supports a single boot-time install per process, so
//!   the `MailboxPollLoop` task continues running until the next
//!   process restart — the revoke side-effect is durable in the DB but
//!   the in-process task is not stopped (M3's `OrgInstallSupervisor`
//!   adds the stop-signal infrastructure).  The revoke handler returns
//!   204 for an owned email installation, or 404 for an inaccessible ID.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CreateChannelParams, CreateOrgInstallParams, EMAIL_CHANNEL_TYPE, RealEmailApiClient,
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Request body for `POST /api/v1/chat/email/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// UUID of the tenant the install is being created under.
    pub org_id: String,
    /// The bot's mailbox address — the `From:` on outbound replies and
    /// the address users send `/bind <token>` to.
    pub bot_email_address: String,
    /// IMAP host (e.g. `imap.acme.com`).
    pub imap_host: String,
    /// IMAP port.  Production is typically 993 (TLS); the M2 validation
    /// path is plaintext only and adapters supplying TLS-only hosts
    /// here will see the IMAP LOGIN error surfaced in the 400 response.
    pub imap_port: u16,
    /// IMAP username.
    pub imap_username: String,
    /// IMAP password (plaintext — encrypted before persist).
    pub imap_password: String,
    /// SMTP host.
    pub smtp_host: String,
    /// SMTP port.
    pub smtp_port: u16,
    /// SMTP username.
    pub smtp_username: String,
    /// SMTP password (plaintext — encrypted before persist).
    pub smtp_password: String,
    /// When `true`, the SMTP validation skips `AUTH PLAIN` (matches the
    /// Mailpit-style no-auth listener).  Defaults to false.
    #[serde(default)]
    pub smtp_plaintext: bool,
    /// When set, override the AH-managed webhook secret.  Useful for
    /// tests that want to predict the routing token; production omits.
    #[serde(default)]
    pub webhook_secret_override: Option<String>,
}

/// Response from a successful install.
#[derive(Debug, Clone, Serialize)]
pub struct InstallResponse {
    /// The newly-created `chat_org_installs` row id.
    pub install_id: i64,
    /// RFC 3339 timestamp at which the IMAP + SMTP credentials were
    /// validated.
    pub validated_at: String,
}

/// Error envelope returned on 400.
#[derive(Debug, Clone, Serialize)]
pub struct InstallErrorBody {
    /// Human-readable error message.
    pub error: String,
}

/// `POST /api/v1/chat/email/install`.
pub async fn install(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Json(req): Json<InstallRequest>,
) -> Result<Json<InstallResponse>, ServerError> {
    // Validate request body.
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
    if req.bot_email_address.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "bot_email_address is required".to_string(),
        ));
    }
    // An agent mailbox on this deployment's own inbound mail domain
    // (`{slug}.{purpose}@{mail-domain}`) is not an IMAP mailbox: inbound
    // purpose dispatch hands mail for it to the email install whose
    // `bot_email_address` it is, across tenants
    // (`inbound_email::handlers::EmailChannelHandler`). Letting any tenant
    // admin claim such an address here would let them receive another
    // user's agent mail, or block it by making the mailbox ambiguous.
    // Agent mailboxes are provisioned by the deployment, not by this
    // endpoint.
    if matches!(
        crate::inbound_email::envelope::EnvelopeRecipient::route(
            req.bot_email_address.trim(),
            state.inbound_email.settings().address_template.as_ref(),
        )
        .route,
        crate::inbound_email::envelope::RecipientRoute::Mailbox(_)
    ) {
        return Err(ServerError::BadRequest(
            "bot_email_address is an agent mailbox of this deployment's inbound mail domain; \
             it cannot be installed as an IMAP mailbox"
                .to_string(),
        ));
    }
    if req.imap_host.trim().is_empty() || req.smtp_host.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "imap_host and smtp_host are required".to_string(),
        ));
    }

    // 1. IMAP LOGIN check.
    if let Err(err) = RealEmailApiClient::validate_imap_credentials(
        &req.imap_host,
        req.imap_port,
        &req.imap_username,
        &req.imap_password,
    )
    .await
    {
        return Err(ServerError::BadRequest(format!("IMAP LOGIN failed: {err}")));
    }

    // 2. SMTP NOOP check (with optional AUTH PLAIN).
    if let Err(err) = RealEmailApiClient::validate_smtp_credentials(
        &req.smtp_host,
        req.smtp_port,
        &req.smtp_username,
        &req.smtp_password,
        req.smtp_plaintext,
    )
    .await
    {
        return Err(ServerError::BadRequest(format!("SMTP auth failed: {err}")));
    }

    let tenant_ctx = TenantContext::new(org_id);

    // 3. Encrypt the passwords under the tenant's DEK.
    let imap_password_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.imap_password.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt imap password: {e}")))?;
    let smtp_password_wrapped = state
        .data_key_manager
        .encrypt_for_tenant(&tenant_ctx, req.smtp_password.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt smtp password: {e}")))?;

    let webhook_secret =
        req.webhook_secret_override.clone().unwrap_or_else(ah_bot_manager::fresh_jti);

    // 4. Create the tombstone channels row (every install rolls up to a
    // channels row — that's the registry's invariant).
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: EMAIL_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from_utf8_lossy(b"email-install-placeholder").into_owned()),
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

    // 5. Persist the install row.  Encrypted password material is
    // base64-encoded into the JSON metadata column so it can round-trip
    // through the `serde_json::Value` API.  We also include the M2
    // bot_email_address, IMAP/SMTP host:port, and the webhook routing
    // secret reserved for M3's relay-mode endpoint.
    let metadata = serde_json::json!({
        "bot_email_address": req.bot_email_address,
        "imap_host": req.imap_host,
        "imap_port": req.imap_port,
        "imap_username": req.imap_username,
        "imap_password_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&imap_password_wrapped.nonce),
        "imap_password_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&imap_password_wrapped.ciphertext),
        "smtp_host": req.smtp_host,
        "smtp_port": req.smtp_port,
        "smtp_username": req.smtp_username,
        "smtp_password_enc_nonce": base64::engine::general_purpose::STANDARD.encode(&smtp_password_wrapped.nonce),
        "smtp_password_enc_ciphertext": base64::engine::general_purpose::STANDARD.encode(&smtp_password_wrapped.ciphertext),
        "smtp_plaintext": req.smtp_plaintext,
        "webhook_secret": webhook_secret,
    });

    let install_row = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: EMAIL_CHANNEL_TYPE.to_string(),
            platform_org_id: req.bot_email_address.clone(),
            platform_base_url: None,
            // The "access token" column is unused for email — the IMAP
            // and SMTP password ciphertexts live in install_metadata.
            // We store a marker so the column is non-empty (it's NOT
            // NULL in the schema).
            access_token_enc: b"email-install".to_vec(),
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

/// `DELETE /api/v1/chat/email/install/{id}`.
pub async fn revoke(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    super::chat_install_access::require_install(&state, &tenant, "email", id).await?;
    state
        .chat_org_installs
        .revoke_in_org(tenant.org_id().as_str(), id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.revoke_in_org: {e}")))?;
    // Email-Channel M3: signal the per-install poll worker to stop.
    if let Some(supervisor) = state.email_supervisor.as_ref() {
        supervisor.stop_install(id).await;
    }
    Ok(StatusCode::NO_CONTENT)
}
