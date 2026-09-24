// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M2: GitHub App install flow + Sign-in-with-GitHub
//! user-binding REST handlers.
//!
//! Endpoints:
//!
//! - `GET /api/v1/chat/github/install?org_id=<uuid>` — authorize the
//!   caller for `org_id`, mint an opaque `state` bound to that tenant
//!   server-side, and redirect to
//!   `https://github.com/apps/<app-slug>/installations/new?state=<opaque>`.
//!   The user lands on GitHub, picks an organization, and authorizes
//!   the App against one or more repositories.
//! - `GET /api/v1/chat/github/install-callback?installation_id=...&state=...`
//!   — GitHub redirects back here.  We consume the `state` from the
//!   server-side store (which proves this server issued it and yields
//!   the tenant it was issued for), mint a fresh installation token (via
//!   the App-JWT mint path), fetch the installation metadata +
//!   accessible repo list, and insert a `chat_org_installs` row carrying
//!   the per-install webhook secret + the app-level signing secret.
//! - `GET /api/v1/chat/github/user-oauth-callback?code=...&state=...` —
//!   verifies the start-token JWT carried in `state`, exchanges `code`
//!   at `https://github.com/login/oauth/access_token`, fetches the
//!   GitHub user record (`GET /user`), and inserts a
//!   `chat_user_bindings` row.  The `platform_chat_id` for GitHub is
//!   the user's `login` (GitHub has no separate "DM channel" concept).
//!
//! # `state` handling
//!
//! The install path binds `state` server-side via
//! [`crate::chat_install_state::InstallStateStore`]: the redirect mints
//! an opaque handle recording the authorized tenant, and the callback
//! consumes it.  That is what proves the callback's `state` was issued
//! here and fixes the tenant the credential is written under — the
//! callback never reads a tenant out of the query string.  See that
//! module's docs for why a self-describing (`"<jti>:<org_id>"`) or
//! signed `state` is not used.
//!
//! The user-bind path is unrelated and keeps threading its replay
//! defense through `StartTokenSigner::consume` against
//! [`ah_bot_manager::DbJtiSeenSet`].
//!
//! # Token storage
//!
//! GitHub installation tokens are minted on demand (1-hour TTL) from the
//! App PEM stored on disk; the install row's `access_token_enc` column
//! is therefore a tombstone for M2 — the dispatcher always mints fresh
//! via [`ah_bot_manager::RealGitHubApiClient::mint_installation_token`].
//! We store a placeholder byte so existing `is_active`/binding-lookup
//! logic stays uniform with Slack's encrypted-token shape.

use crate::chat_install_state::InstallStateStore;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, CreateChannelParams, CreateOrgInstallParams,
    GitHubApiClient, GitHubInstallationMetadata, GitHubInstallationRepo, RealGitHubApiClient,
    StartTokenError, adapters::github::auth::mint_app_jwt, fresh_jti,
};
use ah_local_db::{TenantContext, TenantId};
use axum::{
    Extension,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

const GITHUB_CHANNEL_TYPE: &str = "github";

/// Pending-install store for the GitHub App install flow.  GitHub's
/// callback re-authenticates as the App from on-disk key material, so
/// nothing but the tenant binding has to survive the redirect.
pub type GithubInstallStateStore = InstallStateStore<()>;

// ---------------------------------------------------------------------------
// /chat/github/install
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/github/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallQuery {
    /// Tenant the install is being created under.  Required so the
    /// callback handler can route the resulting `chat_org_installs` row
    /// without trusting a GitHub-returned identifier.
    pub org_id: String,
}

/// `GET /api/v1/chat/github/install?org_id=...` — redirect to the
/// GitHub App's installation page.
///
/// The caller must be authenticated for `org_id`: whatever tenant this
/// endpoint accepts is the tenant the callback will write the resulting
/// installation under, so an unauthorized `org_id` here is a
/// cross-tenant write.  The `state` parameter is an opaque handle to a
/// server-side record of that authorized tenant, so the callback can
/// recover it without trusting its own query string.
pub async fn install_redirect(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Query(query): Query<InstallQuery>,
) -> Result<Redirect, ServerError> {
    let org_id = super::chat_install_access::require_org_access(&tenant, &query.org_id)?;

    let Some(slug) = state.config.github_app_slug.as_deref() else {
        return Err(ServerError::NotImplemented(
            "GitHub App is not configured on this server (set github_app_slug)".to_string(),
        ));
    };

    let state_token =
        state.github_install_states.issue(org_id.as_str(), tenant.org_id().as_str(), ());

    let url = format!(
        "https://github.com/apps/{slug}/installations/new?state={st}",
        slug = urlencoding::encode(slug),
        st = urlencoding::encode(&state_token),
    );
    Ok(Redirect::to(&url))
}

// ---------------------------------------------------------------------------
// /chat/github/install-callback
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/github/install-callback`.
///
/// GitHub returns at least `installation_id` and `state`; `setup_action`
/// is `install` for fresh installs and `update` for permission-change
/// flows.  M2 treats both the same way (re-runs the metadata fetch +
/// caches the repo allowlist).
#[derive(Debug, Clone, Deserialize)]
pub struct InstallCallbackQuery {
    /// Numeric installation id GitHub assigned to this install.
    pub installation_id: u64,
    /// Opaque `state` round-tripped from [`install_redirect`].  It is a
    /// handle into the server-side pending-install store, not a
    /// self-describing value; the tenant comes from the record.
    pub state: String,
    /// `install` for fresh installs, `update` for permission updates.
    /// Optional on the type; absent for some legacy redirect paths.
    #[serde(default)]
    pub setup_action: Option<String>,
}

/// `GET /api/v1/chat/github/install-callback?installation_id=...&state=...`.
pub async fn install_callback(
    State(state): State<AppState>,
    Query(query): Query<InstallCallbackQuery>,
) -> Result<Response, ServerError> {
    // Consume the pending-install record BEFORE doing any work.  A
    // `state` this server did not issue — or that was already consumed,
    // or has expired — has no record, so the request is refused here and
    // no token is minted and no row is written.  `org_id` comes from the
    // record and is never read from the query string: that is what stops
    // a callback from steering a credential write into another tenant.
    //
    // Residual, inherent to any OAuth install flow: a caller may start a
    // legitimate install for their OWN tenant and hand the redirect to
    // someone else, attaching that person's GitHub organization to the
    // caller's tenant.  The provider's own consent screen is the control
    // for that; the tenant is still one the caller was authorized for.
    let pending = state.github_install_states.consume(&query.state)?;
    let org_id = pending.org_id;

    // Resolve the GitHub API client.  Tests inject a
    // `MockGitHubApiClient` via `AppState::github_api_client` (set by
    // the test) so the install + repos fetches land on a fixture
    // instead of api.github.com.
    let client = resolve_github_client(&state);

    // Mint an App-JWT so the metadata + token-mint calls authenticate
    // as the App rather than as an installation.
    let app_id = state.config.github_app_id;
    let pem_path = state.config.github_app_pem_path.clone();
    let app_jwt = mint_app_jwt_for_callback(&state, app_id, pem_path.as_deref()).await?;

    // Fetch installation metadata: account login, type, repo selection.
    let meta = client.get_installation(&app_jwt, query.installation_id).await.map_err(|e| {
        ServerError::Internal(format!(
            "GET /app/installations/{}: {e}",
            query.installation_id
        ))
    })?;

    // Mint a fresh installation access token; cache it via the
    // client's cache so the very next dispatcher round-trip can reuse
    // it under the TTL.  The mock client returns
    // `ghs_mock_<installation_id>`, which the test seeds for the
    // repository listing.
    let token = client
        .mint_installation_token(&app_jwt, query.installation_id)
        .await
        .map_err(|e| ServerError::Internal(format!("mint_installation_token: {e}")))?;

    // Enumerate repos via the freshly-minted token.  Cached into
    // `install_metadata.repos` so the dispatcher can answer "is this
    // repo on the allowlist?" without re-hitting GitHub.
    let repos = client
        .list_installation_repositories(&token.token)
        .await
        .map_err(|e| ServerError::Internal(format!("list_installation_repositories: {e}")))?;

    // Mint a per-install webhook routing secret (different from the
    // app-level signing secret) so the URL component on
    // `/api/v1/chat/github/webhook/{secret}` resolves uniquely to this
    // install.
    let webhook_secret = fresh_jti();
    let signing_secret = state.config.github_webhook_secret.clone().unwrap_or_else(fresh_jti);

    let install_metadata = build_install_metadata(
        query.installation_id,
        &webhook_secret,
        &signing_secret,
        &meta,
        &repos,
        app_id,
        pem_path.as_deref(),
    );

    // Create a tombstone `channels` row that the install row references.
    // Mirrors the Slack handler — the channel registry expects every
    // install to roll up under a row even when the install carries no
    // bot token of its own.
    // `org_id` came out of the pending-install record, which only ever
    // holds a tenant id `require_org_access` already validated, so a
    // parse failure here is a server-side invariant break, not bad input.
    let tenant_ctx = TenantContext::new(TenantId::new(&org_id).map_err(|e| {
        ServerError::Internal(format!("pending install carried an invalid org_id: {e}"))
    })?);
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: GITHUB_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from("installation-token-minted-on-demand")),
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

    state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: GITHUB_CHANNEL_TYPE.to_string(),
            platform_org_id: meta.account_login.clone(),
            platform_base_url: None,
            access_token_enc: b"installation-token-minted-on-demand".to_vec(),
            org_id: org_id.clone(),
            installed_by_ah_user_id: meta.account_login.clone(),
            install_metadata: Some(install_metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    let body = format!(
        "<html><body><h1>GitHub install completed</h1>\
         <p>Installation <code>{}</code> on <code>{}</code> linked to tenant <code>{}</code>. \
         You can close this window.</p></body></html>",
        query.installation_id,
        html_escape(&meta.account_login),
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
// /chat/github/user-oauth-callback (Sign-in-with-GitHub)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/github/user-oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct UserOauthCallbackQuery {
    /// Authorization code returned by GitHub.
    pub code: String,
    /// The start-token JWT minted by `POST /api/v1/chat/start-tokens`.
    pub state: String,
}

/// GitHub OAuth `POST /login/oauth/access_token` response.  GitHub
/// returns either JSON (when the request asked for it via `Accept`) or
/// form-urlencoded by default.  We send `Accept: application/json` so
/// the response is JSON.
#[derive(Debug, Clone, Deserialize)]
struct OauthTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// GitHub `GET /user` response (subset).
#[derive(Debug, Clone, Deserialize)]
struct GitHubUserResponse {
    id: u64,
    login: String,
    #[serde(default)]
    email: Option<String>,
}

/// `GET /api/v1/chat/github/user-oauth-callback?code=...&state=...`.
pub async fn user_oauth_callback(
    State(state): State<AppState>,
    Query(query): Query<UserOauthCallbackQuery>,
) -> Result<Response, ServerError> {
    // Verify + consume the state JWT atomically.
    let claims = state
        .start_token_signer
        .consume(
            &query.state,
            CHAT_USER_BIND_SCOPE,
            state.start_token_seen.as_ref(),
        )
        .map_err(|e| match e {
            StartTokenError::Replayed => {
                ServerError::BadRequest("start token already consumed (replay)".to_string())
            }
            StartTokenError::ScopeMismatch { expected, actual } => ServerError::BadRequest(
                format!("start token scope mismatch: expected '{expected}', got '{actual}'"),
            ),
            other => ServerError::BadRequest(format!("invalid start token: {other}")),
        })?;
    if claims.network != GITHUB_CHANNEL_TYPE {
        return Err(ServerError::BadRequest(format!(
            "start token network='{}', expected 'github'",
            claims.network
        )));
    }

    let client_id = state.config.github_oauth_client_id.clone().ok_or_else(|| {
        ServerError::NotImplemented("github_oauth_client_id not configured".to_string())
    })?;
    let client_secret = state.config.github_oauth_client_secret.clone().ok_or_else(|| {
        ServerError::NotImplemented("github_oauth_client_secret not configured".to_string())
    })?;

    // Exchange the code for an access token.
    let oauth_base = state.config.github_oauth_base_url.trim_end_matches('/').to_string();
    let api_base = state.config.github_api_base_url.trim_end_matches('/').to_string();
    let token_url = format!("{oauth_base}/login/oauth/access_token");

    let http = reqwest::Client::new();
    let form_body = [
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("code", query.code.as_str()),
    ];
    let resp = http
        .post(&token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form_body)
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("POST {token_url}: {e}")))?;
    let parsed: OauthTokenResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("token response decode: {e}")))?;
    if let Some(err) = parsed.error.as_deref() {
        tracing::warn!(
            target: "ah_audit",
            event = "github_oauth_error",
            oauth_error = %err,
            oauth_error_description = ?parsed.error_description,
            "GitHub OAuth token exchange returned an upstream error"
        );
        return Err(ServerError::BadRequest(
            "GitHub OAuth authorization failed".to_string(),
        ));
    }
    let access_token = parsed.access_token.ok_or_else(|| {
        ServerError::Internal("GitHub OAuth response missing access_token".to_string())
    })?;

    // Fetch the user's GitHub identity.
    let user_url = format!("{api_base}/user");
    let resp = http
        .get(&user_url)
        .bearer_auth(&access_token)
        .header(reqwest::header::USER_AGENT, "agent-harbor")
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("GET {user_url}: {e}")))?;
    let user: GitHubUserResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("GET /user response decode: {e}")))?;

    // The `platform_chat_id` for GitHub bindings is the login (no DM
    // channel concept; GitHub addresses users by their handle).
    state
        .chat_bindings
        .upsert(
            GITHUB_CHANNEL_TYPE,
            &user.id.to_string(),
            &user.login,
            &claims.org_id,
            &claims.ah_user_id,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat_bindings.upsert: {e}")))?;

    let body = format!(
        "<html><body><h1>GitHub identity linked</h1>\
         <p>GitHub user <code>{}</code> (id <code>{}</code>) is now bound to AH user \
         <code>{}</code>{}. You can close this window.</p></body></html>",
        html_escape(&user.login),
        user.id,
        html_escape(&claims.ah_user_id),
        match user.email.as_deref() {
            Some(e) => format!(" ({})", html_escape(e)),
            None => String::new(),
        },
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn resolve_github_client(state: &AppState) -> Arc<dyn GitHubApiClient> {
    if let Some(client) = state.github_api_client.clone() {
        return client;
    }
    Arc::new(RealGitHubApiClient::new().with_base_url(state.config.github_api_base_url.clone()))
}

/// Mint an App-JWT for the install-callback's metadata + token calls.
///
/// Production loads the PEM from disk via `ServerConfig::github_app_pem_path`.
/// Tests typically wire a `MockGitHubApiClient` and don't actually need a
/// real JWT (the mock ignores the input); we return a placeholder
/// `"test-app-jwt"` when no app_id / PEM is configured so the mock path
/// is exercised end-to-end.
async fn mint_app_jwt_for_callback(
    _state: &AppState,
    app_id: Option<u64>,
    pem_path: Option<&std::path::Path>,
) -> Result<String, ServerError> {
    let Some(app_id) = app_id else {
        return Ok(String::from("test-app-jwt"));
    };
    let Some(pem_path) = pem_path else {
        return Ok(String::from("test-app-jwt"));
    };
    let pem_bytes = tokio::fs::read(pem_path)
        .await
        .map_err(|e| ServerError::Internal(format!("read {}: {e}", pem_path.display())))?;
    mint_app_jwt(app_id, &pem_bytes)
        .map_err(|e| ServerError::Internal(format!("mint_app_jwt: {e}")))
}

fn build_install_metadata(
    installation_id: u64,
    webhook_secret: &str,
    signing_secret: &str,
    meta: &GitHubInstallationMetadata,
    repos: &[GitHubInstallationRepo],
    app_id: Option<u64>,
    pem_path: Option<&std::path::Path>,
) -> serde_json::Value {
    let mut json = serde_json::Map::new();
    json.insert(
        "installation_id".to_string(),
        serde_json::Value::from(installation_id),
    );
    json.insert(
        "webhook_secret".to_string(),
        serde_json::Value::String(webhook_secret.to_string()),
    );
    json.insert(
        "signing_secret".to_string(),
        serde_json::Value::String(signing_secret.to_string()),
    );
    json.insert(
        "account_type".to_string(),
        serde_json::Value::String(meta.account_type.clone()),
    );
    json.insert(
        "account_id".to_string(),
        serde_json::Value::from(meta.account_id),
    );
    json.insert(
        "repository_selection".to_string(),
        serde_json::Value::String(meta.repository_selection.clone()),
    );
    json.insert(
        "repos".to_string(),
        serde_json::Value::Array(
            repos
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "id": r.id,
                        "name": r.name,
                        "full_name": r.full_name,
                    })
                })
                .collect(),
        ),
    );
    if let Some(app_id) = app_id {
        json.insert("app_id".to_string(), serde_json::Value::from(app_id));
    }
    if let Some(path) = pem_path {
        json.insert(
            "app_pem_path".to_string(),
            serde_json::Value::String(path.display().to_string()),
        );
    }
    // Default bot handle the GitHub adapter uses unless an install
    // metadata row overrides it.  Surfaces in `install_to_org`'s
    // OrgInstall::bot_handle.
    json.insert(
        "bot_handle".to_string(),
        serde_json::Value::String("agent-harbor[bot]".to_string()),
    );
    serde_json::Value::Object(json)
}

#[allow(dead_code)]
fn _force_used_imports(_: &dyn ChannelStore) {}
