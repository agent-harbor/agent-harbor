// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M6 (Telegram-Chat initiative): REST endpoints for the network-
//! agnostic deep-link onboarding flow.
//!
//! Endpoints:
//! - `POST /api/v1/chat/start-tokens` — mint a fresh start token for
//!   the authenticated user on the given `network`.  Response carries a
//!   pre-rendered deep-link URL the WebUI displays directly.
//! - `GET /api/v1/chat/bindings` — list the authed user's bindings.
//!   Supports optional `?network=` and `?org_id=` query filters.
//! - `GET /api/v1/chat/bindings/{id}` — fetch one row by primary key.
//! - `DELETE /api/v1/chat/bindings/{id}` — revoke by primary key.
//!
//! All endpoints are tenant-scoped via [`TenantContext`].  The
//! `ah_user_id` claim baked into start tokens is sourced from the
//! request's tenant context.
//!
//! Renamed from `telegram_onboarding.rs` in M6 with the route + body
//! shape changes documented in `External-Conversation-Routing.md`.

use crate::channel_inbound::CHAT_USER_BIND_SCOPE;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    ChatUserBinding, ConversationalChannel, OnboardingStrategy, OrgInstall, StartTokenClaims,
};
use ah_local_db::TenantContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Networks the M6 onboarding flow accepts.  Cleanly enumerated so the
/// handler returns a deterministic 400 for unknown values rather than
/// minting a token that can never be used.  Slack-Chat M2 added
/// `"slack"`: the response shape is the same envelope but with an
/// `authorize_url` (OIDC) instead of a `deep_link` (Telegram-style).
const SUPPORTED_NETWORKS: &[&str] = &[
    "telegram", "slack", "github", "gitlab", "linear", "email", "whatsapp", "irc", "zulip",
    "matrix",
];

/// Request body for `POST /api/v1/chat/start-tokens`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateStartTokenRequest {
    /// Network this token is bound to (`"telegram"`, `"slack"`, ...).
    /// Slack-Chat M2 adds `"slack"` support.
    pub network: String,
    /// Optional override for the token TTL in seconds.  Capped server-
    /// side at 1 hour to limit replay window.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
    /// Optional branded-bot channels row id the token must be consumed
    /// against.  When `Some`, the dispatcher rejects the token if the
    /// inbound `/start` arrives on any other row.  When `None`, the
    /// token routes through the platform bot.
    ///
    /// Validation: when set, the row must exist, be owned by the
    /// caller's tenant, and have a `channel_type` matching the
    /// requested `network`.
    #[serde(default)]
    pub channel_id: Option<String>,
    /// Optional tenant override for the user-bind flow.  When `None`,
    /// defaults to the authed [`TenantContext`]'s tenant id.  When
    /// `Some` it must equal the authed tenant id — cross-tenant
    /// user-bind mints are rejected 403 (there is no cross-tenant admin
    /// role on this request path; see [`resolve_target_tenant`]).  This
    /// mirrors the guard the project-token and room-token mint handlers
    /// already enforce.  Telegram path ignores this field.
    #[serde(default)]
    pub org_id: Option<String>,
}

/// Response from `POST /api/v1/chat/start-tokens`.
///
/// Network-specific fields are mutually exclusive: Telegram uses
/// `deep_link` + `open_chat_url`; Slack uses `authorize_url` +
/// `callback_state`.  Both networks return `token` and `expires_at`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateStartTokenResponse {
    /// The raw JWT.
    pub token: String,
    /// Pre-rendered deep-link URL ready for the web UI to display.
    /// Telegram-specific: `t.me/<bot>?start=<token>`.  `None` for
    /// OAuth networks (Slack).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deep_link: Option<String>,
    /// URL that opens an existing private chat with the bot for the
    /// authenticated user.  Used by the WebUI's "Open chat" affordance
    /// post-binding.  Telegram-specific.  `None` for OAuth networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_chat_url: Option<String>,
    /// OAuth `authorize_url` the WebUI opens in a new tab.  Set for
    /// `network = "slack"` (Sign-in-with-Slack OIDC); `None` for
    /// deep-link networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    /// The `state` parameter Slack will round-trip back to the OAuth
    /// callback.  Identical to the JWT for the Slack path so the
    /// callback can verify it via `StartTokenSigner::consume`.  `None`
    /// for deep-link networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback_state: Option<String>,
    /// Email-Channel M2: human-readable instructions the WebUI shows
    /// the user alongside the deep link.  `None` for non-email
    /// networks.  The first entry is the canonical "click the link or
    /// send the email manually" message; subsequent entries are
    /// network-specific tips.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<Vec<String>>,
    /// Unix-seconds expiry.
    pub expires_at: i64,
}

const MAX_TTL_SECS: i64 = 60 * 60;
const DEFAULT_TTL_SECS: i64 = 15 * 60;

/// Resolve the tenant a user-bind start token is minted for, enforcing
/// the cross-tenant authorization boundary.
///
/// The `org_id` claim baked into a user-bind JWT scopes the resulting
/// chat-identity binding to that tenant.  An authenticated caller must
/// only ever mint tokens for their own tenant: there is no cross-tenant
/// admin role wired into this request path (the only `is_platform_admin`
/// concept lives on the separate hosted-platform auth surface and is not
/// available here).  When `req.org_id` is `Some(t)` and `t` differs
/// from the authed tenant we reject with 403 — mirroring the guard the
/// sibling project-token (`chat_projects.rs`) and room-token
/// (`chat_rooms.rs`) mint handlers already enforce.  When it is `None`
/// we default to the authed tenant.
fn resolve_target_tenant(
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<String, ServerError> {
    let authed_tenant_id = tenant.org_id().as_str().to_string();
    let target_tenant_id = req.org_id.clone().unwrap_or_else(|| authed_tenant_id.clone());
    if target_tenant_id != authed_tenant_id {
        return Err(ServerError::Forbidden(format!(
            "cannot mint a start-token for tenant '{target_tenant_id}' from authed tenant '{authed_tenant_id}'"
        )));
    }
    Ok(target_tenant_id)
}

/// `POST /api/v1/chat/start-tokens`.
pub async fn create_start_token(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateStartTokenRequest>,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    // Validate the network.  Telegram-Chat M6 originally only shipped
    // Telegram; Slack-Chat M2 added Slack support with a different
    // response shape (OAuth authorize_url vs deep_link).
    if !SUPPORTED_NETWORKS.contains(&req.network.as_str()) {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: {:?}",
            req.network, SUPPORTED_NETWORKS
        )));
    }

    // Slack-Chat M2: Slack uses a separate code path that mints an
    // OIDC-style `authorize_url` instead of a `t.me` deep-link.
    if req.network == "slack" {
        return create_slack_start_token(&state, &tenant, &req).await;
    }

    // GitHub-Channel M2: GitHub uses an OAuth `authorize_url` (Sign in
    // with GitHub) like Slack but with different scopes and endpoint.
    if req.network == "github" {
        return create_github_start_token(&state, &tenant, &req).await;
    }

    // GitLab-Channel M2: GitLab user-bind flow uses an OIDC variant of
    // the OAuth `authorize_url`.  The `platform_base_url` + client
    // credentials come from the per-tenant install row (resolved by
    // `org_id`), not from server config — every install has its
    // own `(base_url, client_id, client_secret)` tuple captured at
    // install time.
    if req.network == "gitlab" {
        return create_gitlab_start_token(&state, &tenant, &req).await;
    }

    // Linear-Channel M2: Linear user-bind flow uses an OAuth
    // `authorize_url`.  Linear is SaaS-only so the client credentials
    // come from server config (the AH-owned Linear app).
    if req.network == "linear" {
        return create_linear_start_token(&state, &tenant, &req).await;
    }

    // Email-Channel M2: email user-bind flow returns a `mailto:` deep
    // link.  The user clicks it (their mail client populates Subject
    // with `/bind <jwt>`) or sends the email manually; the dispatcher's
    // `/bind` handler consumes the token.
    if req.network == "email" {
        return create_email_start_token(&state, &tenant, &req).await;
    }

    // WhatsApp-Channel M2: WhatsApp user-bind flow returns a `wa.me`
    // deep link the user taps to draft a `/bind <token>` message to
    // the bot's phone number.  The dispatcher's `/bind` handler then
    // consumes the token + inserts the `chat_user_bindings` row keyed
    // by the sender's E.164 phone.
    if req.network == "whatsapp" {
        return create_whatsapp_start_token(&state, &tenant, &req).await;
    }

    // IRC-Channel M2: IRC user-bind flow returns an instruction string
    // telling the user to PM the bot `/bind <token>`.  IRC has no
    // universal deep-link scheme, so the response carries an
    // `instructions` array.  The dispatcher's PM handler consumes the
    // token + inserts the `chat_user_bindings` row keyed by either
    // the sender's `account` IRCv3 tag (preferred) or their nick.
    if req.network == "irc" {
        return create_irc_start_token(&state, &tenant, &req).await;
    }

    // Zulip-Channel M2: Zulip user-bind flow returns an instruction
    // string telling the user to DM the bot on the realm with body
    // `/bind <token>`.  No universal Zulip deep-link scheme, so the
    // response carries an `instructions` array.  The dispatcher's DM
    // handler consumes the token + inserts `chat_user_bindings` keyed
    // by the sender's numeric Zulip `user_id`.
    if req.network == "zulip" {
        return create_zulip_start_token(&state, &tenant, &req).await;
    }

    // Matrix-Channel M2: Matrix user-bind flow returns an instruction
    // string telling the user to DM the bot at the bot's mxid with
    // body `/bind <token>`.  No universal Matrix client deep-link
    // scheme (matrix.to URIs aren't actionable without a registered
    // client handler), so the response carries an `instructions`
    // array.  The dispatcher's DM handler consumes the token and
    // inserts `chat_user_bindings` keyed by the sender's full mxid
    // (e.g. `@alice:matrix.org` — cross-homeserver identities are
    // first-class).
    if req.network == "matrix" {
        return create_matrix_start_token(&state, &tenant, &req).await;
    }

    // M5: when `channel_id` is set, mint a branded-bot-scoped start
    // token; otherwise fall through to the platform-bot path.
    let (api, bot_channel_id) = if let Some(channel_id) = req.channel_id.as_deref() {
        let masked = state
            .channel_store
            .get(&tenant, channel_id)
            .await
            .map_err(|e| ServerError::Internal(format!("channel_store.get: {e}")))?
            .ok_or_else(|| ServerError::NotFound(format!("channel '{channel_id}' not found")))?;
        if masked.record.channel_type != req.network {
            return Err(ServerError::BadRequest(format!(
                "channel '{channel_id}' is type '{}' but request network is '{}'",
                masked.record.channel_type, req.network,
            )));
        }
        if masked.record.purpose.as_deref() == Some("platform") {
            return Err(ServerError::BadRequest(
                "platform-bot channels do not accept tenant-scoped start tokens; \
                 omit `channel_id` to use the shared platform bot"
                    .to_string(),
            ));
        }
        let row = crate::bot_supervisor::supervisor_row_for_handler(&masked.record, channel_id);
        let api = resolve_row_api_client(&state, &tenant, &row).await?;
        (api, Some(channel_id.to_string()))
    } else {
        let Some(api) = state.platform_telegram_client.clone() else {
            return Err(ServerError::NotImplemented(
                "platform Telegram bot is not configured".to_string(),
            ));
        };
        (api, None)
    };

    let bot = api
        .get_me()
        .await
        .map_err(|e| ServerError::Internal(format!("getMe on bot failed: {e}")))?;

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let ah_user_id = tenant.org_id().as_str().to_string();
    let claims = StartTokenClaims {
        network: req.network.clone(),
        org_id: tenant.org_id().as_str().to_string(),
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // Render the deep-link via the ConversationalChannel trait so the
    // URL math lives on the per-network adapter rather than baked into
    // the REST layer.  M6 only supports Telegram; future networks add
    // a branch to `render_onboarding_urls`.
    let install = OrgInstall {
        id: claims.bot_channel_id.clone().unwrap_or_else(|| "platform-bot".to_string()),
        channel_type: req.network.clone(),
        bot_handle: bot.username.clone(),
        org_id: tenant.org_id().as_str().to_string(),
        extra: HashMap::new(),
    };
    let (deep_link, open_chat_url) = render_onboarding_urls(req.network.as_str(), &install, &token)
        .ok_or_else(|| {
            ServerError::Internal(format!(
                "no ConversationalChannel impl for network '{}'",
                req.network
            ))
        })?;

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: Some(deep_link),
        open_chat_url: Some(open_chat_url),
        authorize_url: None,
        callback_state: None,
        instructions: None,
        expires_at: claims.exp,
    }))
}

/// Slack-Chat M2: mint a Sign-in-with-Slack start token and return the
/// OIDC authorize URL.  The `state` parameter Slack will round-trip is
/// the JWT itself, so the OAuth callback handler can consume it via
/// [`StartTokenSigner::consume`].
async fn create_slack_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let client_id =
        state.config.slack_client_id.clone().ok_or_else(|| {
            ServerError::NotImplemented("slack_client_id not configured".to_string())
        })?;

    let ah_user_id = tenant.org_id().as_str().to_string();
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "slack".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // Build the Sign-in-with-Slack authorize URL.  Scopes are the user-
    // level OIDC subset; the workspace-level OAuth flow uses
    // `/api/v1/chat/slack/install` instead.
    let scope = "openid email profile";
    let redirect_uri = state.config.slack_user_oauth_redirect_uri.clone();
    let authorize_url = format!(
        "{base}/openid/connect/authorize?response_type=code&scope={scope}&client_id={cid}&state={st}&redirect_uri={rdr}",
        base = state.config.slack_oauth_base_url.trim_end_matches('/'),
        scope = urlencoding::encode(scope),
        cid = urlencoding::encode(&client_id),
        st = urlencoding::encode(&token),
        rdr = urlencoding::encode(&redirect_uri),
    );

    Ok(Json(CreateStartTokenResponse {
        token: token.clone(),
        deep_link: None,
        open_chat_url: None,
        authorize_url: Some(authorize_url),
        callback_state: Some(token),
        instructions: None,
        expires_at: claims.exp,
    }))
}

/// GitHub-Channel M2: mint a Sign-in-with-GitHub start token and return
/// the OAuth authorize URL.  The `state` parameter is the JWT itself,
/// so the OAuth callback handler can consume it via
/// [`StartTokenSigner::consume`].
async fn create_github_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let client_id = state.config.github_oauth_client_id.clone().ok_or_else(|| {
        ServerError::NotImplemented("github_oauth_client_id not configured".to_string())
    })?;

    let ah_user_id = tenant.org_id().as_str().to_string();
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "github".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    let scope = "read:user user:email";
    let redirect_uri = state.config.github_oauth_redirect_uri.clone();
    let authorize_url = format!(
        "{base}/login/oauth/authorize?client_id={cid}&scope={scope}&state={st}&redirect_uri={rdr}",
        base = state.config.github_oauth_base_url.trim_end_matches('/'),
        cid = urlencoding::encode(&client_id),
        scope = urlencoding::encode(scope),
        st = urlencoding::encode(&token),
        rdr = urlencoding::encode(&redirect_uri),
    );

    Ok(Json(CreateStartTokenResponse {
        token: token.clone(),
        deep_link: None,
        open_chat_url: None,
        authorize_url: Some(authorize_url),
        callback_state: Some(token),
        instructions: None,
        expires_at: claims.exp,
    }))
}

/// GitLab-Channel M2: mint a Sign-in-with-GitLab start token and
/// return the OIDC authorize URL.  Resolves the per-tenant install
/// row to discover `(platform_base_url, oauth_client_id)`; tenants
/// without an active install return 400.
async fn create_gitlab_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let ah_user_id = tenant.org_id().as_str().to_string();
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("gitlab", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active GitLab install for tenant '{target_tenant_id}'; \
             complete the OAuth install flow first"
        ))
    })?;
    let metadata = install.metadata_json();
    let client_id = metadata
        .get("oauth_client_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ServerError::Internal("install metadata missing oauth_client_id".to_string())
        })?
        .to_string();
    let base_url = install
        .platform_base_url
        .clone()
        .unwrap_or_else(|| ah_bot_manager::adapters::gitlab::DEFAULT_GITLAB_BASE_URL.to_string());

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = ah_bot_manager::StartTokenClaims {
        network: "gitlab".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    let scope = "openid profile email";
    let redirect_uri = state.config.gitlab_user_oauth_redirect_uri.clone();
    let authorize_url = format!(
        "{base}/oauth/authorize?response_type=code&scope={scope}&client_id={cid}&state={st}&redirect_uri={rdr}",
        base = base_url.trim_end_matches('/'),
        scope = urlencoding::encode(scope),
        cid = urlencoding::encode(&client_id),
        st = urlencoding::encode(&token),
        rdr = urlencoding::encode(&redirect_uri),
    );

    Ok(Json(CreateStartTokenResponse {
        token: token.clone(),
        deep_link: None,
        open_chat_url: None,
        authorize_url: Some(authorize_url),
        callback_state: Some(token),
        instructions: None,
        expires_at: claims.exp,
    }))
}

/// Linear-Channel M2: mint a Sign-in-with-Linear start token and
/// return the OAuth authorize URL.  The `state` parameter is the JWT
/// itself, so the OAuth callback handler can consume it via
/// [`StartTokenSigner::consume`].  Linear is SaaS-only — the OAuth
/// client id is sourced from server config.
async fn create_linear_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let client_id = state.config.linear_oauth_client_id.clone().ok_or_else(|| {
        ServerError::NotImplemented("linear_oauth_client_id not configured".to_string())
    })?;

    let ah_user_id = tenant.org_id().as_str().to_string();
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "linear".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // Sign-in-with-Linear uses the bare `read` scope (no `actor=app`
    // — that's reserved for the workspace install path).
    let scope = "read";
    let redirect_uri = state.config.linear_user_oauth_redirect_uri.clone();
    let base = state.config.linear_oauth_authorize_base_url.trim_end_matches('/').to_string();
    let authorize_url = format!(
        "{base}/oauth/authorize?response_type=code&scope={scope}&client_id={cid}&state={st}&redirect_uri={rdr}",
        base = base,
        scope = urlencoding::encode(scope),
        cid = urlencoding::encode(&client_id),
        st = urlencoding::encode(&token),
        rdr = urlencoding::encode(&redirect_uri),
    );

    Ok(Json(CreateStartTokenResponse {
        token: token.clone(),
        deep_link: None,
        open_chat_url: None,
        authorize_url: Some(authorize_url),
        callback_state: Some(token),
        instructions: None,
        expires_at: claims.exp,
    }))
}

/// Email-Channel M2: mint a user-bind token and return a `mailto:`
/// deep-link the WebUI shows the user.  The user clicks the link,
/// their mail client populates a draft addressed to the bot with the
/// Subject prefilled to `/bind <jwt>`; the dispatcher's `/bind`
/// handler consumes the token.
///
/// Resolution: the bot's mailbox address is read from the per-tenant
/// `chat_org_installs` row's `install_metadata.bot_email_address`.
/// Tenants without an active install return 400.
async fn create_email_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    // Resolve the bot's mailbox address from the tenant's install row.
    let installs = state
        .chat_org_installs
        .list_active_for_tenant("email", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active email install for tenant '{target_tenant_id}'; \
             complete the install flow via POST /api/v1/chat/email/install first"
        ))
    })?;
    let metadata = install.metadata_json();
    let bot_email_address = metadata
        .get("bot_email_address")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if bot_email_address.is_empty() {
        return Err(ServerError::Internal(
            "email install missing bot_email_address in install_metadata".to_string(),
        ));
    }

    let ah_user_id = tenant.org_id().as_str().to_string();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "email".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // `mailto:<bot>?subject=Bind%20Token%20<jwt>&body=...`
    let subject_raw = format!("/bind {token}");
    let subject_param = urlencoding::encode(&subject_raw);
    let body_param = urlencoding::encode("Send this email to bind your AH account.\n");
    let deep_link = format!(
        "mailto:{bot}?subject={subject}&body={body}",
        bot = bot_email_address,
        subject = subject_param,
        body = body_param,
    );
    let instructions = vec![
        format!(
            "Click the deep link OR send an email to {bot_email_address} with Subject: /bind {token}"
        ),
        format!(
            "If your mail client strips the leading slash, the body line `/bind {token}` also works."
        ),
    ];

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: Some(deep_link),
        open_chat_url: Some(format!("mailto:{bot_email_address}")),
        authorize_url: None,
        callback_state: None,
        instructions: Some(instructions),
        expires_at: claims.exp,
    }))
}

/// WhatsApp-Channel M2: mint a user-bind start token + return a
/// `wa.me` deep link the user taps to draft a `/bind <token>` chat
/// to the bot.  The dispatcher's `/bind` handler consumes the token
/// when the inbound webhook arrives.
///
/// Resolution: the bot's user-facing phone is read from the per-
/// tenant `chat_org_installs` row's
/// `install_metadata.display_phone_number` (Meta's user-visible
/// number; differs from `phone_number_id` which is the API-side id).
/// Tenants without an active install return 400.
async fn create_whatsapp_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("whatsapp", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active WhatsApp install for tenant '{target_tenant_id}'; \
             complete the install flow via POST /api/v1/chat/whatsapp/install first"
        ))
    })?;
    let metadata = install.metadata_json();
    // The wa.me URL accepts the user-facing E.164 number (no leading
    // `+`).  Meta exposes that number as `display_phone_number` on
    // the business-profile snapshot; fall back to `phone_number_id`
    // only when display is unset (the wa.me link will then refer to
    // the API id, which is still routable via Meta's deep link but
    // less friendly).
    let display_phone = metadata
        .get("display_phone_number")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| install.platform_org_id.clone());
    let normalized_phone = display_phone.trim_start_matches('+').to_string();

    let ah_user_id = tenant.org_id().as_str().to_string();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "whatsapp".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    // `https://wa.me/<bot_phone>?text=/bind%20<token>`
    let text_raw = format!("/bind {token}");
    let text_param = urlencoding::encode(&text_raw);
    let deep_link = format!("https://wa.me/{normalized_phone}?text={text_param}");
    let open_chat_url = format!("https://wa.me/{normalized_phone}");
    let instructions = vec![
        format!(
            "Click the deep_link OR send a WhatsApp message to +{normalized_phone} with: /bind {token}"
        ),
        format!(
            "If your WhatsApp client strips the leading slash, the message body `bind {token}` also works."
        ),
    ];

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: Some(deep_link),
        open_chat_url: Some(open_chat_url),
        authorize_url: None,
        callback_state: None,
        instructions: Some(instructions),
        expires_at: claims.exp,
    }))
}

/// IRC-Channel M2: mint a user-bind start token + return PM
/// instructions.  IRC has no universal client deep-link scheme, so
/// the WebUI displays the `instructions` array verbatim.
///
/// Resolution: the bot's nick + the server host:port come from the
/// per-tenant `chat_org_installs` row's `install_metadata.{bot_nick,
/// server_host, server_port}`.  Tenants without an active install
/// return 400.
async fn create_irc_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("irc", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active IRC install for tenant '{target_tenant_id}'; \
             complete the install flow via POST /api/v1/chat/irc/install first"
        ))
    })?;
    let metadata = install.metadata_json();
    let bot_nick = metadata
        .get("bot_nick")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ServerError::Internal("irc install missing bot_nick in install_metadata".to_string())
        })?;
    let server_host = metadata
        .get("server_host")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| install.platform_org_id.clone());
    let server_port = metadata.get("server_port").and_then(|v| v.as_u64()).unwrap_or(6667);

    let ah_user_id = tenant.org_id().as_str().to_string();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "irc".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    let instructions = vec![
        format!("PM {bot_nick} on {server_host}:{server_port}: /bind {token}"),
        "Your binding is keyed by nickname; if you change your nick, you'll need to re-bind."
            .to_string(),
    ];

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: None,
        open_chat_url: None,
        authorize_url: None,
        callback_state: None,
        instructions: Some(instructions),
        expires_at: claims.exp,
    }))
}

/// Zulip-Channel M2: mint a `/bind`-scope token and return DM
/// instructions ("DM the bot on `<base_url>` with body `/bind
/// <token>`").  Pulls the bot email + realm base URL from the
/// install_metadata so the WebUI can surface a stable, copy-pastable
/// hint string.
async fn create_zulip_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("zulip", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active Zulip install for tenant '{target_tenant_id}'; \
             complete the install flow via POST /api/v1/chat/zulip/install first"
        ))
    })?;
    let metadata = install.metadata_json();
    let bot_email = metadata
        .get("bot_email")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ServerError::Internal("zulip install missing bot_email in install_metadata".to_string())
        })?;
    let base_url = install
        .platform_base_url
        .clone()
        .unwrap_or_else(|| install.platform_org_id.clone());

    let ah_user_id = tenant.org_id().as_str().to_string();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "zulip".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    let instructions = vec![
        format!("DM {bot_email} on {base_url} with body: /bind {token}"),
        "Your binding is keyed by your numeric Zulip user id, so it survives display-name changes."
            .to_string(),
    ];

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: None,
        open_chat_url: None,
        authorize_url: None,
        callback_state: None,
        instructions: Some(instructions),
        expires_at: claims.exp,
    }))
}

/// Matrix-Channel M2: mint a `/bind`-scope token and return DM
/// instructions ("DM the bot at `<bot_mxid>` on `<homeserver_url>`
/// with body `/bind <token>`").  Pulls the bot mxid + homeserver URL
/// from the install_metadata + `platform_base_url` so the WebUI can
/// surface a stable, copy-pastable hint string.
async fn create_matrix_start_token(
    state: &AppState,
    tenant: &TenantContext,
    req: &CreateStartTokenRequest,
) -> Result<Json<CreateStartTokenResponse>, ServerError> {
    let target_tenant_id = resolve_target_tenant(tenant, req)?;

    let installs = state
        .chat_org_installs
        .list_active_for_tenant("matrix", &target_tenant_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active Matrix install for tenant '{target_tenant_id}'; \
             complete the install flow via POST /api/v1/chat/matrix/install first"
        ))
    })?;
    let metadata = install.metadata_json();
    let bot_mxid = metadata
        .get("bot_mxid")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ServerError::Internal("matrix install missing bot_mxid in install_metadata".to_string())
        })?;
    let homeserver_url = install
        .platform_base_url
        .clone()
        .unwrap_or_else(|| install.platform_org_id.clone());

    let ah_user_id = tenant.org_id().as_str().to_string();
    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "matrix".to_string(),
        org_id: target_tenant_id,
        ah_user_id,
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("start-token sign failed: {e}")))?;

    let instructions = vec![
        format!("DM {bot_mxid} on {homeserver_url} with body: /bind {token}"),
        "Your binding is keyed by your full Matrix user id (`@user:homeserver`), so federated users from any homeserver get distinct bindings.".to_string(),
    ];

    Ok(Json(CreateStartTokenResponse {
        token,
        deep_link: None,
        open_chat_url: None,
        authorize_url: None,
        callback_state: None,
        instructions: Some(instructions),
        expires_at: claims.exp,
    }))
}

/// Per-network rendering of the deep-link and "open chat" URLs.  M6
/// only supports Telegram; future networks add a branch here when
/// their `ConversationalChannel` impl lands.
fn render_onboarding_urls(
    network: &str,
    install: &OrgInstall,
    jwt: &str,
) -> Option<(String, String)> {
    match network {
        "telegram" => {
            // The trait shape doesn't require us to construct a real
            // client — Telegram's URL math is pure-function of
            // (bot_handle, jwt).  Using a throwaway RealTelegramApiClient
            // here is the cleanest way to share the impl with the
            // doctest and prevent drift if the format changes.
            let client = ah_bot_manager::RealTelegramApiClient::new("not-used");
            let strategy = ConversationalChannel::user_onboarding(&client, install, jwt);
            let OnboardingStrategy::DeepLink { url } = strategy else {
                return None;
            };
            let open_chat = ConversationalChannel::open_user_chat_url(&client, install);
            Some((url, open_chat))
        }
        _ => None,
    }
}

/// Resolve the Telegram API client to use for branded-bot administration.
///
/// Mirrors the resolution chain used by the supervisor's per-bot worker
/// and the M4 transport-switch handler: per-row resolver (tests) →
/// platform-bot client (rare fallback) → real client built from the
/// row's revealed token (production).
async fn resolve_row_api_client(
    state: &AppState,
    tenant: &TenantContext,
    row: &ah_bot_manager::SupervisorChannelRow,
) -> Result<std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>, ServerError> {
    if let Some(resolver) = state.telegram_api_per_row.as_ref() {
        return Ok(resolver.resolve(row));
    }
    if let Some(api) = state.platform_telegram_client.clone() {
        return Ok(api);
    }
    let token = state
        .channel_store
        .reveal_token(tenant, &row.id)
        .await
        .map_err(|e| ServerError::Internal(format!("reveal_token: {e}")))?
        .ok_or_else(|| {
            ServerError::BadRequest(format!("channel '{}' has no bot token configured", row.id))
        })?;
    Ok(
        std::sync::Arc::new(ah_bot_manager::RealTelegramApiClient::new(token))
            as std::sync::Arc<dyn ah_bot_manager::TelegramApiClient>,
    )
}

/// JSON view of [`ChatUserBinding`] for REST responses.  M6: carries
/// `channel_type`, `platform_user_id`, and `platform_chat_id` (the
/// old M2 shape had `telegram_user_id` / `telegram_chat_id`).
#[derive(Debug, Clone, Serialize)]
pub struct BindingView {
    /// Numeric primary key — use this for `GET` / `DELETE` of single
    /// rows.
    pub id: i64,
    /// Chat platform identifier.
    pub channel_type: String,
    /// Platform-side user id rendered as text.
    pub platform_user_id: String,
    /// Platform-side chat id (the private chat between the user and
    /// the bot).
    pub platform_chat_id: String,
    /// Owning tenant.
    pub org_id: String,
    /// AH user id.
    pub ah_user_id: String,
    /// When the binding was created (RFC3339).
    pub bound_at: String,
    /// When the binding was revoked, or `None` while active.
    pub revoked_at: Option<String>,
    /// Last time the dispatcher saw inbound traffic.
    pub last_seen_at: Option<String>,
}

impl From<ChatUserBinding> for BindingView {
    fn from(b: ChatUserBinding) -> Self {
        Self {
            id: b.id,
            channel_type: b.channel_type,
            platform_user_id: b.platform_user_id,
            platform_chat_id: b.platform_chat_id,
            org_id: b.org_id,
            ah_user_id: b.ah_user_id,
            bound_at: b.bound_at,
            revoked_at: b.revoked_at,
            last_seen_at: b.last_seen_at,
        }
    }
}

/// Response from `GET /api/v1/chat/bindings`.
#[derive(Debug, Clone, Serialize)]
pub struct ListBindingsResponse {
    /// The matching bindings in `bound_at` ASC order.
    pub bindings: Vec<BindingView>,
}

/// Query parameters for `GET /api/v1/chat/bindings`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ListBindingsQuery {
    /// Optional channel-type filter (`"telegram"`, `"slack"`, ...).
    #[serde(default)]
    pub network: Option<String>,
    /// Optional tenant filter.  Cross-tenant rows are already excluded
    /// by the ah_user_id scope; this filter is for callers that want
    /// to limit a multi-tenant user's view to one tenant.
    #[serde(default)]
    pub org_id: Option<String>,
}

/// `GET /api/v1/chat/bindings`.
pub async fn list_bindings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<ListBindingsQuery>,
) -> Result<Json<ListBindingsResponse>, ServerError> {
    let ah_user_id = tenant.org_id().as_str();
    if let Some(org_id) = query.org_id.as_deref() {
        if org_id != tenant.org_id().as_str() {
            return Err(ServerError::Forbidden(format!(
                "cannot list chat bindings for tenant '{org_id}'"
            )));
        }
    }
    let bindings = state
        .chat_bindings
        .list_for_user(
            ah_user_id,
            query.network.as_deref(),
            Some(tenant.org_id().as_str()),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("list bindings: {e}")))?;
    Ok(Json(ListBindingsResponse {
        bindings: bindings.into_iter().map(BindingView::from).collect(),
    }))
}

/// `GET /api/v1/chat/bindings/{id}`.
pub async fn get_binding(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<Json<BindingView>, ServerError> {
    let binding = state
        .chat_bindings
        .get_by_id_for_tenant(id, tenant.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("get binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("binding not found".to_string()));
    };
    if binding.ah_user_id != tenant.org_id().as_str() {
        return Err(ServerError::NotFound("binding not found".to_string()));
    }
    Ok(Json(BindingView::from(binding)))
}

/// `DELETE /api/v1/chat/bindings/{id}`.
///
/// Returns 404 when the binding does not belong to the authed user.
pub async fn delete_binding(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ServerError> {
    let binding = state
        .chat_bindings
        .get_by_id_for_tenant(id, tenant.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("get binding: {e}")))?;
    let Some(binding) = binding else {
        return Err(ServerError::NotFound("binding not found".to_string()));
    };
    if binding.ah_user_id != tenant.org_id().as_str() {
        return Err(ServerError::NotFound("binding not found".to_string()));
    }
    state
        .chat_bindings
        .revoke_by_id_for_tenant(id, tenant.org_id().as_str())
        .await
        .map_err(|e| ServerError::Internal(format!("revoke binding: {e}")))?;
    Ok(StatusCode::NO_CONTENT)
}
