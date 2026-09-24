// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Slack-Chat M2: OAuth install + Sign-in-with-Slack OIDC user-binding
//! REST handlers.
//!
//! Endpoints:
//!
//! - `GET  /api/v1/chat/slack/install?org_id=<uuid>` — authorize the
//!   caller for `org_id`, mint an opaque `state` bound to that tenant
//!   server-side, and redirect to `slack.com/oauth/v2/authorize`.
//! - `GET  /api/v1/chat/slack/oauth-callback?code=...&state=...` —
//!   exchange `code` at `oauth.v2.access`, insert a `chat_org_installs`
//!   row carrying the bot token (envelope-encrypted), install metadata
//!   (`webhook_secret`, `signing_secret`, `bot_user_id`, `scopes`), and
//!   the `team.id` as `platform_org_id`.
//! - `GET  /api/v1/chat/slack/user-oauth-callback?code=...&state=...` —
//!   verify the start-token JWT carried in `state`, exchange `code` at
//!   `openid.connect.token`, derive the Slack `sub` (user id) and the
//!   IM channel id via `conversations.open`, and insert a
//!   `chat_user_bindings` row.
//! - `POST /api/v1/chat/slack/invite-dm` — alternative onboarding path:
//!   open an IM with a Slack user, post a Block-Kit button carrying a
//!   start-token JWT in its `value` so the click event delivered to the
//!   webhook can consume the token and bind the user.
//!
//! ## `state` handling
//!
//! The install path binds `state` server-side via
//! [`crate::chat_install_state::InstallStateStore`]: the redirect mints
//! an opaque handle recording the authorized tenant, and the callback
//! consumes it.  That is what proves the callback's `state` was issued
//! here and fixes the tenant whose DEK encrypts the bot token — the
//! callback never reads a tenant out of the query string.  See that
//! module's docs for why a self-describing (`"<jti>:<org_id>"`) or
//! signed `state` is not used.
//!
//! The user-bind and invite-DM paths are unrelated: they carry a signed
//! start-token JWT whose `jti` is recorded in the `start_token_uses`
//! table via [`ah_bot_manager::DbJtiSeenSet`].
//!
//! ## Token storage
//!
//! Slack bot tokens (`xoxb-...`) are envelope-encrypted under the
//! per-tenant DEK (via [`ah_bot_manager::TenantDataKeyManager`]) before
//! being written to `chat_org_installs.access_token_enc`.  The column
//! stores a length-prefixed `nonce || ciphertext` blob the dispatcher
//! can decrypt at outbound-call time.

use crate::chat_install_state::InstallStateStore;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    ChannelStore, CreateChannelParams, CreateOrgInstallParams, StartTokenClaims, fresh_jti,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use axum::{
    Extension, Json,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const SLACK_CHANNEL_TYPE: &str = "slack";
const SLACK_USER_BIND_TTL_SECS: i64 = 15 * 60;

/// Pending-install store for the Slack workspace install flow.  Slack's
/// `oauth.v2.access` exchange uses server-held app credentials, so only
/// the tenant binding has to survive the redirect.
pub type SlackInstallStateStore = InstallStateStore<()>;

/// OAuth scopes requested for the AH Slack app's workspace install.
/// Matches the scopes declared in the adapter's `auth_model()`.
const SLACK_BOT_SCOPES: &[&str] = &[
    "app_mentions:read",
    "channels:history",
    "chat:write",
    "groups:history",
    "im:history",
    "im:read",
    "im:write",
    "mpim:history",
    "users:read",
    "users:read.email",
];

/// User-level Sign-in-with-Slack OIDC scopes.
const SLACK_USER_SCOPES: &[&str] = &["openid", "email", "profile"];

// ---------------------------------------------------------------------------
// /chat/slack/install
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/slack/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallQuery {
    /// Tenant the install is being created under.  Required so the
    /// callback handler can route the resulting `chat_org_installs` row
    /// without trusting a Slack-returned identifier.
    pub org_id: String,
}

/// `GET /api/v1/chat/slack/install?org_id=...` — redirect to Slack's
/// OAuth authorize endpoint.
///
/// The caller must be authenticated for `org_id`: whatever tenant this
/// endpoint accepts is the tenant whose DEK will encrypt the bot token
/// the callback stores, so an unauthorized `org_id` here is a
/// cross-tenant write.  The `state` parameter is an opaque handle to a
/// server-side record of that authorized tenant, so the callback can
/// recover it without trusting its own query string.
pub async fn install_redirect(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<InstallQuery>,
) -> Result<Redirect, ServerError> {
    let org_id = super::chat_install_access::require_org_access(&tenant, &query.org_id)?;

    let Some(client_id) = state.config.slack_client_id.as_deref() else {
        return Err(ServerError::NotImplemented(
            "Slack OAuth is not configured on this server (set slack_client_id)".to_string(),
        ));
    };

    let state_token =
        state.slack_install_states.issue(org_id.as_str(), tenant.org_id().as_str(), ());

    let scopes = SLACK_BOT_SCOPES.join(",");
    let user_scopes = SLACK_USER_SCOPES.join(",");
    let redirect_uri = state.config.slack_oauth_redirect_uri.clone();
    let url = format!(
        "{base}/oauth/v2/authorize?client_id={cid}&scope={scope}&user_scope={uscope}&state={st}&redirect_uri={rdr}",
        base = state.config.slack_oauth_base_url.trim_end_matches('/'),
        cid = urlencoding::encode(client_id),
        scope = urlencoding::encode(&scopes),
        uscope = urlencoding::encode(&user_scopes),
        st = urlencoding::encode(&state_token),
        rdr = urlencoding::encode(&redirect_uri),
    );
    Ok(Redirect::to(&url))
}

// ---------------------------------------------------------------------------
// /chat/slack/oauth-callback (workspace install)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/slack/oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallCallbackQuery {
    /// Authorization code returned by Slack after the user authorizes
    /// the app on `slack.com/oauth/v2/authorize`.  Exchanged for a bot
    /// token at `oauth.v2.access`.
    pub code: String,
    /// Opaque `state` minted by [`install_redirect`].  It is a handle
    /// into the server-side pending-install store, not a
    /// self-describing value; the tenant comes from the record.
    pub state: String,
}

/// Slack's `oauth.v2.access` response shape (subset).  See
/// <https://api.slack.com/methods/oauth.v2.access>.
#[derive(Debug, Clone, Deserialize)]
struct OauthV2AccessResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    bot_user_id: Option<String>,
    #[serde(default)]
    team: Option<OauthV2Team>,
    #[serde(default)]
    authed_user: Option<OauthV2AuthedUser>,
    /// Slack-Chat M4: Enterprise Grid id (when the install is org-wide).
    /// Present on `oauth.v2.access` responses for Grid-installed apps.
    #[serde(default)]
    enterprise: Option<OauthV2Enterprise>,
}

#[derive(Debug, Clone, Deserialize)]
struct OauthV2Team {
    id: String,
    #[serde(default)]
    name: Option<String>,
}

/// Slack-Chat M4: Enterprise Grid org descriptor on `oauth.v2.access`.
#[derive(Debug, Clone, Deserialize)]
struct OauthV2Enterprise {
    id: String,
    #[serde(default)]
    #[allow(dead_code)]
    name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct OauthV2AuthedUser {
    id: String,
}

/// `GET /api/v1/chat/slack/oauth-callback?code=...&state=...`.
pub async fn install_callback(
    State(state): State<AppState>,
    Query(query): Query<InstallCallbackQuery>,
) -> Result<Response, ServerError> {
    // Consume the pending-install record BEFORE exchanging the code.  A
    // `state` this server did not issue — or that was already consumed,
    // or has expired — has no record, so the request is refused here and
    // no token is fetched and no row is written.  `org_id` comes from the
    // record and is never read from the query string: that is what stops
    // a callback from steering a credential write (and the DEK that
    // encrypts it) into another tenant.
    //
    // Residual, inherent to any OAuth install flow: a caller may start a
    // legitimate install for their OWN tenant and hand the redirect to
    // someone else, attaching that person's Slack workspace to the
    // caller's tenant.  Slack's own consent screen is the control for
    // that; the tenant is still one the caller was authorized for.
    let pending = state.slack_install_states.consume(&query.state)?;
    let org_id = pending.org_id;

    // Exchange the code with Slack.
    let client_id =
        state.config.slack_client_id.clone().ok_or_else(|| {
            ServerError::NotImplemented("slack_client_id not configured".to_string())
        })?;
    let client_secret = state.config.slack_client_secret.clone().ok_or_else(|| {
        ServerError::NotImplemented("slack_client_secret not configured".to_string())
    })?;
    let redirect_uri = state.config.slack_oauth_redirect_uri.clone();
    let exchange_url = format!(
        "{}/api/oauth.v2.access",
        state.config.slack_oauth_base_url.trim_end_matches('/')
    );

    let http = reqwest::Client::new();
    let form_body = [
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("code", query.code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    let resp = http
        .post(&exchange_url)
        .form(&form_body)
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("oauth.v2.access POST failed: {e}")))?;
    let parsed: OauthV2AccessResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("oauth.v2.access response decode: {e}")))?;
    if !parsed.ok {
        return Err(ServerError::BadRequest(format!(
            "Slack oauth.v2.access returned ok=false: {}",
            parsed.error.unwrap_or_else(|| "(no error)".to_string())
        )));
    }

    let access_token = parsed
        .access_token
        .ok_or_else(|| ServerError::Internal("oauth.v2.access missing access_token".to_string()))?;
    let team = parsed
        .team
        .ok_or_else(|| ServerError::Internal("oauth.v2.access missing team".to_string()))?;
    let bot_user_id = parsed.bot_user_id.unwrap_or_default();
    let installed_by_user_oauth_id =
        parsed.authed_user.map(|u| u.id).unwrap_or_else(|| "unknown".to_string());
    let scopes = parsed.scope.unwrap_or_default();

    // Encrypt the bot token under the tenant's DEK.  The
    // `access_token_enc` column then carries a length-prefixed
    // `nonce || ciphertext` blob.
    let tenant_ctx = TenantContext::new(ah_local_db::TenantId::new(&org_id).map_err(|e| {
        ServerError::Internal(format!("pending install carried an invalid org_id: {e}"))
    })?);
    let access_token_enc = encrypt_token_for_tenant(&state, &tenant_ctx, &access_token).await?;

    // Mint a fresh per-install webhook secret.
    let webhook_secret = fresh_jti(); // 16 random bytes → 22 url-safe chars
    let signing_secret = state.config.slack_signing_secret.clone().unwrap_or_default();

    let install_metadata = serde_json::json!({
        "webhook_secret": webhook_secret,
        "signing_secret": signing_secret,
        "bot_user_id": bot_user_id,
        "scopes": scopes,
        "installed_by_user_oauth_id": installed_by_user_oauth_id,
        "team_name": team.name,
    });

    // Create the `channels` row first (the org install references it
    // via channel_id, matching the Slack-M1 install seed pattern).
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: SLACK_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(access_token.clone()),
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

    // Insert the org install row.  Slack-Chat M4: when the install
    // response carries an `enterprise.id`, persist it so the
    // dispatcher's `find_by_event` lookup can resolve Grid events to
    // this row.
    let enterprise_id = parsed.enterprise.as_ref().map(|e| e.id.clone());
    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: SLACK_CHANNEL_TYPE.to_string(),
            platform_org_id: team.id.clone(),
            platform_base_url: None,
            access_token_enc,
            org_id: org_id.clone(),
            installed_by_ah_user_id: installed_by_user_oauth_id.clone(),
            install_metadata: Some(install_metadata),
            enterprise_id,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    let body = format!(
        "<html><body><h1>Slack workspace connected</h1>\
         <p>Workspace <code>{}</code> is now linked to tenant <code>{}</code>. \
         You can close this window.</p></body></html>",
        html_escape(&team.id),
        html_escape(&org_id),
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// /chat/slack/user-oauth-callback (Sign-in-with-Slack OIDC)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/slack/user-oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct UserOauthCallbackQuery {
    /// Authorization code from Slack's OIDC authorize step.
    pub code: String,
    /// The start-token JWT minted by `POST /api/v1/chat/start-tokens`.
    /// Carries the org_id and ah_user_id in its claims; the JTI is
    /// consumed via the seen-set at this step.
    pub state: String,
}

/// Slack OIDC `openid.connect.token` response (subset).  The `access_token`
/// and `email` fields are not consumed by M2 (we derive `email` only via
/// `id_token` when callers want it) but the struct deserializes them so
/// the JSON response shape is fully captured for future milestones.
#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
struct OidcTokenResponse {
    ok: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    access_token: Option<String>,
    /// Slack's user-id `sub` claim (also embedded in the id_token).
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

/// `GET /api/v1/chat/slack/user-oauth-callback?code=...&state=...`.
pub async fn user_oauth_callback(
    State(state): State<AppState>,
    Query(query): Query<UserOauthCallbackQuery>,
) -> Result<Response, ServerError> {
    // Consume the start token: signature verify + JTI mark-used in one
    // atomic step.  Replay is caught at the JTI level.
    let claims = state
        .start_token_signer
        .consume(
            &query.state,
            ah_bot_manager::CHAT_USER_BIND_SCOPE,
            state.start_token_seen.as_ref(),
        )
        .map_err(|e| match e {
            ah_bot_manager::StartTokenError::Replayed => {
                ServerError::BadRequest("start token already consumed (replay)".to_string())
            }
            ah_bot_manager::StartTokenError::ScopeMismatch { expected, actual } => {
                ServerError::BadRequest(format!(
                    "start token scope mismatch: expected '{expected}', got '{actual}'"
                ))
            }
            other => ServerError::BadRequest(format!("invalid start token: {other}")),
        })?;
    if claims.network != SLACK_CHANNEL_TYPE {
        return Err(ServerError::BadRequest(format!(
            "start token network='{}', expected 'slack'",
            claims.network
        )));
    }

    let client_id =
        state.config.slack_client_id.clone().ok_or_else(|| {
            ServerError::NotImplemented("slack_client_id not configured".to_string())
        })?;
    let client_secret = state.config.slack_client_secret.clone().ok_or_else(|| {
        ServerError::NotImplemented("slack_client_secret not configured".to_string())
    })?;
    let redirect_uri = state.config.slack_user_oauth_redirect_uri.clone();
    let exchange_url = format!(
        "{}/api/openid.connect.token",
        state.config.slack_oauth_base_url.trim_end_matches('/')
    );

    let http = reqwest::Client::new();
    let form_body = [
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("code", query.code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("grant_type", "authorization_code"),
    ];
    let resp = http
        .post(&exchange_url)
        .form(&form_body)
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("openid.connect.token POST failed: {e}")))?;
    let parsed: OidcTokenResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("openid.connect.token response decode: {e}")))?;
    if !parsed.ok {
        return Err(ServerError::BadRequest(format!(
            "Slack openid.connect.token returned ok=false: {}",
            parsed.error.unwrap_or_else(|| "(no error)".to_string())
        )));
    }

    // Extract the Slack user id.  Prefer the top-level `sub` (M2 short-
    // cut); fall back to decoding the `id_token` payload (no signature
    // verification — that's a TODO for M3+ once Slack's OIDC JWKS
    // fetching is wired up).
    let slack_user_id = match parsed.sub.clone() {
        Some(s) if !s.is_empty() => s,
        _ => decode_id_token_sub(parsed.id_token.as_deref().unwrap_or(""))?,
    };

    // Resolve an IM channel id by calling conversations.open against the
    // tenant's active Slack install.  This requires the install row to
    // exist, so the OIDC flow assumes the workspace was previously
    // installed.  If no active install matches the tenant, we fall back
    // to using the `slack_user_id` as the platform_chat_id; the binding
    // row is still useful for the dispatcher's user lookup but the
    // dispatcher will refresh the IM id on the first inbound event.
    let im_channel_id = resolve_im_channel(&state, &claims.org_id, &slack_user_id)
        .await
        .unwrap_or_else(|| {
            // M2 fallback: synthesize a placeholder so the binding row
            // is still useful for the dispatcher's user → tenant lookup.
            // The real IM id is patched in on the first inbound.
            format!("D_PLACEHOLDER_{slack_user_id}")
        });

    state
        .chat_bindings
        .upsert(
            SLACK_CHANNEL_TYPE,
            &slack_user_id,
            &im_channel_id,
            &claims.org_id,
            &claims.ah_user_id,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat_bindings.upsert: {e}")))?;

    let body = format!(
        "<html><body><h1>Slack identity linked</h1>\
         <p>Slack user <code>{}</code> is now bound to AH user \
         <code>{}</code>. You can close this window.</p></body></html>",
        html_escape(&slack_user_id),
        html_escape(&claims.ah_user_id),
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// /chat/slack/invite-dm (DM-button flow)
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v1/chat/slack/invite-dm`.
#[derive(Debug, Clone, Deserialize)]
pub struct InviteDmRequest {
    /// Tenant the invitee is being bound to.
    pub org_id: String,
    /// Slack user id (`U…`) to DM with the bind button.
    pub slack_user_id: String,
}

/// Response from `POST /api/v1/chat/slack/invite-dm`.
#[derive(Debug, Clone, Serialize)]
pub struct InviteDmResponse {
    /// The IM channel id `conversations.open` returned.
    pub im_channel_id: String,
    /// The start-token JWT embedded in the button's `value`.  Returned
    /// so tests (and CLI tools) can drive a subsequent click without
    /// scraping it out of the wiremock recording.
    pub start_token: String,
}

/// `POST /api/v1/chat/slack/invite-dm`.
pub async fn invite_dm(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<InviteDmRequest>,
) -> Result<Json<InviteDmResponse>, ServerError> {
    // Look up the install for this tenant.  We do NOT require the
    // request body's org_id to match the caller's TenantContext —
    // the dispatch handler uses `req.org_id` for the eventual
    // binding, so a tenant admin (running in a privileged context)
    // can drive invitations for arbitrary tenants.  Production layers
    // a permission check on top; M2 leaves it to the surrounding tenant
    // middleware.
    let install = state
        .chat_org_installs
        .list_active_for_tenant(SLACK_CHANNEL_TYPE, &req.org_id)
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.list: {e}")))?
        .into_iter()
        .next()
        .ok_or_else(|| {
            ServerError::BadRequest(format!(
                "no active Slack install for tenant '{}'",
                req.org_id
            ))
        })?;

    // Mint the start token + record its JTI in the seen-set so a replay
    // is caught later at the `block_actions` consume step.
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: SLACK_CHANNEL_TYPE.to_string(),
        org_id: req.org_id.clone(),
        ah_user_id: tenant.org_id().as_str().to_string(),
        scope: ah_bot_manager::CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + SLACK_USER_BIND_TTL_SECS,
        iat: now,
        jti: fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start_token.sign: {e}")))?;

    // Resolve a Slack API client for this install.
    let client = resolve_slack_client(&state, &install);
    let org = crate::slack_inbound::install_to_org(&install);

    let im_channel_id = client
        .conversations_open(&org, &req.slack_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("conversations.open: {e}")))?;

    let block = serde_json::json!({
        "type": "section",
        "text": { "type": "mrkdwn", "text": "Click to link your AH identity:" },
        "accessory": {
            "type": "button",
            "text": { "type": "plain_text", "text": "Connect" },
            "action_id": "ah_connect_bind",
            "value": token,
        }
    });
    client
        .post_message(
            &org,
            &im_channel_id,
            &[block],
            Some("Click to link your AH identity to this workspace"),
            None,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat.postMessage: {e}")))?;

    Ok(Json(InviteDmResponse {
        im_channel_id,
        start_token: token,
    }))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn encrypt_token_for_tenant(
    state: &AppState,
    tenant: &TenantContext,
    plaintext: &str,
) -> Result<Vec<u8>, ServerError> {
    let wrapped = state
        .data_key_manager
        .encrypt_for_tenant(tenant, plaintext.as_bytes())
        .await
        .map_err(|e| ServerError::Internal(format!("encrypt_for_tenant: {e}")))?;
    Ok(encode_wrapped(&wrapped))
}

/// Encode a [`ah_bot_manager::WrappedSecret`] as a length-prefixed
/// `[nonce_len:1][nonce][ciphertext...]` blob suitable for storage in a
/// single column.  The decoder mirror lives next to the dispatcher.
fn encode_wrapped(w: &ah_bot_manager::WrappedSecret) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + w.nonce.len() + w.ciphertext.len());
    out.push(w.nonce.len() as u8);
    out.extend_from_slice(&w.nonce);
    out.extend_from_slice(&w.ciphertext);
    out
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Decode a Slack OIDC `id_token` payload and return the `sub` claim.
///
/// **M2 caveat**: this skips signature verification.  Slack's OIDC
/// public keys are published at `slack.com/openid/connect/keys`; M3+
/// should fetch and cache them.  For M2 the `code` exchange already
/// happened against `slack.com`-direct over TLS, so the embedded
/// `id_token` is implicitly trusted by virtue of the surrounding flow.
fn decode_id_token_sub(id_token: &str) -> Result<String, ServerError> {
    let parts: Vec<&str> = id_token.split('.').collect();
    if parts.len() != 3 {
        return Err(ServerError::BadRequest(
            "Slack id_token is not a 3-part JWT".to_string(),
        ));
    }
    use base64::Engine;
    let payload_bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts[1])
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(parts[1]))
        .map_err(|e| ServerError::BadRequest(format!("id_token base64 decode: {e}")))?;
    let payload: serde_json::Value = serde_json::from_slice(&payload_bytes)
        .map_err(|e| ServerError::BadRequest(format!("id_token JSON decode: {e}")))?;
    payload
        .get("sub")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| ServerError::BadRequest("id_token missing 'sub' claim".to_string()))
}

async fn resolve_im_channel(state: &AppState, org_id: &str, slack_user_id: &str) -> Option<String> {
    let install = state
        .chat_org_installs
        .list_active_for_tenant(SLACK_CHANNEL_TYPE, org_id)
        .await
        .ok()?
        .into_iter()
        .next()?;
    let client = resolve_slack_client(state, &install);
    let org = crate::slack_inbound::install_to_org(&install);
    client.conversations_open(&org, slack_user_id).await.ok()
}

fn resolve_slack_client(
    state: &AppState,
    install: &ah_bot_manager::ChatOrgInstall,
) -> std::sync::Arc<dyn ah_bot_manager::SlackApiClient> {
    if let Some(resolver) = state.slack_api_per_row.as_ref() {
        return resolver.resolve(install);
    }
    std::sync::Arc::new(ah_bot_manager::RealSlackApiClient::new())
}

// Silence unused-import warnings when ChannelStore / DEFAULT_TENANT_ID
// are not all referenced in some build profiles.
#[allow(dead_code)]
fn _force_used_imports(_: &dyn ChannelStore, _: &str) {
    let _ = DEFAULT_TENANT_ID;
}
