// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Linear-Channel M2: OAuth install + Sign-in-with-Linear user-binding
//! REST handlers.
//!
//! Endpoints:
//!
//! - `GET /api/v1/chat/linear/install?tenant_id=<uuid>` — mint a fresh
//!   JTI for the OAuth `state` parameter and redirect to Linear's
//!   `/oauth/authorize` endpoint with the production scope set
//!   (including the critical `actor=app` declaration).  Returns 400 if
//!   the configured scope list lacks `actor=app` (config-level guard).
//!
//! - `GET /api/v1/chat/linear/oauth-callback?code=<authz_code>&state=<jti>`
//!   — validate the state JTI, exchange `code` at
//!   `<api_base>/oauth/token`, parse the returned scope.  CRITICAL: if
//!   `actor=app` is NOT in the returned scope, return 400 with the
//!   documented error message — Linear forbids retro-applying this
//!   scope.  On success, call `<api_base>/graphql` with the new token
//!   to fetch the workspace + teams, insert a `chat_org_installs` row
//!   carrying the OAuth tokens + per-install webhook secret + signing
//!   secret, then subscribe to AppUserNotification webhooks via
//!   `webhookCreate` (auto-subscribe at OAuth install time).
//!
//! - `GET /api/v1/chat/linear/user-oauth-callback?code=<authz_code>&state=<jwt>`
//!   — Sign-in-with-Linear user-bind callback.  Verify + consume the
//!   start-token JWT (scope `user-bind`), exchange `code`, call
//!   `query { viewer { id name email } }` with the access token, insert
//!   a `chat_user_bindings` row.

use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, CreateChannelParams, CreateOrgInstallParams, JtiSeenSet,
    StartTokenError, fresh_jti,
};
use ah_local_db::{TenantContext, TenantId};
use axum::{
    extract::{Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const LINEAR_CHANNEL_TYPE: &str = "linear";

/// Per-JTI install context recorded by [`install_redirect`] and
/// consumed by [`install_callback`].  Carries the tenant id so the
/// callback knows which tenant to attach the `chat_org_installs` row
/// to.
#[derive(Debug, Clone)]
struct LinearInstallState {
    tenant_id: String,
    inserted_at: Instant,
}

/// In-memory store of pending install states keyed by the JTI minted
/// for the OAuth `state` parameter.  Entries TTL after 1 hour.
#[derive(Debug, Default, Clone)]
pub struct LinearInstallStateStore {
    inner: Arc<Mutex<HashMap<String, LinearInstallState>>>,
}

impl LinearInstallStateStore {
    /// TTL for in-flight install states.
    pub const TTL: Duration = Duration::from_secs(60 * 60);

    /// Construct a fresh, empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, jti: String, state: LinearInstallState) {
        let mut map = self.inner.lock().expect("linear install state lock");
        // Opportunistic GC of expired entries.
        let now = Instant::now();
        map.retain(|_, v| now.duration_since(v.inserted_at) < Self::TTL);
        map.insert(jti, state);
    }

    fn take(&self, jti: &str) -> Option<LinearInstallState> {
        let mut map = self.inner.lock().expect("linear install state lock");
        map.remove(jti)
    }
}

// ---------------------------------------------------------------------------
// /chat/linear/install
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/linear/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallQuery {
    /// Tenant the install is being created under.
    pub tenant_id: String,
}

/// `GET /api/v1/chat/linear/install?tenant_id=...`.
///
/// Mints a fresh JTI used as the `state` parameter and redirects to
/// Linear's `/oauth/authorize` endpoint with the production scope set.
/// CRITICAL: validates that `actor=app` is in the configured scope
/// list; absent it, the install is rejected with 400.
pub async fn install_redirect(
    State(state): State<AppState>,
    Query(query): Query<InstallQuery>,
) -> Result<Redirect, ServerError> {
    if query.tenant_id.trim().is_empty() {
        return Err(ServerError::BadRequest("tenant_id is required".to_string()));
    }

    let Some(client_id) = state.config.linear_oauth_client_id.clone() else {
        return Err(ServerError::NotImplemented(
            "Linear OAuth is not configured (linear_oauth_client_id is None)".to_string(),
        ));
    };

    // CRITICAL: the scope list must include `actor=app`.  Linear does
    // not allow retro-applying this scope to an existing install, so we
    // refuse to start an install that would not request it.
    let scopes = state.config.linear_install_scopes.clone();
    if !scopes.iter().any(|s| s == "actor=app") {
        return Err(ServerError::BadRequest(
            "Linear install scope list is missing the `actor=app` scope. \
             Linear does not allow retro-applying actor=app — \
             configure linear_install_scopes with `actor=app` before installing."
                .to_string(),
        ));
    }

    // Mint a fresh JTI for the `state` parameter.  Mark it used up-
    // front so a replayed `state` from the callback path can be
    // detected via `start_token_uses.mark_used` (mirrors the GitHub +
    // GitLab install handler pattern, with a `linear-install-consume:`
    // sentinel reserved for the callback path).
    let jti = fresh_jti();
    state.linear_install_states.insert(
        jti.clone(),
        LinearInstallState {
            tenant_id: query.tenant_id.clone(),
            inserted_at: Instant::now(),
        },
    );

    let redirect_uri = state.config.linear_oauth_redirect_uri.clone();
    let scope_param = scopes.join(" ");
    let base = state.config.linear_oauth_authorize_base_url.trim_end_matches('/').to_string();
    let url = format!(
        "{base}/oauth/authorize?client_id={cid}&response_type=code&scope={scope}&state={st}&redirect_uri={rdr}",
        base = base,
        cid = urlencoding::encode(&client_id),
        scope = urlencoding::encode(&scope_param),
        st = urlencoding::encode(&jti),
        rdr = urlencoding::encode(&redirect_uri),
    );
    Ok(Redirect::to(&url))
}

// ---------------------------------------------------------------------------
// /chat/linear/oauth-callback
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/linear/oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallCallbackQuery {
    /// Authorization code returned by Linear.
    pub code: String,
    /// JTI minted by [`install_redirect`] and round-tripped via the
    /// `state` parameter.
    pub state: String,
}

/// Linear `POST /oauth/token` response.
#[derive(Debug, Clone, Deserialize)]
struct OauthTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// `GET /api/v1/chat/linear/oauth-callback?code=...&state=...`.
pub async fn install_callback(
    State(state): State<AppState>,
    Query(query): Query<InstallCallbackQuery>,
) -> Result<Response, ServerError> {
    // Validate the `state` parameter via a sentinel JTI in
    // `start_token_uses` so a replayed callback is caught uniformly
    // with the GitHub + GitLab install handlers.
    let consume_marker = format!("linear-install-consume:{}", query.state);
    let fresh = state
        .start_token_seen
        .mark_used(&consume_marker)
        .map_err(|e| ServerError::Internal(format!("start_token_uses.mark_used: {e}")))?;
    if !fresh {
        return Err(ServerError::BadRequest(
            "OAuth install state already consumed (replay)".to_string(),
        ));
    }

    let install_state = state.linear_install_states.take(&query.state).ok_or_else(|| {
        ServerError::BadRequest("OAuth install state not found (expired or unknown)".to_string())
    })?;

    let client_id = state.config.linear_oauth_client_id.clone().ok_or_else(|| {
        ServerError::NotImplemented("linear_oauth_client_id not configured".to_string())
    })?;
    let client_secret = state.config.linear_oauth_client_secret.clone().ok_or_else(|| {
        ServerError::NotImplemented("linear_oauth_client_secret not configured".to_string())
    })?;
    let redirect_uri = state.config.linear_oauth_redirect_uri.clone();

    // Exchange `code` at <api_base>/oauth/token (form-encoded body).
    let api_base = state.config.linear_api_base_url.trim_end_matches('/').to_string();
    let token_url = format!("{api_base}/oauth/token");
    let http = reqwest::Client::new();
    let form = [
        ("grant_type", "authorization_code"),
        ("code", query.code.as_str()),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    let resp = http
        .post(&token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form)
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
            event = "linear_oauth_error",
            oauth_error = %err,
            oauth_error_description = ?parsed.error_description,
            "Linear OAuth token exchange returned an upstream error"
        );
        return Err(ServerError::BadRequest(
            "Linear OAuth authorization failed".to_string(),
        ));
    }
    let access_token = parsed.access_token.clone().ok_or_else(|| {
        ServerError::Internal("Linear OAuth response missing access_token".to_string())
    })?;
    let refresh_token = parsed.refresh_token.clone().unwrap_or_default();
    let expires_in = parsed.expires_in.unwrap_or(3600);
    let returned_scope = parsed.scope.clone().unwrap_or_default();

    // CRITICAL: parse the returned `scope` list.  If `actor=app` is
    // missing, fail with the documented error message.  Linear does
    // not allow retro-applying actor=app — the install must be
    // re-started.
    if !scope_contains_actor_app(&returned_scope) {
        return Err(ServerError::BadRequest(
            "Linear does not allow retro-applying actor=app \
             — re-install with `actor=app` in the requested scope set."
                .to_string(),
        ));
    }

    // Fetch the workspace + teams via the canonical viewer query.
    let graphql_url = format!("{api_base}/graphql");
    let workspace_info = fetch_workspace_info(&http, &graphql_url, &access_token)
        .await
        .map_err(|e| ServerError::Internal(format!("GraphQL viewer query failed: {e}")))?;

    let now = chrono::Utc::now().timestamp();
    let expires_at = now + expires_in;
    let webhook_secret = fresh_jti();
    let signing_secret = fresh_jti();

    // Subscribe to AppUserNotification webhooks via `webhookCreate`.
    let webhook_url = compose_webhook_url(&state, &webhook_secret);
    let webhook_id = create_app_user_notification_webhook(
        &http,
        &graphql_url,
        &access_token,
        &webhook_url,
        &signing_secret,
    )
    .await
    .unwrap_or_else(|err| {
        tracing::warn!(
            error = %err,
            "chat/linear: webhookCreate mutation failed; persisting install \
             without webhook_id so the operator can retry via M3 rescue"
        );
        None
    });

    // Create the tombstone `channels` row + the `chat_org_installs`
    // row.  Mirrors the GitHub + GitLab handler pattern.
    let tenant_ctx = TenantContext::new(
        TenantId::new(&install_state.tenant_id)
            .map_err(|e| ServerError::BadRequest(format!("invalid tenant_id in state: {e}")))?,
    );

    // Envelope-encrypt the OAuth access + refresh tokens under the
    // tenant DEK before persisting them in `install_metadata`.
    let install_metadata = build_install_metadata(
        &state,
        &tenant_ctx,
        &webhook_secret,
        &signing_secret,
        &access_token,
        &refresh_token,
        expires_at,
        &returned_scope,
        &workspace_info,
        webhook_id.as_deref(),
    )
    .await?;
    let access_token_enc =
        crate::oauth_token_crypto::encrypt_access_token_enc(&state, &tenant_ctx, &access_token)
            .await?;
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: LINEAR_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from("linear-oauth-access-token")),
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

    let install = state
        .chat_org_installs
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: LINEAR_CHANNEL_TYPE.to_string(),
            platform_org_id: workspace_info.organization_id.clone(),
            platform_base_url: None,
            access_token_enc,
            tenant_id: install_state.tenant_id.clone(),
            installed_by_ah_user_id: workspace_info.viewer_id.clone(),
            install_metadata: Some(install_metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;

    let body = format!(
        "<html><body><h1>Linear install completed</h1>\
         <p>Workspace <code>{}</code> (org id <code>{}</code>) linked to tenant <code>{}</code> \
         (install id <code>{}</code>). You can close this window.</p></body></html>",
        html_escape(&workspace_info.workspace_url_key),
        html_escape(&workspace_info.organization_id),
        html_escape(&install_state.tenant_id),
        install.id,
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// /chat/linear/user-oauth-callback (Sign-in-with-Linear)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/linear/user-oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct UserOauthCallbackQuery {
    /// Authorization code returned by Linear.
    pub code: String,
    /// Start-token JWT minted by `POST /api/v1/chat/start-tokens` for
    /// `network=linear`.  Round-tripped via the OAuth `state`
    /// parameter.
    pub state: String,
}

/// `GET /api/v1/chat/linear/user-oauth-callback?code=...&state=...`.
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
    if claims.network != LINEAR_CHANNEL_TYPE {
        return Err(ServerError::BadRequest(format!(
            "start token network='{}', expected 'linear'",
            claims.network
        )));
    }

    let client_id = state.config.linear_oauth_client_id.clone().ok_or_else(|| {
        ServerError::NotImplemented("linear_oauth_client_id not configured".to_string())
    })?;
    let client_secret = state.config.linear_oauth_client_secret.clone().ok_or_else(|| {
        ServerError::NotImplemented("linear_oauth_client_secret not configured".to_string())
    })?;
    let redirect_uri = state.config.linear_user_oauth_redirect_uri.clone();

    let api_base = state.config.linear_api_base_url.trim_end_matches('/').to_string();
    let token_url = format!("{api_base}/oauth/token");
    let http = reqwest::Client::new();
    let form = [
        ("grant_type", "authorization_code"),
        ("code", query.code.as_str()),
        ("client_id", client_id.as_str()),
        ("client_secret", client_secret.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    let resp = http
        .post(&token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form)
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
            event = "linear_user_oauth_error",
            oauth_error = %err,
            oauth_error_description = ?parsed.error_description,
            "Linear user OAuth token exchange returned an upstream error"
        );
        return Err(ServerError::BadRequest(
            "Linear OAuth authorization failed".to_string(),
        ));
    }
    let access_token = parsed.access_token.ok_or_else(|| {
        ServerError::Internal("Linear OAuth response missing access_token".to_string())
    })?;

    // Fetch the user identity via `viewer`.
    let graphql_url = format!("{api_base}/graphql");
    let viewer = fetch_viewer_identity(&http, &graphql_url, &access_token)
        .await
        .map_err(|e| ServerError::Internal(format!("GraphQL viewer identity query: {e}")))?;

    // `platform_user_id` is the Linear UUID; `platform_chat_id` is the
    // user's display name (Linear has no DM channel concept, so the
    // name is the closest analogue per the brief).
    state
        .chat_bindings
        .upsert(
            LINEAR_CHANNEL_TYPE,
            &viewer.id,
            &viewer.name,
            &claims.tenant_id,
            &claims.ah_user_id,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat_bindings.upsert: {e}")))?;

    let body = format!(
        "<html><body><h1>Linear identity linked</h1>\
         <p>Linear user <code>{name}</code> (id <code>{id}</code>) is now bound to AH user \
         <code>{user_id}</code>{email}. You can close this window.</p></body></html>",
        name = html_escape(&viewer.name),
        id = html_escape(&viewer.id),
        user_id = html_escape(&claims.ah_user_id),
        email = match viewer.email.as_deref() {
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

/// Return `true` when `scope` (a space-separated list, possibly with
/// `+` separators or commas) contains the literal `actor=app`.  Linear
/// returns scopes in whatever shape the install requested them in;
/// we normalize generously.
fn scope_contains_actor_app(scope: &str) -> bool {
    let normalized = scope.replace(['+', ','], " ");
    normalized.split_whitespace().any(|s| s == "actor=app")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[derive(Debug, Clone, Default)]
struct WorkspaceInfo {
    organization_id: String,
    workspace_url_key: String,
    team_ids: Vec<String>,
    team_names: Vec<String>,
    viewer_id: String,
    viewer_name: String,
}

async fn fetch_workspace_info(
    http: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
) -> Result<WorkspaceInfo, String> {
    let query = serde_json::json!({
        "query": "query Viewer { viewer { id name organization { id urlKey teams { nodes { id key name } } } } }",
        "variables": {},
    });
    let resp = http
        .post(graphql_url)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&query)
        .send()
        .await
        .map_err(|e| format!("POST {graphql_url}: {e}"))?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.map_err(|e| format!("viewer json: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GraphQL viewer query returned HTTP {}: {}",
            status.as_u16(),
            body
        ));
    }
    if let Some(errs) = body.get("errors").and_then(|v| v.as_array()) {
        if !errs.is_empty() {
            return Err(format!("GraphQL errors: {errs:?}"));
        }
    }
    let viewer = body.pointer("/data/viewer").ok_or("data.viewer missing")?;
    let viewer_id = viewer.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let viewer_name = viewer.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let organization_id = viewer
        .pointer("/organization/id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let workspace_url_key = viewer
        .pointer("/organization/urlKey")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let team_nodes = viewer
        .pointer("/organization/teams/nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut team_ids = Vec::new();
    let mut team_names = Vec::new();
    for node in &team_nodes {
        let tid = node.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let tname = node.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if !tid.is_empty() {
            team_ids.push(tid);
            team_names.push(tname);
        }
    }
    Ok(WorkspaceInfo {
        organization_id,
        workspace_url_key,
        team_ids,
        team_names,
        viewer_id,
        viewer_name,
    })
}

#[derive(Debug, Clone, Default)]
struct ViewerIdentity {
    id: String,
    name: String,
    email: Option<String>,
}

async fn fetch_viewer_identity(
    http: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
) -> Result<ViewerIdentity, String> {
    let query = serde_json::json!({
        "query": "query Viewer { viewer { id name email } }",
        "variables": {},
    });
    let resp = http
        .post(graphql_url)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&query)
        .send()
        .await
        .map_err(|e| format!("POST {graphql_url}: {e}"))?;
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.map_err(|e| format!("viewer json: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "GraphQL viewer query returned HTTP {}: {}",
            status.as_u16(),
            body
        ));
    }
    if let Some(errs) = body.get("errors").and_then(|v| v.as_array()) {
        if !errs.is_empty() {
            return Err(format!("GraphQL errors: {errs:?}"));
        }
    }
    let viewer = body.pointer("/data/viewer").ok_or("data.viewer missing")?;
    Ok(ViewerIdentity {
        id: viewer.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        name: viewer.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
        email: viewer.get("email").and_then(|v| v.as_str()).map(String::from),
    })
}

/// Compose the AH webhook URL Linear will call.  Uses
/// `public_base_url` from config when available; otherwise falls back
/// to the documented test default `https://example.test` so the
/// install completes against wiremock without panicking.
fn compose_webhook_url(state: &AppState, webhook_secret: &str) -> String {
    let base = state
        .config
        .public_base_url
        .as_deref()
        .unwrap_or("https://example.test")
        .trim_end_matches('/');
    format!("{base}/api/v1/chat/linear/webhook/{webhook_secret}")
}

/// Call Linear's `webhookCreate` mutation to subscribe to
/// AppUserNotification events for the workspace.  Returns the
/// resulting `webhook.id` on success.
async fn create_app_user_notification_webhook(
    http: &reqwest::Client,
    graphql_url: &str,
    access_token: &str,
    webhook_url: &str,
    signing_secret: &str,
) -> Result<Option<String>, String> {
    let mutation = serde_json::json!({
        "query": "mutation WebhookCreate($input: WebhookCreateInput!) { webhookCreate(input: $input) { success webhook { id } } }",
        "variables": {
            "input": {
                "url": webhook_url,
                "resourceTypes": ["AppUserNotification"],
                "secret": signing_secret,
                // teamId omitted (null) => workspace-scoped subscription.
            }
        },
    });
    let resp = http
        .post(graphql_url)
        .bearer_auth(access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&mutation)
        .send()
        .await
        .map_err(|e| format!("POST {graphql_url}: {e}"))?;
    let status = resp.status();
    let body: serde_json::Value =
        resp.json().await.map_err(|e| format!("webhookCreate json: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "webhookCreate returned HTTP {}: {}",
            status.as_u16(),
            body
        ));
    }
    if let Some(errs) = body.get("errors").and_then(|v| v.as_array()) {
        if !errs.is_empty() {
            return Err(format!("GraphQL errors: {errs:?}"));
        }
    }
    let id = body
        .pointer("/data/webhookCreate/webhook/id")
        .and_then(|v| v.as_str())
        .map(String::from);
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
async fn build_install_metadata(
    state: &AppState,
    tenant: &TenantContext,
    webhook_secret: &str,
    signing_secret: &str,
    access_token: &str,
    refresh_token: &str,
    expires_at: i64,
    scopes: &str,
    workspace: &WorkspaceInfo,
    webhook_id: Option<&str>,
) -> Result<serde_json::Value, ServerError> {
    let mut json = serde_json::Map::new();
    json.insert(
        "webhook_secret".to_string(),
        serde_json::Value::String(webhook_secret.to_string()),
    );
    json.insert(
        "signing_secret".to_string(),
        serde_json::Value::String(signing_secret.to_string()),
    );
    // OAuth access + refresh tokens are envelope-encrypted under the
    // tenant DEK; the HMAC signing/webhook secrets above stay readable
    // for inbound verification + routing.
    crate::oauth_token_crypto::encrypt_token_field(
        state,
        tenant,
        &mut json,
        "access_token",
        access_token,
    )
    .await?;
    crate::oauth_token_crypto::encrypt_token_field(
        state,
        tenant,
        &mut json,
        "refresh_token",
        refresh_token,
    )
    .await?;
    json.insert(
        "expires_at".to_string(),
        serde_json::Value::Number(expires_at.into()),
    );
    json.insert(
        "scopes".to_string(),
        serde_json::Value::String(scopes.to_string()),
    );
    json.insert(
        "organization_id".to_string(),
        serde_json::Value::String(workspace.organization_id.clone()),
    );
    json.insert(
        "workspace_urlkey".to_string(),
        serde_json::Value::String(workspace.workspace_url_key.clone()),
    );
    json.insert(
        "team_ids".to_string(),
        serde_json::Value::Array(
            workspace
                .team_ids
                .iter()
                .map(|t| serde_json::Value::String(t.clone()))
                .collect(),
        ),
    );
    json.insert(
        "team_names".to_string(),
        serde_json::Value::Array(
            workspace
                .team_names
                .iter()
                .map(|t| serde_json::Value::String(t.clone()))
                .collect(),
        ),
    );
    json.insert(
        "viewer_id".to_string(),
        serde_json::Value::String(workspace.viewer_id.clone()),
    );
    json.insert(
        "viewer_name".to_string(),
        serde_json::Value::String(workspace.viewer_name.clone()),
    );
    json.insert(
        "bot_handle".to_string(),
        serde_json::Value::String("ah-bot".to_string()),
    );
    if let Some(id) = webhook_id {
        json.insert(
            "webhook_id".to_string(),
            serde_json::Value::String(id.to_string()),
        );
    }
    Ok(serde_json::Value::Object(json))
}

#[allow(dead_code)]
fn _force_used_imports(_: &dyn ChannelStore) {}

#[cfg(test)]
mod tests {
    use super::scope_contains_actor_app;

    #[test]
    fn scope_actor_app_detection() {
        assert!(scope_contains_actor_app("read write actor=app"));
        assert!(scope_contains_actor_app("read+write+actor=app"));
        assert!(scope_contains_actor_app("actor=app,read"));
        assert!(!scope_contains_actor_app("read write"));
        assert!(!scope_contains_actor_app(""));
        assert!(!scope_contains_actor_app("actor=user"));
    }
}
