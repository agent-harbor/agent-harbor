// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab-Channel M2: OAuth install + Sign-in-with-GitLab user-binding
//! REST handlers.
//!
//! Endpoints:
//!
//! - `POST /api/v1/chat/gitlab/install` with JSON body
//!   `{org_id, platform_base_url, client_id, client_secret}` — record
//!   a short-lived install context keyed by a freshly-minted
//!   JTI and redirect to `<platform_base_url>/oauth/authorize?...&state=<jti>`.
//!   For gitlab.com tenants, the WebUI passes the AH-owned shared OAuth
//!   app credentials.  For self-hosted, the admin enters their per-
//!   instance OAuth credentials.
//! - `GET /api/v1/chat/gitlab/oauth-callback?code=...&state=<jti>` —
//!   validate the `state` JTI (anti-replay via `start_token_uses`),
//!   look up the per-jti install context, exchange `code` at
//!   `<platform_base_url>/oauth/token`, fetch the admin's user record
//!   via `GET /api/v4/user`, then insert a `chat_org_installs` row
//!   carrying `platform_base_url` + per-install webhook + signing
//!   secrets + OAuth credentials.  After the install row lands, we
//!   attempt a group-level webhook subscription (Premium+); on a
//!   Free-tier 403/404 we fall back to per-project webhooks at binding
//!   time.
//! - `POST /api/v1/chat/gitlab/install/gat` with body
//!   `{install_id, group_access_token}` — validate the GAT by calling
//!   `<platform_base_url>/api/v4/user` with `Authorization: Bearer <gat>`.
//!   On 200, store it on `install_metadata.group_access_token`; on 401,
//!   return 400 with a clear error and do NOT persist the GAT.
//! - `GET /api/v1/chat/gitlab/user-oauth-callback?code=...&state=<jwt>`
//!   — Sign-in-with-GitLab.  Consume the start-token JWT (scope
//!   `user-bind`), resolve the per-tenant install to get
//!   `platform_base_url`, exchange `code`, call `GET /api/v4/user`,
//!   and insert a `chat_user_bindings` row.
//!
//! All callbacks use `state` as the JTI anti-replay handle.  Install
//! flow encodes JTI plain (the install state holds the rest); user-bind
//! flow uses the start-token JWT itself (round-tripped via
//! `POST /chat/start-tokens` for `network=gitlab`).

use crate::chat_install_state::InstallStateStore;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, CreateChannelParams, CreateOrgInstallParams,
    StartTokenError, fresh_jti,
};
use ah_local_db::{TenantContext, TenantId};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

const GITLAB_CHANNEL_TYPE: &str = "gitlab";

/// Server-side payload recorded by [`install_redirect`] and recovered
/// by [`install_callback`].  Holds the OAuth credentials the callback
/// needs to complete the `code` exchange (the install request captures
/// them up-front because GitLab's OAuth flow has no equivalent of
/// GitHub's "installation_id" round-trip — every call authenticates
/// with the per-tenant client_id/secret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabInstallPayload {
    /// Per-tenant GitLab base URL the callback performs its server-side
    /// fetches against.  Re-validated on the callback side.
    pub platform_base_url: String,
    /// OAuth application client id used for the `code` exchange.
    pub client_id: String,
    /// OAuth application client secret used for the `code` exchange.
    /// Held server-side only — this is why GitLab's `state` must be an
    /// opaque handle and can never be a signed self-describing token.
    pub client_secret: String,
}

/// Store of pending GitLab install states.  See
/// [`crate::chat_install_state`] for the security properties `consume`
/// provides (proof of issuance, tenant binding, single use, expiry).
pub type GitLabInstallStateStore = InstallStateStore<GitLabInstallPayload>;

// ---------------------------------------------------------------------------
// /chat/gitlab/install
// ---------------------------------------------------------------------------

/// Secret-bearing request body for `POST /api/v1/chat/gitlab/install`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallRequest {
    /// Tenant the install is being created under.
    pub org_id: String,
    /// Per-tenant GitLab base URL.  `https://gitlab.com` for the
    /// AH-owned tenant; `https://gitlab.<company>.com` (or any
    /// self-hosted URL) for tenant-owned installs.
    pub platform_base_url: String,
    /// OAuth application client id.  For gitlab.com tenants this is
    /// the AH-owned shared client id (passed by the WebUI).  For
    /// self-hosted tenants it's the per-instance OAuth app client id
    /// the tenant admin registered on their GitLab instance.
    pub client_id: String,
    /// OAuth application client secret paired with `client_id`.
    pub client_secret: String,
}

/// Rejection handler for legacy `GET /api/v1/chat/gitlab/install?...`.
///
/// OAuth client secrets must not travel in URL query strings because they leak
/// to browser history, access logs, reverse proxies, and Referer headers.
pub async fn install_redirect_get(
    Query(query): Query<HashMap<String, String>>,
) -> Result<Redirect, ServerError> {
    if query.contains_key("client_secret") {
        return Err(ServerError::BadRequest(
            "client_secret must be submitted in the POST JSON body, not the URL query string"
                .to_string(),
        ));
    }
    Err(ServerError::BadRequest(
        "GitLab install must be started with POST /api/v1/chat/gitlab/install".to_string(),
    ))
}

/// `POST /api/v1/chat/gitlab/install`.
pub async fn install_redirect(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(query): Json<InstallRequest>,
) -> Result<Redirect, ServerError> {
    if query.org_id.trim().is_empty() {
        return Err(ServerError::BadRequest("org_id is required".to_string()));
    }
    if query.platform_base_url.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "platform_base_url is required".to_string(),
        ));
    }
    if query.client_id.trim().is_empty() {
        return Err(ServerError::BadRequest("client_id is required".to_string()));
    }
    if query.client_secret.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "client_secret is required".to_string(),
        ));
    }

    // The caller must be authenticated for the tenant they name:
    // whatever tenant this endpoint accepts is the tenant whose DEK will
    // encrypt the OAuth tokens the callback stores, so an unauthorized
    // `org_id` here is a cross-tenant write.
    let org_id = super::chat_install_access::require_org_access(&tenant, &query.org_id)?;
    let tenant_ctx = TenantContext::new(org_id.clone());

    // SSRF guard: the callback will perform server-side fetches against
    // `platform_base_url`.  Reject internal/non-https targets up-front so
    // a mis-scoped admin can't point the install at an internal host.
    validate_platform_base_url(
        query.platform_base_url.trim(),
        state.config.allow_insecure_platform_urls,
    )?;

    // Mint an opaque `state` bound server-side to the authorized tenant
    // and to the credentials the callback needs.  The callback recovers
    // both from the record, so it never trusts its own query string and
    // cannot be driven by a `state` this server did not issue.
    let base = query.platform_base_url.trim_end_matches('/').to_string();
    let jti = state.gitlab_install_states.issue(
        org_id.as_str(),
        tenant.org_id().as_str(),
        GitLabInstallPayload {
            platform_base_url: base.clone(),
            client_id: query.client_id.clone(),
            client_secret: query.client_secret.clone(),
        },
    );
    crate::security_audit::SecurityAuditLogger::new(&state.db, &tenant_ctx)
        .log_resource_created("gitlab_oauth_install_state", &jti, Some("gitlab_install"))
        .await
        .map_err(|e| ServerError::Internal(format!("audit gitlab install start: {e}")))?;

    let redirect_uri = state.config.gitlab_oauth_redirect_uri.clone();
    let url = format!(
        "{base}/oauth/authorize?client_id={cid}&state={st}&redirect_uri={rdr}&response_type=code&scope={scope}",
        base = base,
        cid = urlencoding::encode(&query.client_id),
        st = urlencoding::encode(&jti),
        rdr = urlencoding::encode(&redirect_uri),
        scope = urlencoding::encode("api read_api read_repository"),
    );
    Ok(Redirect::to(&url))
}

// ---------------------------------------------------------------------------
// /chat/gitlab/oauth-callback
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/gitlab/oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallCallbackQuery {
    /// Authorization code returned by GitLab.
    pub code: String,
    /// JTI minted by [`install_redirect`] and round-tripped via the
    /// `state` parameter.
    pub state: String,
}

/// GitLab `POST /oauth/token` response.
#[derive(Debug, Clone, Deserialize)]
struct OauthTokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    #[allow(dead_code)]
    scope: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    error_description: Option<String>,
}

/// GitLab `GET /api/v4/user` response (subset).
#[derive(Debug, Clone, Deserialize)]
struct GitLabUserResponse {
    id: u64,
    username: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

/// `GET /api/v1/chat/gitlab/oauth-callback?code=...&state=...`.
pub async fn install_callback(
    State(state): State<AppState>,
    Query(query): Query<InstallCallbackQuery>,
) -> Result<Response, ServerError> {
    // Consume the pending-install record BEFORE exchanging the code.  A
    // `state` this server did not issue — or that was already consumed,
    // or has expired — has no record, so the request is refused here and
    // no token is fetched and no row is written.  The tenant and the
    // OAuth credentials both come from the record, never from the query
    // string.
    let pending = state.gitlab_install_states.consume(&query.state)?;
    let install_state = pending.payload;
    let record_org_id = pending.org_id;

    // SSRF guard (defence-in-depth): re-validate the base URL
    // immediately before the server-side token + user fetches.
    validate_platform_base_url(
        &install_state.platform_base_url,
        state.config.allow_insecure_platform_urls,
    )?;

    // Exchange `code` at the per-tenant `/oauth/token` endpoint.  The
    // body is `application/x-www-form-urlencoded` per RFC 6749.
    let redirect_uri = state.config.gitlab_oauth_redirect_uri.clone();
    let token_url = format!("{}/oauth/token", install_state.platform_base_url);
    let http = reqwest::Client::new();
    let form = [
        ("grant_type", "authorization_code"),
        ("code", query.code.as_str()),
        ("client_id", install_state.client_id.as_str()),
        ("client_secret", install_state.client_secret.as_str()),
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
            event = "gitlab_oauth_error",
            oauth_error = %err,
            oauth_error_description = ?parsed.error_description,
            "GitLab OAuth token exchange returned an upstream error"
        );
        return Err(ServerError::BadRequest(
            "GitLab OAuth authorization failed".to_string(),
        ));
    }
    let access_token = parsed.access_token.clone().ok_or_else(|| {
        ServerError::Internal("GitLab OAuth response missing access_token".to_string())
    })?;
    let refresh_token = parsed.refresh_token.clone().unwrap_or_default();
    let expires_in = parsed.expires_in.unwrap_or(7200);
    let now = chrono::Utc::now().timestamp();
    let expires_at = now + expires_in;

    // Fetch the admin's user identity to populate `platform_org_id`.
    let user_url = format!("{}/api/v4/user", install_state.platform_base_url);
    let resp = http
        .get(&user_url)
        .bearer_auth(&access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("GET {user_url}: {e}")))?;
    let user: GitLabUserResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("GET /api/v4/user response decode: {e}")))?;

    // Mint a per-install webhook routing secret + signing secret.
    let webhook_secret = fresh_jti();
    let signing_secret = fresh_jti();

    // Create a tombstone `channels` row + the `chat_org_installs` row.
    // The tenant comes from the pending-install record, which only ever
    // holds a tenant id `require_org_access` already validated, so a
    // parse failure here is a server-side invariant break, not bad input.
    let tenant_ctx = TenantContext::new(TenantId::new(&record_org_id).map_err(|e| {
        ServerError::Internal(format!("pending install carried an invalid org_id: {e}"))
    })?);

    // Envelope-encrypt the OAuth tokens + client secret under the
    // tenant DEK before persisting them in `install_metadata` (mirrors
    // the Slack adapter's token storage).
    let install_metadata = build_install_metadata(
        &state,
        &tenant_ctx,
        &install_state,
        &webhook_secret,
        &signing_secret,
        &access_token,
        &refresh_token,
        expires_at,
        &user,
    )
    .await?;
    // `access_token_enc` carries the encrypted access token, not the
    // plaintext bytes the column name implies.
    let access_token_enc =
        crate::oauth_token_crypto::encrypt_access_token_enc(&state, &tenant_ctx, &access_token)
            .await?;
    let channel = state
        .channel_store
        .create(
            &tenant_ctx,
            &CreateChannelParams {
                channel_type: GITLAB_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some(String::from("gitlab-oauth-access-token")),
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
            channel_type: GITLAB_CHANNEL_TYPE.to_string(),
            platform_org_id: user.username.clone(),
            platform_base_url: Some(install_state.platform_base_url.clone()),
            access_token_enc,
            org_id: record_org_id.clone(),
            installed_by_ah_user_id: user.username.clone(),
            install_metadata: Some(install_metadata),
            enterprise_id: None,
        })
        .await
        .map_err(|e| ServerError::Internal(format!("chat_org_installs.create: {e}")))?;
    crate::security_audit::SecurityAuditLogger::new(&state.db, &tenant_ctx)
        .log_resource_created(
            "gitlab_org_install",
            &install.id.to_string(),
            Some(user.username.as_str()),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("audit gitlab install complete: {e}")))?;

    // Render an HTML success page that prompts the admin for a Group
    // Access Token.  The WebUI typically intercepts the redirect and
    // displays its own form; this fallback is for direct HTTP testing.
    let body = format!(
        "<html><body><h1>GitLab install completed</h1>\
         <p>Installed by GitLab user <code>{username}</code> against \
         <code>{base}</code> (install_id <code>{install_id}</code>).</p>\
         <p>Next: paste a Group Access Token via \
         <code>POST /api/v1/chat/gitlab/install/gat</code>.</p></body></html>",
        username = html_escape(&user.username),
        base = html_escape(&install_state.platform_base_url),
        install_id = install.id,
    );
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response())
}

// ---------------------------------------------------------------------------
// POST /chat/gitlab/install/gat
// ---------------------------------------------------------------------------

/// Request body for `POST /api/v1/chat/gitlab/install/gat`.
#[derive(Debug, Clone, Deserialize)]
pub struct GatRequest {
    /// Primary key of the `chat_org_installs` row this GAT belongs to.
    pub install_id: i64,
    /// Group Access Token (or Personal Access Token in the M3 fallback
    /// path).  Validated against `GET /api/v4/user` before storage.
    pub group_access_token: String,
}

/// Response body for `POST /api/v1/chat/gitlab/install/gat`.
#[derive(Debug, Clone, Serialize)]
pub struct GatResponse {
    /// Echoed install id.
    pub install_id: i64,
    /// `true` once the GAT has been persisted.
    pub stored: bool,
    /// Whether the group-level webhook subscription succeeded.  When
    /// `false`, the install falls back to per-project webhook
    /// registration at binding time (Free-tier fallback).
    pub group_webhook_registered: bool,
    /// Optional informational message; non-empty when the group webhook
    /// path was not available (Free tier) or returned an unexpected
    /// status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `POST /api/v1/chat/gitlab/install/gat`.
pub async fn install_gat(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Json(req): Json<GatRequest>,
) -> Result<Json<GatResponse>, ServerError> {
    if req.group_access_token.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "group_access_token is required".to_string(),
        ));
    }

    // This endpoint writes a caller-supplied Group Access Token into the
    // matched install row, so resolving the row by its bare primary key
    // was credential *injection* into whichever tenant happened to own
    // that id. `chat_org_installs.id` is `INTEGER PRIMARY KEY
    // AUTOINCREMENT` — small and sequential — so the id was never a
    // secret to begin with. Resolve the install only inside the
    // authenticated tenant and only for this network; a foreign or
    // wrong-network id is reported exactly like a missing one, so the
    // response cannot be used to enumerate other tenants' installs.
    let install = super::chat_install_access::require_install(
        &state,
        &tenant,
        GITLAB_CHANNEL_TYPE,
        req.install_id,
    )
    .await?;
    let base_url = install
        .platform_base_url
        .clone()
        .unwrap_or_else(|| ah_bot_manager::adapters::gitlab::DEFAULT_GITLAB_BASE_URL.to_string());

    // Validate the GAT by calling GET /api/v4/user with it.  On 200 OK
    // the GAT is valid for the configured scopes.
    let user_url = format!("{}/api/v4/user", base_url.trim_end_matches('/'));
    let http = reqwest::Client::new();
    let resp = http
        .get(&user_url)
        .bearer_auth(&req.group_access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("GET {user_url}: {e}")))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(ServerError::BadRequest(format!(
            "GitLab rejected the Group Access Token (HTTP {}). \
             Confirm the token is active and has at least `api` + `read_api` scope.",
            status.as_u16()
        )));
    }
    // Drain the body so the connection can be returned to the pool.
    let _ = resp.bytes().await;

    // GitLab-Channel M3: GAT tier-gating UX.  When this install is on
    // gitlab.com, look up the group's plan via `/api/v4/groups/{id}`
    // BEFORE storing the GAT.  Free-tier groups can't mint Group
    // Access Tokens (it's a Premium+ feature) so we surface a clear
    // error pointing the admin at the PAT workaround instead of
    // letting the install proceed with an unusable token.
    //
    // Self-hosted instances don't surface the `plan` field at all,
    // so we skip the tier check for any base URL other than
    // gitlab.com.
    let normalized_base = base_url.trim_end_matches('/');
    if normalized_base == "https://gitlab.com" || normalized_base == "http://gitlab.com" {
        let group_url = format!(
            "{}/api/v4/groups/{}",
            normalized_base,
            urlencoding::encode(&install.platform_org_id),
        );
        let resp = http
            .get(&group_url)
            .bearer_auth(&req.group_access_token)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| ServerError::Internal(format!("GET {group_url}: {e}")))?;
        let status = resp.status();
        if status.is_success() {
            let body: serde_json::Value = resp
                .json()
                .await
                .map_err(|e| ServerError::Internal(format!("group json: {e}")))?;
            let plan = body.get("plan").and_then(|v| v.as_str()).unwrap_or("");
            if plan.eq_ignore_ascii_case("free") {
                return Err(ServerError::BadRequest(
                    "Group Access Tokens require Premium+ on gitlab.com. \
                     Either upgrade the group's subscription or paste a \
                     Personal Access Token (PAT) from a dedicated bot user \
                     account as the workaround."
                        .to_string(),
                ));
            }
        }
        // Non-success on the tier probe (e.g. 401/403/404) is
        // tolerated — the GAT itself already validated against /user
        // above; missing group-read scope just means we can't gate by
        // tier and we let the install proceed.
    }

    // Persist the GAT into `install_metadata` — envelope-encrypted
    // under the tenant DEK (same mechanism as the OAuth tokens).
    let mut metadata = install.metadata_json();
    let tenant_ctx = TenantContext::new(
        TenantId::new(&install.org_id)
            .map_err(|e| ServerError::Internal(format!("invalid org_id on install: {e}")))?,
    );
    {
        let map = metadata.as_object_mut().ok_or_else(|| {
            ServerError::Internal("install_metadata is not a JSON object".to_string())
        })?;
        crate::oauth_token_crypto::encrypt_token_field(
            &state,
            &tenant_ctx,
            map,
            "group_access_token",
            &req.group_access_token,
        )
        .await?;
    }
    let map = metadata.as_object_mut().ok_or_else(|| {
        ServerError::Internal("install_metadata is not a JSON object".to_string())
    })?;

    // Attempt group-level webhook registration.  On a Premium+ tier
    // success, record the webhook id + scope = "group".  On Free-tier
    // 403/404, record scope = "project" — per-project webhooks will
    // be registered at binding time instead.
    let webhook_url = gitlab_hook_url(
        &state,
        install.id,
        map.get("webhook_secret").and_then(|v| v.as_str()).unwrap_or(""),
    );
    let signing_secret =
        map.get("signing_secret").and_then(|v| v.as_str()).unwrap_or("").to_string();

    let (group_webhook_registered, group_webhook_id, message) = try_register_group_webhook(
        &http,
        &base_url,
        &req.group_access_token,
        &install.platform_org_id,
        &webhook_url,
        &signing_secret,
    )
    .await;

    if group_webhook_registered {
        map.insert(
            "webhook_scope".to_string(),
            serde_json::Value::String("group".to_string()),
        );
        if let Some(hook_id) = group_webhook_id {
            map.insert(
                "group_webhook_id".to_string(),
                serde_json::Value::Number(hook_id.into()),
            );
        }
    } else {
        map.insert(
            "webhook_scope".to_string(),
            serde_json::Value::String("project".to_string()),
        );
    }

    state
        .chat_org_installs
        .update_install_metadata_in_org(&install.org_id, install.id, &metadata)
        .await
        .map_err(|e| ServerError::Internal(format!("update_install_metadata: {e}")))?;

    Ok(Json(GatResponse {
        install_id: install.id,
        stored: true,
        group_webhook_registered,
        message,
    }))
}

/// The URL the server registers for install `install_id`'s GitLab hook:
/// `{public_base_url}/api/v1/chat/gitlab/webhook/{install_id}/{webhook_secret}`
/// (`specs/External-Conversation-Routing.md`, "Webhook receivers"; operator
/// decision 2026-11-17, option (a)). The install id in the URL is what lets a
/// delivery resolve its install before any organization is known, on the
/// real-hosted plane through an id-keyed resolver; the routing secret beside
/// it keeps the URL unguessable.
pub fn gitlab_hook_url(state: &AppState, install_id: i64, webhook_secret: &str) -> String {
    format!(
        "{}/api/v1/chat/gitlab/webhook/{install_id}/{webhook_secret}",
        state
            .config
            .public_base_url
            .as_deref()
            .unwrap_or("https://example.test")
            .trim_end_matches('/'),
    )
}

/// Try to register a group-level webhook.  Returns
/// `(registered, message)` where `registered=true` indicates the
/// Premium+ path succeeded; `registered=false` indicates the Free-tier
/// path needs to take over (per-project webhooks at binding time).
///
/// On any 403/404 GitLab response (the documented "group hooks not
/// available on Free tier") we return `false` without surfacing an
/// error — the install proceeds via the project-webhook fallback.
async fn try_register_group_webhook(
    http: &reqwest::Client,
    base_url: &str,
    gat: &str,
    group_id_or_path: &str,
    webhook_url: &str,
    signing_secret: &str,
) -> (bool, Option<u64>, Option<String>) {
    let url = format!(
        "{}/api/v4/groups/{}/hooks",
        base_url.trim_end_matches('/'),
        urlencoding::encode(group_id_or_path),
    );
    let payload = serde_json::json!({
        "url": webhook_url,
        "token": signing_secret,
        "push_events": false,
        "issues_events": true,
        "merge_requests_events": true,
        "note_events": true,
        "confidential_note_events": true,
        "tag_push_events": false,
        "enable_ssl_verification": true,
    });
    match http
        .post(&url)
        .bearer_auth(gat)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&payload)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                let hook_id = match resp.json::<serde_json::Value>().await {
                    Ok(v) => v.get("id").and_then(|v| v.as_u64()),
                    Err(_) => None,
                };
                (true, hook_id, None)
            } else if status.as_u16() == 403 || status.as_u16() == 404 {
                (
                    false,
                    None,
                    Some(
                        "Group-level webhooks unavailable (likely Free tier). \
                         Falling back to per-project webhooks at binding time."
                            .to_string(),
                    ),
                )
            } else {
                (
                    false,
                    None,
                    Some(format!(
                        "Group hook registration returned HTTP {}; falling back to per-project webhooks.",
                        status.as_u16()
                    )),
                )
            }
        }
        Err(err) => (
            false,
            None,
            Some(format!(
                "Group hook registration request failed ({err}); falling back to per-project webhooks."
            )),
        ),
    }
}

/// Try to register a per-project webhook.  Called at project binding
/// time when the install's `webhook_scope == "project"`; `webhook_url` is
/// the install's [`gitlab_hook_url`].  Returns
/// `Ok(hook_id)` on success; `Err` on any non-2xx response.  Caller
/// logs but does not fail the binding when registration fails (the
/// admin can re-run the rescue endpoint in M3).
pub async fn register_project_webhook(
    http: &reqwest::Client,
    base_url: &str,
    gat: &str,
    project_id: u64,
    webhook_url: &str,
    signing_secret: &str,
) -> Result<u64, String> {
    let url = format!(
        "{}/api/v4/projects/{}/hooks",
        base_url.trim_end_matches('/'),
        project_id,
    );
    let payload = serde_json::json!({
        "url": webhook_url,
        "token": signing_secret,
        "push_events": false,
        "issues_events": true,
        "merge_requests_events": true,
        "note_events": true,
        "confidential_note_events": true,
        "tag_push_events": false,
        "enable_ssl_verification": true,
    });
    let resp = http
        .post(&url)
        .bearer_auth(gat)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("POST {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("POST {url} returned HTTP {}", status.as_u16()));
    }
    let value: serde_json::Value =
        resp.json().await.map_err(|e| format!("decode hook response: {e}"))?;
    Ok(value.get("id").and_then(|v| v.as_u64()).unwrap_or(0))
}

// ---------------------------------------------------------------------------
// /chat/gitlab/user-oauth-callback (Sign-in-with-GitLab)
// ---------------------------------------------------------------------------

/// Query parameters for `GET /api/v1/chat/gitlab/user-oauth-callback`.
#[derive(Debug, Clone, Deserialize)]
pub struct UserOauthCallbackQuery {
    /// Authorization code returned by GitLab.
    pub code: String,
    /// Start-token JWT minted by `POST /api/v1/chat/start-tokens` for
    /// `network=gitlab`.  Round-tripped via the OAuth `state`
    /// parameter.
    pub state: String,
}

/// `GET /api/v1/chat/gitlab/user-oauth-callback?code=...&state=...`.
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
    if claims.network != GITLAB_CHANNEL_TYPE {
        return Err(ServerError::BadRequest(format!(
            "start token network='{}', expected 'gitlab'",
            claims.network
        )));
    }

    // Resolve the per-tenant install row to discover `platform_base_url`
    // + the OAuth credentials needed for the `code` exchange.
    let installs = state
        .chat_org_installs
        .list_active_for_tenant(GITLAB_CHANNEL_TYPE, &claims.org_id)
        .await
        .map_err(|e| ServerError::Internal(format!("list_active_for_tenant: {e}")))?;
    let install = installs.into_iter().next().ok_or_else(|| {
        ServerError::BadRequest(format!(
            "no active GitLab install for tenant '{}'",
            claims.org_id
        ))
    })?;
    let base_url = install
        .platform_base_url
        .clone()
        .unwrap_or_else(|| ah_bot_manager::adapters::gitlab::DEFAULT_GITLAB_BASE_URL.to_string());
    // Decrypt the envelope-encrypted OAuth secrets before reading them.
    let install_tenant = TenantContext::new(
        TenantId::new(&install.org_id)
            .map_err(|e| ServerError::Internal(format!("invalid org_id on install: {e}")))?,
    );
    let metadata = crate::oauth_token_crypto::decrypt_metadata_tokens(
        &state,
        &install_tenant,
        &install.metadata_json(),
    )
    .await;
    let client_id = metadata
        .get("oauth_client_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ServerError::Internal("install metadata missing oauth_client_id".to_string())
        })?
        .to_string();
    let client_secret = metadata
        .get("oauth_client_secret")
        .and_then(|v| v.as_str())
        .ok_or_else(|| {
            ServerError::Internal("install metadata missing oauth_client_secret".to_string())
        })?
        .to_string();

    let redirect_uri = state.config.gitlab_user_oauth_redirect_uri.clone();
    let token_url = format!("{}/oauth/token", base_url.trim_end_matches('/'));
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
            event = "gitlab_user_oauth_error",
            oauth_error = %err,
            oauth_error_description = ?parsed.error_description,
            "GitLab user OAuth token exchange returned an upstream error"
        );
        return Err(ServerError::BadRequest(
            "GitLab OAuth authorization failed".to_string(),
        ));
    }
    let access_token = parsed.access_token.ok_or_else(|| {
        ServerError::Internal("GitLab OAuth response missing access_token".to_string())
    })?;

    // Fetch the user identity.
    let user_url = format!("{}/api/v4/user", base_url.trim_end_matches('/'));
    let resp = http
        .get(&user_url)
        .bearer_auth(&access_token)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| ServerError::Internal(format!("GET {user_url}: {e}")))?;
    let user: GitLabUserResponse = resp
        .json()
        .await
        .map_err(|e| ServerError::Internal(format!("GET /api/v4/user response decode: {e}")))?;

    // The brief leaves `platform_user_id` shape up to us: the simpler
    // path is to use the numeric id directly and rely on tenant-scoped
    // lookups (the dispatcher always knows the tenant from the install
    // row).  We store the username in `platform_chat_id` so the
    // dispatcher's Flow-B picker can resolve the commenter without an
    // extra `get_user` round-trip.
    state
        .chat_bindings
        .upsert(
            GITLAB_CHANNEL_TYPE,
            &user.id.to_string(),
            &user.username,
            &claims.org_id,
            &claims.ah_user_id,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("chat_bindings.upsert: {e}")))?;

    let body = format!(
        "<html><body><h1>GitLab identity linked</h1>\
         <p>GitLab user <code>{name}</code> (id <code>{id}</code>) is now bound to AH user \
         <code>{user_id}</code>{email}. You can close this window.</p></body></html>",
        name = html_escape(&user.username),
        id = user.id,
        user_id = html_escape(&claims.ah_user_id),
        email = match user.email.as_deref() {
            Some(e) => format!(" ({})", html_escape(e)),
            None => String::new(),
        },
    );
    let _ = user.name; // currently unused; kept on the struct for future use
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

/// SSRF guard for the admin-supplied `platform_base_url`.
///
/// The install flow performs server-side `POST {platform_base_url}/oauth/token`
/// and `GET /api/v4/user` against this URL.  Although the endpoint is
/// admin-gated, a mis-scoped admin could point it at an internal host
/// (cloud metadata service, loopback, RFC1918 range, …) to make the
/// server fetch internal resources.  This guard enforces:
///
/// - the scheme is `https`;
/// - a host is present and is not an obvious internal name; and
/// - every IP literal / resolved address is globally routable, as the
///   server's shared outbound address policy classifies it
///   ([`crate::outbound_address::non_global_reason`]: not loopback,
///   private, link-local, the cloud-metadata address `169.254.169.254`,
///   unique-local, CGNAT, multicast, documentation, or an IPv6 form
///   embedding any of those).
///
/// Hostnames are resolved via the system resolver and EVERY resolved
/// address must pass (a host that resolves to a public AND a private
/// address is rejected — defence against DNS-rebinding-style abuse at
/// install time).
fn validate_platform_base_url(raw: &str, allow_insecure: bool) -> Result<(), ServerError> {
    // Tests point the install at a loopback wiremock; the flag relaxes
    // the guard for those. Production never sets it.
    if allow_insecure {
        return Ok(());
    }
    let parsed = url::Url::parse(raw).map_err(|e| {
        ServerError::BadRequest(format!("platform_base_url is not a valid URL: {e}"))
    })?;
    if parsed.scheme() != "https" {
        return Err(ServerError::BadRequest(
            "platform_base_url must use https".to_string(),
        ));
    }
    let host = parsed.host_str().ok_or_else(|| {
        ServerError::BadRequest("platform_base_url must include a host".to_string())
    })?;
    // The parsed host, not `host_str`: a bracketed IPv6 literal (`[::1]`) is
    // an address here, and a numeric IPv4 spelling (`2130706433`, `0x7f.1`)
    // is the address the WHATWG parser normalized it to.
    let parsed_host = parsed.host().ok_or_else(|| {
        ServerError::BadRequest("platform_base_url must include a host".to_string())
    })?;

    // Reject obvious internal hostnames outright (before any resolution).
    let host_lower = host.to_ascii_lowercase();
    const BLOCKED_HOSTS: &[&str] = &[
        "localhost",
        "ip6-localhost",
        "metadata",
        "metadata.google.internal",
    ];
    if BLOCKED_HOSTS.contains(&host_lower.as_str()) || host_lower.ends_with(".localhost") {
        return Err(ServerError::BadRequest(
            "platform_base_url resolves to a disallowed internal host".to_string(),
        ));
    }

    // A literal is its own address; a name is resolved and EVERY address
    // must be global. No operator exceptions on this path.
    let port = parsed.port_or_known_default().unwrap_or(443);
    crate::outbound_address::vet_host(
        &parsed_host,
        port,
        &crate::outbound_address::OutboundAllowList::none(),
        &crate::outbound_address::SystemResolver,
    )
    .map_err(|why| ServerError::BadRequest(format!("platform_base_url is refused: {why}")))?;
    Ok(())
}

#[cfg(test)]
mod platform_base_url_tests {
    use super::validate_platform_base_url;

    /// The guard refuses every non-global literal, however the URL spells
    /// it (bracketed IPv6, IPv4-mapped, decimal and hex IPv4), and the
    /// internal names; a public literal passes. Literals only, so the test
    /// does not depend on the host's resolver.
    #[test]
    #[serial_test::parallel(env)]
    fn platform_base_url_refuses_non_global_literals() {
        for refused in [
            "https://127.0.0.1/",
            "https://169.254.169.254/latest/meta-data",
            "https://10.0.0.1/",
            "https://100.64.0.1/",
            "https://[::1]/",
            "https://[::ffff:127.0.0.1]/",
            "https://[fd00::1]/",
            "https://[2001::1]/",
            "https://[64:ff9b::a9fe:a9fe]/",
            "https://2130706433/",
            "https://0x7f.1/",
            "https://127.1/",
            "https://localhost/",
            "https://metadata.google.internal/",
            "http://140.82.112.3/",
        ] {
            assert!(
                validate_platform_base_url(refused, false).is_err(),
                "{refused} was admitted"
            );
        }
        validate_platform_base_url("https://140.82.112.3/", false).expect("a public literal");
        validate_platform_base_url("https://[2606:4700:4700::1111]/", false)
            .expect("a public IPv6 literal");
        validate_platform_base_url("http://127.0.0.1/", true).expect("the test-only relaxation");
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_install_metadata(
    state: &AppState,
    tenant: &TenantContext,
    install_state: &GitLabInstallPayload,
    webhook_secret: &str,
    signing_secret: &str,
    oauth_access_token: &str,
    oauth_refresh_token: &str,
    oauth_expires_at: i64,
    user: &GitLabUserResponse,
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
    // OAuth access + refresh tokens and the OAuth-app client secret are
    // envelope-encrypted under the tenant DEK; the HMAC signing/webhook
    // secrets above stay readable for inbound verification + routing.
    crate::oauth_token_crypto::encrypt_token_field(
        state,
        tenant,
        &mut json,
        "oauth_access_token",
        oauth_access_token,
    )
    .await?;
    crate::oauth_token_crypto::encrypt_token_field(
        state,
        tenant,
        &mut json,
        "oauth_refresh_token",
        oauth_refresh_token,
    )
    .await?;
    json.insert(
        "oauth_expires_at".to_string(),
        serde_json::Value::Number(oauth_expires_at.into()),
    );
    json.insert(
        "oauth_client_id".to_string(),
        serde_json::Value::String(install_state.client_id.clone()),
    );
    crate::oauth_token_crypto::encrypt_token_field(
        state,
        tenant,
        &mut json,
        "oauth_client_secret",
        &install_state.client_secret,
    )
    .await?;
    json.insert(
        "platform_base_url".to_string(),
        serde_json::Value::String(install_state.platform_base_url.clone()),
    );
    json.insert(
        "installer_user_id".to_string(),
        serde_json::Value::Number(user.id.into()),
    );
    json.insert(
        "installer_username".to_string(),
        serde_json::Value::String(user.username.clone()),
    );
    json.insert(
        "bot_handle".to_string(),
        serde_json::Value::String("ah-bot".to_string()),
    );
    // signature_scheme defaults to "modern" — the M1 webhook handler's
    // modern path verifies first, then falls back to legacy.
    json.insert(
        "signature_scheme".to_string(),
        serde_json::Value::String("modern".to_string()),
    );
    Ok(serde_json::Value::Object(json))
}

// ---------------------------------------------------------------------------
// GitLab-Channel M3: webhook-rescue endpoint
// ---------------------------------------------------------------------------

/// Response body for `POST /api/v1/chat/gitlab/webhook-rescue/{install_id}`.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookRescueResponse {
    /// Echoed install id.
    pub install_id: i64,
    /// New group webhook id (the freshly-registered hook on
    /// `/groups/{id}/hooks`).  `None` when the install's scope is
    /// `project` (per-project webhooks are out of scope of this
    /// endpoint; the operator re-runs each project binding instead).
    pub group_webhook_id: Option<u64>,
    /// True when a new signing secret was rotated as part of the
    /// rescue.  The next inbound webhook MUST carry a signature
    /// computed with this secret.
    pub secret_rotated: bool,
}

/// `POST /api/v1/chat/gitlab/webhook-rescue/{install_id}`.
///
/// Operator-only rescue: when GitLab permanently disabled the group
/// webhook after 40 consecutive delivery failures, the operator hits
/// this endpoint.  It:
///
/// 1. Loads the install.
/// 2. Resolves `install_metadata.group_webhook_id` (when
///    `webhook_scope == "group"`).
/// 3. Calls `DELETE /groups/{id}/hooks/{hook_id}` (404 is tolerated
///    — the hook may already have been deleted on the GitLab side).
/// 4. Mints a fresh signing secret + posts a new
///    `POST /groups/{id}/hooks` carrying it, at the install's
///    [`gitlab_hook_url`] with a fresh routing secret.
/// 5. Updates `install_metadata.webhook_secret`,
///    `install_metadata.signing_secret`, and
///    `install_metadata.group_webhook_id` with the new values.
/// 6. Returns 200 with the rescue summary.
pub async fn webhook_rescue(
    State(state): State<AppState>,
    axum::Extension(tenant): axum::Extension<TenantContext>,
    Path(install_id): Path<i64>,
) -> Result<Json<WebhookRescueResponse>, ServerError> {
    // Despite the route name this endpoint is operator-invoked, not
    // GitLab-invoked (see the runbook in
    // `docs/operations/gitlab-cutover.md`), so it can and must carry the
    // operator's session. It rotates the install's signing and webhook
    // secrets, which silently breaks inbound delivery for whoever owns
    // the row, and it spends that row's stored GAT against GitLab — so
    // the sequential `install_id` in the path cannot be the
    // authorization. Scope the lookup to the authenticated tenant and
    // this network.
    let install = super::chat_install_access::require_install(
        &state,
        &tenant,
        GITLAB_CHANNEL_TYPE,
        install_id,
    )
    .await?;

    let metadata = install.metadata_json();
    let scope = metadata.get("webhook_scope").and_then(|v| v.as_str()).unwrap_or("group");
    if scope != "group" {
        return Err(ServerError::BadRequest(format!(
            "install {install_id} has webhook_scope='{scope}'; \
             per-project webhook rescue is out of scope of this endpoint. \
             Re-run the project binding to refresh the per-project webhook."
        )));
    }

    let old_hook_id = metadata.get("group_webhook_id").and_then(|v| v.as_u64());

    let new_signing_secret = fresh_jti();
    let new_webhook_secret = fresh_jti();

    // Resolve the API client.  Production constructs a fresh real
    // client; tests inject a per-row mock via `gitlab_api_per_row`.
    let client: Arc<dyn ah_bot_manager::GitLabApiClient> =
        if let Some(resolver) = state.gitlab_api_per_row.as_ref() {
            resolver.resolve(&install)
        } else if let Some(c) = state.gitlab_api_client.clone() {
            c
        } else {
            Arc::new(ah_bot_manager::RealGitLabApiClient::new())
        };

    // We need the GAT in the OrgInstall extras for the rescue calls.
    // The GAT is envelope-encrypted in metadata, so decrypt it first.
    // The rescue rotates the signing_secret on the AH side BEFORE
    // calling create_group_webhook so the new GitLab hook gets the
    // fresh secret in the same call.
    let install_tenant = TenantContext::new(
        TenantId::new(&install.org_id)
            .map_err(|e| ServerError::Internal(format!("invalid org_id on install: {e}")))?,
    );
    let decrypted_metadata =
        crate::oauth_token_crypto::decrypt_metadata_tokens(&state, &install_tenant, &metadata)
            .await;
    let mut org =
        crate::gitlab_inbound::install_to_org_with_metadata(&install, &decrypted_metadata);
    // Override signing/webhook secret in extras so create_group_webhook
    // carries the rotated values.
    let _ = org.extra.insert(
        "signing_secret".to_string(),
        serde_json::Value::String(new_signing_secret.clone()),
    );

    if let Some(hook_id) = old_hook_id {
        if let Err(err) = client.delete_group_webhook(&org, &install.platform_org_id, hook_id).await
        {
            tracing::warn!(
                install_id,
                hook_id,
                error = %err,
                "chat/gitlab/webhook-rescue: delete_group_webhook failed; proceeding to re-register"
            );
        }
    }

    let webhook_url = gitlab_hook_url(&state, install.id, &new_webhook_secret);
    let new_hook_id = client
        .create_group_webhook(
            &org,
            &install.platform_org_id,
            &webhook_url,
            &new_signing_secret,
        )
        .await
        .map_err(|e| ServerError::Internal(format!("create_group_webhook: {e}")))?;

    let mut metadata_obj = match metadata {
        serde_json::Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    metadata_obj.insert(
        "webhook_secret".to_string(),
        serde_json::Value::String(new_webhook_secret.clone()),
    );
    metadata_obj.insert(
        "signing_secret".to_string(),
        serde_json::Value::String(new_signing_secret.clone()),
    );
    metadata_obj.insert(
        "group_webhook_id".to_string(),
        serde_json::Value::Number(new_hook_id.into()),
    );
    // Clear the auto-disable warnings — the operator just rescued the
    // install; subsequent failures restart the counter from zero.
    metadata_obj.insert(
        "consecutive_failures".to_string(),
        serde_json::Value::Number(0u64.into()),
    );
    metadata_obj.remove("degraded_at");
    metadata_obj.remove("permanent_disable_warning_at");
    metadata_obj.remove("last_error");

    state
        .chat_org_installs
        .update_install_metadata_in_org(
            &install.org_id,
            install.id,
            &serde_json::Value::Object(metadata_obj),
        )
        .await
        .map_err(|e| ServerError::Internal(format!("update_install_metadata: {e}")))?;

    Ok(Json(WebhookRescueResponse {
        install_id,
        group_webhook_id: Some(new_hook_id),
        secret_rotated: true,
    }))
}

#[allow(dead_code)]
fn _force_used_imports(_: &dyn ChannelStore) {}
