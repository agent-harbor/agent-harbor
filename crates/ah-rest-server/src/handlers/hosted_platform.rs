// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local hosted-platform readiness endpoints.
//!
//! These handlers provide the product-side hosted auth/org/MFA contract used by
//! the local Incus readiness gate. They deliberately keep state in memory while
//! preserving tenant-bound JWTs and challenge/enrollment checks so requests pass
//! through the real tenant middleware before touching protected API state.
//!
//! NOTE (scope): this module is the OSS readiness HARNESS, NOT the production
//! hosted front door. The deployable DB-backed hosted plane — forced-RLS
//! Postgres + the real `ah_platform_api::platform_router` — is served by the
//! commercial access-point binary (`ah-platform-access-point` in the `platform/`
//! submodule), which boots the cell via `ah_platform_api::hosted_cell::boot_hosted_cell`.
//! These in-memory handlers exist only to exercise the hosted auth/identity
//! contract in the local single-node readiness gate.

use crate::{
    auth::Claims,
    error::{ServerError, ServerResult},
    state::{AppState, HostedBrowserSession, HostedIdentityState, HostedRateLimitKind, HostedUser},
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::form_urlencoded;

const DEFAULT_READINESS_TOTP_CODE: &str = "000000";
// `__Host-`-prefixed so the readiness harness matches the production cookie
// security contract: the browser only accepts these names when sent with
// Secure + Path=/ and no Domain attribute (see `append_set_cookie` calls).
const HOSTED_SESSION_COOKIE: &str = "__Host-ah_hosted_session";
const HOSTED_CSRF_COOKIE: &str = "__Host-ah_csrf";
const HOSTED_CSRF_HEADER: &str = "x-csrf-token";
const HOSTED_FIXTURE_SAML_AUDIENCE: &str = "agent-harbor-hosted-fixture";
const HOSTED_FIXTURE_SAML_KEY: &[u8; 32] = b"agent-harbor-saml-fixture-key!!!";
const HOSTED_FIXTURE_OIDC_AUDIENCE: &str = "agent-harbor-hosted-oidc-fixture";
const HOSTED_FIXTURE_OIDC_KEY: &[u8; 32] = b"agent-harbor-oidc-fixture-key!!!";
const HOSTED_FIXTURE_IDENTITY_TTL_SECONDS: i64 = 300;
const HOSTED_MARKETING_ROOT: &str = "https://get.agent-harbor.com/";

#[derive(Debug, Deserialize)]
pub struct SignupRequest {
    email: String,
    password: String,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SigninRequest {
    email: String,
    password: String,
}

#[derive(Debug, Deserialize)]
pub struct RedirectRequest {
    #[serde(rename = "redirectUri")]
    redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EnterpriseOidcStartRequest {
    email: Option<String>,
    #[serde(rename = "redirectUri")]
    redirect_uri: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HostedIdentityCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    #[serde(rename = "idToken", alias = "id_token")]
    id_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateOrgRequest {
    name: String,
    slug: String,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRegistrationOptionsRequest {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRegistrationVerifyRequest {
    #[serde(alias = "challengeId", alias = "challenge_id")]
    challenge_id: Option<String>,
    credential: String,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyAuthenticationOptionsRequest {
    #[serde(rename = "userHint")]
    user_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PasskeyAuthenticationVerifyRequest {
    #[serde(alias = "challengeId", alias = "challenge_id")]
    challenge_id: Option<String>,
    credential: String,
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorChallengeRequest {
    method: String,
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorVerifyRequest {
    method: String,
    #[serde(alias = "challengeId", alias = "challenge_id")]
    challenge_id: Option<String>,
    credential: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TotpVerifyRequest {
    code: String,
}

#[derive(Debug, Serialize)]
pub struct HostedAuthResponse {
    #[serde(rename = "csrfToken")]
    csrf_token_camel: String,
    csrf_token: String,
    #[serde(rename = "tenantId")]
    tenant_id_camel: String,
    tenant_id: String,
    user: HostedUserResponse,
}

#[derive(Debug, Serialize)]
pub struct HostedUserResponse {
    id: String,
    email: String,
    name: Option<String>,
    role: String,
    #[serde(rename = "platformRole")]
    platform_role: String,
    roles: Vec<String>,
    #[serde(rename = "isPlatformAdmin")]
    is_platform_admin: bool,
}

pub async fn browser_entrypoint_redirect(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let host = request_host(&headers).unwrap_or_default();

    match hosted_app_host_kind(&host) {
        Some(HostedAppHostKind::Local) => {
            return (
                StatusCode::FOUND,
                [(
                    header::LOCATION,
                    header::HeaderValue::from_static("/auth/login"),
                )],
            )
                .into_response();
        }
        // App aliases permanently (308) redirect to the canonical origin and never
        // set a session cookie.
        Some(HostedAppHostKind::Alias) => {
            return alias_permanent_redirect(&uri);
        }
        // The canonical origin sends a logged-out browser to the marketing site
        // with a signed, allowlisted return-target.
        Some(HostedAppHostKind::Canonical) => {
            let return_to = hosted_return_target(&host, &uri);
            let return_token =
                state.hosted_platform.mint_return_target(&return_to).await.unwrap_or_default();
            let location = if return_token.is_empty() {
                HOSTED_MARKETING_ROOT.to_string()
            } else {
                format!(
                    "{HOSTED_MARKETING_ROOT}?returnTo={}",
                    urlencoding::encode(&return_token)
                )
            };
            return redirect_response(location);
        }
        None => {}
    }

    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "not_found",
            "message": "hosted browser entrypoint is not configured for this host"
        })),
    )
        .into_response()
}

pub async fn hosted_webui_access_middleware(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if !state.config.platform.enabled {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();

    // App aliases (agent-harbor.dev, www.agent-harbor.dev, www.agent-harbor.com)
    // are NOT an authenticated origin: they 308-redirect to the canonical origin
    // BEFORE any session/auth logic runs, and never set a session cookie. This is
    // the front-door boundary (single authenticated origin, no cross-domain SSO).
    if let Some(host) = request_host(req.headers()) {
        if hosted_app_host_kind(&host) == Some(HostedAppHostKind::Alias) {
            return alias_permanent_redirect(req.uri());
        }
    }

    let is_admin_path = is_admin_hosted_webui_path(&path);
    if !is_admin_path && is_public_hosted_webui_path(&path) {
        return next.run(req).await;
    }

    let Some(host) = request_host(req.headers()) else {
        return unrecognized_host_response(req.method(), req.headers(), &path);
    };
    let Some(host_kind) = hosted_app_host_kind(&host) else {
        return unrecognized_host_response(req.method(), req.headers(), &path);
    };

    if path.starts_with("/api/v1/") {
        return json_unauthorized("Missing hosted browser session cookie");
    }

    if !is_browser_navigation(req.method(), req.headers()) {
        return json_unauthorized("Missing hosted browser session cookie");
    }

    let session_id = req
        .headers()
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookie| cookie_value(cookie, HOSTED_SESSION_COOKIE));
    if let Some(session_id) = session_id {
        if let Some((_session, user)) =
            state.hosted_platform.browser_session_user(&session_id).await
        {
            if is_admin_path && !user.is_platform_admin() {
                return json_forbidden("Administrator access required");
            }
            return next.run(req).await;
        }
    }

    let location = match host_kind {
        // Aliases are handled above (308 to canonical); only the canonical origin
        // and local hosts reach here.
        HostedAppHostKind::Canonical | HostedAppHostKind::Alias => {
            // Logged-out navigation to the canonical app origin → marketing site,
            // carrying a signed, allowlisted return-target transaction id (never a
            // raw URL) so the post-login redirect cannot be an open redirect.
            let return_to = hosted_return_target(&host, req.uri());
            let return_token =
                state.hosted_platform.mint_return_target(&return_to).await.unwrap_or_default();
            if return_token.is_empty() {
                HOSTED_MARKETING_ROOT.to_string()
            } else {
                format!(
                    "{HOSTED_MARKETING_ROOT}?returnTo={}",
                    urlencoding::encode(&return_token)
                )
            }
        }
        HostedAppHostKind::Local => local_login_location(req.uri()),
    };
    redirect_response(location)
}

pub async fn signup(
    State(state): State<AppState>,
    Json(request): Json<SignupRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    state
        .hosted_platform
        .check_auth_rate_limit(HostedRateLimitKind::Signup, &request.email)
        .await
        .map_err(|_| ServerError::RateLimited)?;
    let user = state
        .hosted_platform
        .create_user(request.email, request.name, &request.password)
        .await
        .map_err(ServerError::BadRequest)?;
    state
        .hosted_platform
        .reset_auth_rate_limit(HostedRateLimitKind::Signup, &user.email)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": user.id,
            "tenantId": user.tenant_id,
            "tenant_id": user.tenant_id,
            "email": user.email,
            "name": user.name,
        })),
    ))
}

pub async fn signin(
    State(state): State<AppState>,
    Json(request): Json<SigninRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    state
        .hosted_platform
        .check_auth_rate_limit(HostedRateLimitKind::Signin, &request.email)
        .await
        .map_err(|_| ServerError::RateLimited)?;
    let user = state
        .hosted_platform
        .authenticate_user(&request.email, &request.password)
        .await
        .map_err(ServerError::Auth)?;
    state
        .hosted_platform
        .reset_auth_rate_limit(HostedRateLimitKind::Signin, &request.email)
        .await
        .map_err(ServerError::BadRequest)?;
    let session = state.hosted_platform.create_browser_session(&user).await;
    Ok(auth_cookie_response(&user, &session))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> ServerResult<Response> {
    ensure_hosted_enabled(&state)?;

    if let Some(session_id) = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookie| cookie_value(cookie, HOSTED_SESSION_COOKIE))
    {
        if let Some(session) = state.hosted_platform.browser_session(&session_id).await {
            let csrf = headers.get(HOSTED_CSRF_HEADER).and_then(|value| value.to_str().ok());
            if csrf != Some(session.csrf_token.as_str()) {
                return Err(ServerError::Forbidden("CSRF token is invalid".to_string()));
            }
        }
        state.hosted_platform.delete_browser_session(&session_id).await;
    }

    Ok(logout_cookie_response())
}

pub async fn current_user(
    State(state): State<AppState>,
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let (_session, user) = hosted_session_user_from_headers(&state, &headers).await?;
    if user.tenant_id != tenant_ctx.tenant_id().as_str() {
        return Err(ServerError::Forbidden(
            "hosted session tenant does not match request tenant".to_string(),
        ));
    }

    Ok(Json(current_user_response(&user)))
}

pub async fn github_oauth_start(
    State(state): State<AppState>,
    Json(request): Json<RedirectRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let redirect_uri = safe_hosted_redirect(
        request.redirect_uri,
        "http://app.agent-harbor.local/auth/oauth/github/callback",
    )?;
    let idp_state = state.hosted_platform.create_oauth_state("github", redirect_uri.clone()).await;
    Ok(Json(json!({
        "authorizationUrl": format!(
            "http://identity.agent-harbor.local/social/github?redirect_uri={}&state={}",
            urlencoding::encode(&redirect_uri),
            idp_state
        )
    })))
}

pub async fn github_oauth_callback(
    State(state): State<AppState>,
    Query(query): Query<HostedIdentityCallbackQuery>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let code = require_fixture_code(query.code)?;
    let state_id = require_callback_state(query.state)?;
    let stored = state
        .hosted_platform
        .consume_oauth_state("github", &state_id)
        .await
        .map_err(ServerError::BadRequest)?;
    let redirect_uri = safe_hosted_redirect(
        Some(stored.redirect_uri),
        "http://app.agent-harbor.local/auth/oauth/github/callback",
    )?;
    Ok(Json(json!({
        "ok": true,
        "provider": "github",
        "redirectUri": redirect_uri,
        "stateAccepted": true,
        "codeAccepted": !code.is_empty(),
    })))
}

#[derive(Debug, Deserialize)]
pub struct SocialStartRequest {
    #[serde(rename = "redirectUri")]
    redirect_uri: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SocialCallbackRequest {
    /// The provider-asserted subject (stable id). The mock IdP returns this.
    subject: String,
    email: String,
    name: Option<String>,
    #[serde(rename = "emailVerified", alias = "email_verified", default)]
    email_verified: bool,
    /// State minted at start (single-use, replay-protected).
    state: String,
    /// When true, link to an existing email-matched account explicitly.
    #[serde(rename = "confirmLink", alias = "confirm_link", default)]
    confirm_link: bool,
}

/// Generic social-provider OAuth/OIDC start for GitHub, Google, Apple, Microsoft,
/// and GitLab. Drives the REAL [`ah_auth::OAuthProvider`] adapter to build the
/// authorize URL against the local mock IdP, and mints a single-use state.
pub async fn social_oauth_start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(request): Json<SocialStartRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let oauth_provider = ah_auth::OAuthProvider::from_slug(&provider)
        .map_err(|e| ServerError::BadRequest(e.to_string()))?;
    let redirect_uri = safe_hosted_redirect(
        request.redirect_uri,
        &format!("http://app.agent-harbor.local/auth/oauth/{provider}/callback"),
    )?;
    let idp_state = state
        .hosted_platform
        .create_oauth_state(oauth_provider.slug(), redirect_uri.clone())
        .await;

    // Build a real authorize URL via the provider adapter, but point its token /
    // userinfo endpoints at the local mock IdP (no live provider).
    let config = ah_auth::OAuthConfig {
        client_id: format!("agent-harbor-{}-fixture", oauth_provider.slug()),
        client_secret: "fixture-secret".to_string(),
        redirect_uri: redirect_uri.clone(),
        scopes: vec![
            "openid".to_string(),
            "email".to_string(),
            "profile".to_string(),
        ],
        token_endpoint_override: None,
        userinfo_endpoint_override: None,
    };
    let upstream_authorize_url = oauth_provider.adapter().authorize_url(
        &config,
        &ah_auth::AuthorizeParams {
            state: &idp_state,
            ..Default::default()
        },
    );
    let mut authorization_url = format!(
        "http://identity.agent-harbor.local/social/{}?redirect_uri={}&state={}",
        oauth_provider.slug(),
        urlencoding::encode(&redirect_uri),
        idp_state
    );
    if let Some(email) = request.email.as_deref() {
        authorization_url.push_str("&login_hint=");
        authorization_url.push_str(&urlencoding::encode(email));
    }
    Ok(Json(json!({
        "authorizationUrl": authorization_url,
        "upstreamAuthorizeUrl": upstream_authorize_url,
        "provider": oauth_provider.slug(),
        "state": idp_state,
    })))
}

/// Generic social-provider callback: validates the single-use state and resolves
/// the provider profile to a local account using the central account-linking
/// rule (never auto-links two providers on email alone).
pub async fn social_oauth_callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(request): Json<SocialCallbackRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let oauth_provider = ah_auth::OAuthProvider::from_slug(&provider)
        .map_err(|e| ServerError::BadRequest(e.to_string()))?;
    let state_id = require_callback_state(Some(request.state))?;
    state
        .hosted_platform
        .consume_oauth_state(oauth_provider.slug(), &state_id)
        .await
        .map_err(ServerError::BadRequest)?;

    if request.subject.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "provider subject is required".to_string(),
        ));
    }

    let (user, action) = state
        .hosted_platform
        .upsert_social_identity(
            oauth_provider.slug(),
            &request.subject,
            &request.email,
            request.name,
            request.email_verified,
            request.confirm_link,
        )
        .await
        .map_err(ServerError::BadRequest)?;

    Ok(Json(json!({
        "ok": true,
        "provider": oauth_provider.slug(),
        "accountAction": action,
        "userId": user.id,
        "email": user.email,
    })))
}

pub async fn enterprise_oidc_start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(request): Json<EnterpriseOidcStartRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let redirect_uri = safe_hosted_redirect(
        request.redirect_uri,
        "http://app.agent-harbor.local/auth/sso/oidc/callback",
    )?;
    let idp_state = state
        .hosted_platform
        .create_oidc_state(
            &provider,
            redirect_uri.clone(),
            oidc_issuer(&provider),
            HOSTED_FIXTURE_OIDC_AUDIENCE.to_string(),
            fixture_identity_expires_at(),
        )
        .await;
    let nonce = required_identity_field(idp_state.nonce.as_deref(), "OIDC nonce")?;
    let pkce_challenge =
        required_identity_field(idp_state.pkce_challenge.as_deref(), "OIDC PKCE challenge")?;
    let mut authorization_url = format!(
        "http://identity.agent-harbor.local/enterprise/oidc/{}/start?redirect_uri={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256&client_id={}",
        urlencoding::encode(&provider),
        urlencoding::encode(&redirect_uri),
        idp_state.id,
        urlencoding::encode(nonce),
        urlencoding::encode(pkce_challenge),
        urlencoding::encode(HOSTED_FIXTURE_OIDC_AUDIENCE)
    );
    if let Some(email) = request.email {
        authorization_url.push_str("&login_hint=");
        authorization_url.push_str(&urlencoding::encode(&email));
    }
    Ok(Json(json!({
        "authorizationUrl": authorization_url,
        "fixtureCode": fixture_oidc_code(&idp_state)?,
        "fixtureIdToken": signed_fixture_oidc_id_token(&provider, &idp_state)?,
    })))
}

pub async fn enterprise_oidc_callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<HostedIdentityCallbackQuery>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let code = require_fixture_code(query.code)?;
    let state_id = require_callback_state(query.state)?;
    let id_token = query
        .id_token
        .ok_or_else(|| ServerError::BadRequest("idToken is required".to_string()))?;
    let stored = state
        .hosted_platform
        .consume_oidc_state(&provider, &state_id)
        .await
        .map_err(ServerError::BadRequest)?;
    verify_fixture_oidc_id_token(&provider, &stored, &id_token)?;
    let expected_code = fixture_oidc_code(&stored)?;
    if code != expected_code {
        return Err(ServerError::BadRequest(
            "OIDC authorization code is invalid for state".to_string(),
        ));
    }
    let redirect_uri = safe_hosted_redirect(
        Some(stored.redirect_uri),
        "http://app.agent-harbor.local/auth/sso/oidc/callback",
    )?;
    Ok(Json(json!({
        "ok": true,
        "provider": provider,
        "redirectUri": redirect_uri,
        "stateAccepted": true,
        "codeAccepted": true,
    })))
}

pub async fn enterprise_saml_start(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Json(request): Json<RedirectRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let redirect_uri = safe_hosted_redirect(
        request.redirect_uri,
        "http://app.agent-harbor.local/auth/sso/saml/callback",
    )?;
    let relay_state = state
        .hosted_platform
        .create_saml_relay_state(&provider, redirect_uri.clone())
        .await;
    let authorization_url = format!(
        "http://identity.agent-harbor.local/enterprise/saml/{}/start?redirect_uri={}&RelayState={}",
        urlencoding::encode(&provider),
        urlencoding::encode(&redirect_uri),
        relay_state
    );
    let recipient = saml_recipient(&provider);
    let fixture_saml_response = signed_fixture_saml_response(&provider, &recipient)?;
    Ok(Json(json!({
        "authorizationUrl": authorization_url,
        "redirectUrl": authorization_url,
        "fixtureSamlResponse": fixture_saml_response,
        "relayState": relay_state,
    })))
}

pub async fn enterprise_saml_acs(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    body: String,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let fields: std::collections::HashMap<String, String> =
        form_urlencoded::parse(body.as_bytes()).into_owned().collect();
    let saml_response = fields.get("SAMLResponse").ok_or_else(|| {
        ServerError::BadRequest("SAMLResponse form field is required".to_string())
    })?;
    let relay_state = fields
        .get("RelayState")
        .ok_or_else(|| ServerError::BadRequest("RelayState form field is required".to_string()))?;
    let stored = state
        .hosted_platform
        .consume_saml_relay_state(&provider, relay_state)
        .await
        .map_err(ServerError::BadRequest)?;
    verify_fixture_saml_blob(&provider, &saml_recipient(&provider), saml_response)?;
    Ok(Json(json!({
        "ok": true,
        "provider": "saml",
        "redirectUri": stored.redirect_uri,
        "relayStateAccepted": true,
    })))
}

pub async fn create_org(
    State(state): State<AppState>,
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    Json(request): Json<CreateOrgRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    let org = state
        .hosted_platform
        .create_org(tenant_ctx.tenant_id().as_str(), request.name, request.slug)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "org": org, "id": org.id })),
    ))
}

pub async fn get_org(
    State(state): State<AppState>,
    axum::Extension(tenant_ctx): axum::Extension<TenantContext>,
    Path(org_id): Path<String>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let org = state
        .hosted_platform
        .get_org(tenant_ctx.tenant_id().as_str(), &org_id)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("organization '{}' not found", org_id)))?;
    Ok(Json(json!({ "org": org, "id": org.id })))
}

pub async fn passkey_registration_options(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<PasskeyRegistrationOptionsRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let challenge = state
        .hosted_platform
        .create_passkey_registration_challenge(&claims.sub, tenant_id)
        .await;
    Ok(Json(json!({
        "challenge": challenge.id,
        "publicKey": {
            "challenge": challenge.id,
            "rp": { "name": "Agent Harbor Local" },
            "user": {
                "id": claims.sub,
                "displayName": request.display_name.unwrap_or_else(|| "Agent Harbor User".to_string())
            }
        }
    })))
}

pub async fn passkey_registration_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<PasskeyRegistrationVerifyRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let passkey = state
        .hosted_platform
        .verify_passkey_registration(
            &claims.sub,
            tenant_id,
            request
                .challenge_id
                .as_deref()
                .ok_or_else(|| ServerError::BadRequest("challengeId is required".to_string()))?,
            request.credential,
            request.display_name,
        )
        .await
        .map_err(ServerError::BadRequest)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "ok": true,
            "passkeyId": passkey.id,
            "credential": passkey.credential,
        })),
    ))
}

pub async fn passkey_authentication_options(
    State(state): State<AppState>,
    Json(request): Json<PasskeyAuthenticationOptionsRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let challenge = state
        .hosted_platform
        .create_passkey_authentication_challenge(request.user_hint)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({
        "challenge": challenge.id,
        "publicKey": { "challenge": challenge.id }
    })))
}

pub async fn passkey_authentication_verify(
    State(state): State<AppState>,
    Json(request): Json<PasskeyAuthenticationVerifyRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    let user = state
        .hosted_platform
        .verify_passkey_authentication(
            request
                .challenge_id
                .as_deref()
                .ok_or_else(|| ServerError::BadRequest("challengeId is required".to_string()))?,
            request.credential,
        )
        .await
        .map_err(ServerError::BadRequest)?;
    let session = state.hosted_platform.create_browser_session(&user).await;
    Ok(auth_cookie_response(&user, &session))
}

pub async fn two_factor_challenge(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TwoFactorChallengeRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    if request.method != "passkey" {
        return Err(ServerError::BadRequest(
            "only passkey 2fa challenge is available in local readiness".to_string(),
        ));
    }
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let challenge = state
        .hosted_platform
        .create_second_factor_challenge(&claims.sub, tenant_id)
        .await;
    Ok(Json(json!({
        "challenge": challenge.id,
        "challengeId": challenge.id,
        "challenge_id": challenge.id,
        "method": "passkey",
    })))
}

pub async fn two_factor_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TwoFactorVerifyRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    if request.method != "passkey" {
        return Err(ServerError::BadRequest(
            "only passkey 2fa verification is available in local readiness".to_string(),
        ));
    }
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let credential = request
        .credential
        .ok_or_else(|| ServerError::BadRequest("credential is required".to_string()))?;
    let challenge_id = request
        .challenge_id
        .ok_or_else(|| ServerError::BadRequest("challengeId is required".to_string()))?;
    state
        .hosted_platform
        .verify_second_factor(&claims.sub, tenant_id, &challenge_id, credential)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "method": "passkey" })))
}

pub async fn totp_enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let enrollment = state.hosted_platform.enroll_totp(&claims.sub, tenant_id).await;
    Ok(Json(json!({
        "secret": enrollment.secret,
        "otpauthUrl": format!(
            "otpauth://totp/Agent%20Harbor:{}?secret={}&issuer=Agent%20Harbor",
            urlencoding::encode(&claims.sub),
            enrollment.secret
        ),
        "otpauth_url": format!(
            "otpauth://totp/Agent%20Harbor:{}?secret={}&issuer=Agent%20Harbor",
            urlencoding::encode(&claims.sub),
            enrollment.secret
        ),
        "challengeId": uuid::Uuid::new_v4().to_string(),
    })))
}

pub async fn totp_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TotpVerifyRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let expected_code = std::env::var("AGENT_HARBOR_READINESS_TOTP_CODE")
        .unwrap_or_else(|_| DEFAULT_READINESS_TOTP_CODE.to_string());
    state
        .hosted_platform
        .verify_totp(&claims.sub, tenant_id, &request.code, &expected_code)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "method": "totp" })))
}

// ===========================================================================
// M15 real identity endpoints (WebAuthn ES256, RFC 6238 TOTP, return-targets,
// refresh families, session rotation, 2FA policy).
// ===========================================================================

#[derive(Debug, Deserialize)]
pub struct WebauthnRegistrationOptionsRequest {
    #[serde(rename = "displayName")]
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct WebauthnRegistrationVerifyRequest {
    #[serde(rename = "challengeId")]
    challenge_id: String,
    #[serde(rename = "credentialId")]
    credential_id: String,
    #[serde(rename = "publicKey")]
    public_key: String,
    #[serde(rename = "signCount", default)]
    sign_count: u32,
}

#[derive(Debug, Deserialize)]
pub struct WebauthnAssertionRequest {
    #[serde(rename = "challengeId")]
    challenge_id: String,
    #[serde(rename = "credentialId")]
    credential_id: String,
    #[serde(rename = "authenticatorData")]
    authenticator_data: String,
    #[serde(rename = "clientDataJSON", alias = "clientDataJson")]
    client_data_json: String,
    signature: String,
}

#[derive(Debug, Deserialize)]
pub struct ResolveReturnTargetRequest {
    #[serde(rename = "returnTo", alias = "transactionId")]
    return_to: String,
}

#[derive(Debug, Deserialize)]
pub struct RefreshRotateRequest {
    #[serde(rename = "familyId")]
    family_id: String,
    token: String,
}

fn assertion_from_request(req: &WebauthnAssertionRequest) -> ah_auth::AssertionResponse {
    ah_auth::AssertionResponse {
        credential_id: req.credential_id.clone(),
        authenticator_data: req.authenticator_data.clone(),
        client_data_json: req.client_data_json.clone(),
        signature: req.signature.clone(),
    }
}

/// Begin a REAL WebAuthn registration ceremony (ES256). Returns a fresh
/// challenge bound to the authenticated user.
pub async fn webauthn_registration_options(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WebauthnRegistrationOptionsRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let (challenge_id, challenge, rp_id) =
        state.hosted_platform.begin_webauthn_registration(&claims.sub, tenant_id).await;
    Ok(Json(json!({
        "challengeId": challenge_id,
        "publicKey": {
            "challenge": challenge,
            "rp": { "id": rp_id, "name": "Agent Harbor" },
            "user": {
                "id": claims.sub,
                "displayName": request.display_name.unwrap_or_else(|| "Agent Harbor User".to_string()),
            },
            "pubKeyCredParams": [{ "type": "public-key", "alg": -7 }],
        },
    })))
}

/// Finish WebAuthn registration: store the credential public key for the user.
pub async fn webauthn_registration_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WebauthnRegistrationVerifyRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let credential = ah_auth::RegisteredCredential {
        credential_id: request.credential_id,
        public_key: request.public_key,
        sign_count: request.sign_count,
    };
    state
        .hosted_platform
        .finish_webauthn_registration(&claims.sub, tenant_id, &request.challenge_id, credential)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok((StatusCode::CREATED, Json(json!({ "ok": true }))))
}

/// Begin a REAL WebAuthn authentication ceremony (primary login). Requires a
/// session that identifies the user (the discoverable-credential flow points to
/// the canonical user; the local harness authenticates the current session).
pub async fn webauthn_authentication_options(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let (challenge_id, challenge) = state
        .hosted_platform
        .begin_webauthn_authentication(&claims.sub, tenant_id, false)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({
        "challengeId": challenge_id,
        "publicKey": { "challenge": challenge },
    })))
}

/// Verify a REAL WebAuthn authentication assertion and (re)issue a session.
pub async fn webauthn_authentication_verify(
    State(state): State<AppState>,
    Json(request): Json<WebauthnAssertionRequest>,
) -> ServerResult<impl IntoResponse> {
    ensure_hosted_enabled(&state)?;
    let assertion = assertion_from_request(&request);
    let user = state
        .hosted_platform
        .verify_webauthn_assertion(&request.challenge_id, &assertion, false)
        .await
        .map_err(ServerError::BadRequest)?;
    let session = state.hosted_platform.create_browser_session(&user).await;
    Ok(auth_cookie_response(&user, &session))
}

/// Begin a WebAuthn second-factor ceremony for the authenticated user.
pub async fn webauthn_second_factor_options(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let (challenge_id, challenge) = state
        .hosted_platform
        .begin_webauthn_authentication(&claims.sub, tenant_id, true)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({
        "challengeId": challenge_id,
        "publicKey": { "challenge": challenge },
    })))
}

/// Verify a WebAuthn second-factor assertion (passkey-as-2FA).
pub async fn webauthn_second_factor_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<WebauthnAssertionRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let _claims = hosted_claims(&state, &headers).await?;
    let assertion = assertion_from_request(&request);
    state
        .hosted_platform
        .verify_webauthn_assertion(&request.challenge_id, &assertion, true)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "method": "passkey" })))
}

/// Enroll a REAL authenticator-app TOTP secret + single-use recovery codes.
pub async fn totp_app_enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let (secret, otpauth_url, recovery_codes) =
        state.hosted_platform.enroll_totp_app(&claims.sub, tenant_id, &claims.sub).await;
    Ok(Json(json!({
        "secret": secret,
        "otpauthUrl": otpauth_url,
        "recoveryCodes": recovery_codes,
    })))
}

/// Verify a REAL RFC 6238 TOTP code.
pub async fn totp_app_verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TotpVerifyRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    state
        .hosted_platform
        .verify_totp_app(&claims.sub, tenant_id, &request.code)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "method": "totp" })))
}

/// Disable authenticator-app TOTP for the user.
pub async fn totp_app_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    state
        .hosted_platform
        .disable_totp_app(&claims.sub, tenant_id)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
pub struct RecoveryCodeRequest {
    code: String,
}

/// Consume a single-use TOTP recovery code (authenticator lost).
pub async fn totp_recovery_consume(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RecoveryCodeRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    state
        .hosted_platform
        .consume_recovery_code(&claims.sub, tenant_id, &request.code)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true })))
}

/// Rotate recovery codes after a strong reauthentication.
pub async fn totp_recovery_rotate(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let tenant_id = require_claim_tenant(&claims)?;
    let recovery_codes = state
        .hosted_platform
        .rotate_recovery_codes(&claims.sub, tenant_id)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "recoveryCodes": recovery_codes })))
}

/// Resolve a signed return-target transaction id back to its allowlisted URL.
pub async fn resolve_return_target(
    State(state): State<AppState>,
    Json(request): Json<ResolveReturnTargetRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let target = state
        .hosted_platform
        .resolve_return_target(&request.return_to)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "target": target })))
}

/// Issue a fresh refresh-token family for the authenticated user (on login). The
/// browser never sees provider tokens; this is the server-managed refresh family
/// used to mint access tokens with rotation + reuse detection.
pub async fn refresh_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let (family_id, token) = state
        .hosted_platform
        .issue_refresh_family(&claims.sub)
        .await
        .map_err(ServerError::Internal)?;
    Ok(Json(
        json!({ "ok": true, "familyId": family_id, "token": token }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct SessionRotateRequest {
    /// The privilege transition that triggered the rotation (login / step_up /
    /// org_switch).
    event: String,
    /// Legacy test harness field. Role changes are server-owned and must never
    /// be accepted from a browser session rotation request.
    #[serde(default)]
    roles: Option<Vec<String>>,
}

/// Rotate the browser session id after a privilege transition (login, step-up
/// 2FA, acting-org switch). The old session id is invalidated so it can never be
/// replayed as the new, higher-privilege session.
pub async fn session_rotate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SessionRotateRequest>,
) -> ServerResult<Response> {
    ensure_hosted_enabled(&state)?;
    let (session, user) = hosted_session_user_from_headers(&state, &headers).await?;
    // CSRF check (state-changing browser request).
    let csrf = headers.get(HOSTED_CSRF_HEADER).and_then(|value| value.to_str().ok());
    if csrf != Some(session.csrf_token.as_str()) {
        return Err(ServerError::Forbidden("CSRF token is invalid".to_string()));
    }
    if let Some(roles) = request.roles {
        tracing::warn!(
            target: "ah_audit",
            event = "hosted_role_mass_assignment_rejected",
            user_id = %user.id,
            requested_roles = ?roles,
            "rejected browser-supplied role change on session rotation"
        );
        return Err(ServerError::Forbidden(
            "role changes must be performed by a trusted server-side control plane".to_string(),
        ));
    }
    let new_session = state
        .hosted_platform
        .rotate_browser_session(&session.id, &request.event)
        .await
        .map_err(ServerError::BadRequest)?;
    let user = state
        .hosted_platform
        .user(&user.id)
        .await
        .ok_or_else(|| ServerError::Internal("user vanished after rotation".to_string()))?;
    Ok(auth_cookie_response(&user, &new_session))
}

/// Rotate a refresh token (family reuse detection). Re-presenting a superseded
/// token revokes the whole family and is audit-logged.
pub async fn refresh_rotate(
    State(state): State<AppState>,
    Json(request): Json<RefreshRotateRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let (family_id, token) = state
        .hosted_platform
        .rotate_refresh_token(&request.family_id, &request.token)
        .await
        .map_err(ServerError::Auth)?;
    Ok(Json(
        json!({ "ok": true, "familyId": family_id, "token": token }),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorRequirementRequest {
    #[serde(rename = "orgId", default)]
    org_id: Option<String>,
}

/// Evaluate the 2FA requirement for the authenticated user under platform +
/// org policy, given the factors they have enrolled. Used to enforce that
/// privileged roles cannot complete login without a configured second factor.
pub async fn two_factor_requirement(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TwoFactorRequirementRequest>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers).await?;
    let requirement = state
        .hosted_platform
        .evaluate_two_factor(&claims.sub, request.org_id.as_deref())
        .await
        .map_err(ServerError::BadRequest)?;
    let body = match requirement {
        ah_auth::TwoFactorRequirement::NotRequired => json!({ "requirement": "not_required" }),
        ah_auth::TwoFactorRequirement::RequiredButNotEnrolled => {
            json!({ "requirement": "required_but_not_enrolled" })
        }
        ah_auth::TwoFactorRequirement::Required { acceptable_modes } => {
            let modes: Vec<&str> = acceptable_modes
                .iter()
                .map(|mode| match mode {
                    ah_auth::SecondFactorMode::Passkey => "passkey",
                    ah_auth::SecondFactorMode::Totp => "totp",
                })
                .collect();
            json!({ "requirement": "required", "acceptableModes": modes })
        }
    };
    Ok(Json(body))
}

fn ensure_hosted_enabled(state: &AppState) -> ServerResult<()> {
    if state.config.platform.enabled && state.config.platform.local_identity_fixtures_enabled {
        Ok(())
    } else {
        Err(ServerError::NotFound(
            "hosted platform local identity fixtures are disabled".to_string(),
        ))
    }
}

fn auth_response(user: &HostedUser, session: &HostedBrowserSession) -> HostedAuthResponse {
    HostedAuthResponse {
        csrf_token_camel: session.csrf_token.clone(),
        csrf_token: session.csrf_token.clone(),
        tenant_id_camel: user.tenant_id.clone(),
        tenant_id: user.tenant_id.clone(),
        user: HostedUserResponse {
            id: user.id.clone(),
            email: user.email.clone(),
            name: user.name.clone(),
            role: user.role.clone(),
            platform_role: user.role.clone(),
            roles: user.roles.clone(),
            is_platform_admin: user.is_platform_admin(),
        },
    }
}

fn current_user_response(user: &HostedUser) -> Value {
    json!({
        "id": user.id.clone(),
        "email": user.email.clone(),
        "name": user.name.clone(),
        "tenantId": user.tenant_id.clone(),
        "tenant_id": user.tenant_id.clone(),
        "role": user.role.clone(),
        "platformRole": user.role.clone(),
        "roles": user.roles.clone(),
        "isPlatformAdmin": user.is_platform_admin(),
    })
}

fn auth_cookie_response(user: &HostedUser, session: &HostedBrowserSession) -> Response {
    let body = Json(auth_response(user, session));
    let mut response = (StatusCode::OK, body).into_response();
    append_set_cookie(
        response.headers_mut(),
        &format!(
            "{HOSTED_SESSION_COOKIE}={}; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Strict",
            session.id
        ),
    );
    append_set_cookie(
        response.headers_mut(),
        &format!(
            "{HOSTED_CSRF_COOKIE}={}; Path=/; Max-Age=3600; Secure; SameSite=Strict",
            session.csrf_token
        ),
    );
    response
}

fn logout_cookie_response() -> Response {
    let mut response = Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header(header::LOCATION, HOSTED_MARKETING_ROOT)
        .body(Body::empty())
        .expect("valid logout response");
    append_set_cookie(
        response.headers_mut(),
        &format!("{HOSTED_SESSION_COOKIE}=; Path=/; Max-Age=0; HttpOnly; Secure; SameSite=Strict"),
    );
    append_set_cookie(
        response.headers_mut(),
        &format!("{HOSTED_CSRF_COOKIE}=; Path=/; Max-Age=0; Secure; SameSite=Strict"),
    );
    response
}

fn append_set_cookie(headers: &mut HeaderMap, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.append(header::SET_COOKIE, value);
    }
}

fn request_host(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(':').next())
        .map(|host| host.to_ascii_lowercase())
}

/// The single canonical, authenticated application origin. It is the only host
/// that ever holds a session cookie or makes an auth decision.
const HOSTED_CANONICAL_ORIGIN: &str = "https://agent-harbor.com";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostedAppHostKind {
    /// The canonical authenticated origin (`agent-harbor.com`).
    Canonical,
    /// An app alias (`agent-harbor.dev`, `www.agent-harbor.dev`,
    /// `www.agent-harbor.com`) that permanently (308) redirects to the canonical
    /// origin and never holds a session.
    Alias,
    Local,
}

fn hosted_app_host_kind(host: &str) -> Option<HostedAppHostKind> {
    match host {
        "agent-harbor.com" => Some(HostedAppHostKind::Canonical),
        "www.agent-harbor.com" | "agent-harbor.dev" | "www.agent-harbor.dev" => {
            Some(HostedAppHostKind::Alias)
        }
        "agent-harbor.local"
        | "www.agent-harbor.local"
        | "dev.agent-harbor.local"
        | "www.dev.agent-harbor.local"
        | "app.agent-harbor.local" => Some(HostedAppHostKind::Local),
        _ => None,
    }
}

/// The executor L4 (UDP/QUIC, TCP fallback) ingress host. Executors connect here
/// to reach the durable-HA gateways over the L4 path — NOT the HTTP Worker route.
/// See `platform/specs/Hosted-Front-Door-Worker-Contract.md` §"Executor ingress
/// separation".
pub const EXEC_INGRESS_HOST: &str = "exec.agent-harbor.com";

/// The transport plane a hosted hostname is served on. The HTTP Worker route
/// (browser/API traffic on the app origins) and the executor L4 QUIC route are
/// strictly separate: the HTTP Worker route never carries executor QUIC traffic,
/// and the L4 path never carries browser HTTP.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostedTransportPlane {
    /// Browser/API traffic over the HTTP Worker route (the app origins/aliases).
    HttpWorker,
    /// Executor traffic over the L4 UDP/QUIC (TCP fallback) path to the gateways.
    ExecutorL4Quic,
}

/// Classify a hostname into the transport plane that serves it. `exec.agent-harbor.com`
/// is the executor L4/QUIC plane; the app origins/aliases are the HTTP Worker
/// plane. A host belongs to AT MOST one plane (the two never overlap).
pub fn hosted_transport_plane(host: &str) -> Option<HostedTransportPlane> {
    if host == EXEC_INGRESS_HOST {
        return Some(HostedTransportPlane::ExecutorL4Quic);
    }
    if hosted_app_host_kind(host).is_some() {
        return Some(HostedTransportPlane::HttpWorker);
    }
    None
}

/// Whether `host` carries executor QUIC/UDP traffic (the L4 exec-ingress plane).
pub fn is_executor_l4_ingress(host: &str) -> bool {
    hosted_transport_plane(host) == Some(HostedTransportPlane::ExecutorL4Quic)
}

/// Whether `host` is served by the HTTP Worker route (browser/API).
pub fn is_http_worker_route(host: &str) -> bool {
    hosted_transport_plane(host) == Some(HostedTransportPlane::HttpWorker)
}

/// An allowlist of path prefixes that may be preserved across the alias→canonical
/// 308 redirect. Anything else collapses to `/` so an alias can never carry an
/// arbitrary attacker-chosen path onto the authenticated origin.
fn canonical_redirect_path(uri: &Uri) -> String {
    let path = uri.path();
    let allowed = path == "/"
        || [
            "/portal",
            "/admin",
            "/auth",
            "/assets",
            "/.well-known",
            "/api/v1",
        ]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")));
    if !allowed {
        return "/".to_string();
    }
    match uri.path_and_query() {
        Some(pq) => pq.as_str().to_string(),
        None => path.to_string(),
    }
}

/// Build the 308 permanent redirect from an app alias to the canonical origin,
/// preserving only an allowlisted path. NEVER sets a session cookie.
fn alias_permanent_redirect(uri: &Uri) -> Response {
    let location = format!("{HOSTED_CANONICAL_ORIGIN}{}", canonical_redirect_path(uri));
    Response::builder()
        .status(StatusCode::PERMANENT_REDIRECT)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .expect("valid 308 alias redirect")
}

fn is_public_hosted_webui_path(path: &str) -> bool {
    path == "/auth"
        || path.starts_with("/auth/")
        || path == "/favicon.ico"
        || path == "/manifest.json"
        || path == "/site.webmanifest"
        || path == "/robots.txt"
        || path.starts_with("/assets/")
        || path.starts_with("/.well-known/")
        || is_static_asset_path(path)
}

fn is_admin_hosted_webui_path(path: &str) -> bool {
    path == "/admin" || path.starts_with("/admin/")
}

fn is_static_asset_path(path: &str) -> bool {
    let Some((_, extension)) = path.rsplit_once('.') else {
        return false;
    };
    matches!(
        extension,
        "css"
            | "gif"
            | "ico"
            | "jpg"
            | "jpeg"
            | "js"
            | "json"
            | "map"
            | "png"
            | "svg"
            | "ttf"
            | "wasm"
            | "webmanifest"
            | "webp"
            | "woff"
            | "woff2"
    )
}

fn is_browser_navigation(method: &Method, headers: &HeaderMap) -> bool {
    if !matches!(method, &Method::GET | &Method::HEAD) {
        return false;
    }
    headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .map(|accept| accept.contains("text/html") || accept.contains("*/*"))
        .unwrap_or(true)
}

fn json_unauthorized(message: &str) -> Response {
    let body = json!({
        "error": "unauthorized",
        "message": message,
    });
    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("valid unauthorized response")
}

fn json_forbidden(message: &str) -> Response {
    let body = json!({
        "error": "forbidden",
        "message": message,
    });
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("valid forbidden response")
}

fn unrecognized_host_response(method: &Method, headers: &HeaderMap, path: &str) -> Response {
    if path.starts_with("/api/v1/") || !is_browser_navigation(method, headers) {
        return json_unauthorized("Hosted app host is not configured");
    }

    let body = json!({
        "error": "not_found",
        "message": "hosted browser entrypoint is not configured for this host",
    });
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("valid not-found response")
}

fn redirect_response(location: String) -> Response {
    Response::builder()
        .status(StatusCode::FOUND)
        .header(header::LOCATION, location)
        .body(Body::empty())
        .expect("valid redirect response")
}

fn hosted_return_target(host: &str, uri: &Uri) -> String {
    let path_and_query = uri.path_and_query().map(|value| value.as_str()).unwrap_or("/");
    format!("https://{host}{path_and_query}")
}

fn local_login_location(uri: &Uri) -> String {
    let return_to = uri.path_and_query().map(|value| value.as_str()).unwrap_or("/");
    format!("/auth/login?returnTo={}", urlencoding::encode(return_to))
}

fn safe_hosted_redirect(requested: Option<String>, default_uri: &str) -> ServerResult<String> {
    let redirect_uri = requested.unwrap_or_else(|| default_uri.to_string());
    let parsed = url::Url::parse(&redirect_uri)
        .map_err(|_| ServerError::BadRequest("redirectUri must be absolute".to_string()))?;
    let host = parsed.host_str().unwrap_or_default();
    let safe_host = matches!(
        host,
        "app.agent-harbor.local"
            | "agent-harbor.local"
            | "dev.agent-harbor.local"
            | "localhost"
            | "127.0.0.1"
    );
    if !matches!(parsed.scheme(), "http" | "https") || !safe_host {
        return Err(ServerError::BadRequest(
            "redirectUri must be a same-site local hosted URL".to_string(),
        ));
    }
    Ok(redirect_uri)
}

fn require_callback_state(state: Option<String>) -> ServerResult<String> {
    let state = state.ok_or_else(|| ServerError::BadRequest("state is required".to_string()))?;
    if state.trim() != state || uuid::Uuid::parse_str(&state).is_err() {
        return Err(ServerError::BadRequest("state is malformed".to_string()));
    }
    Ok(state)
}

fn require_fixture_code(code: Option<String>) -> ServerResult<String> {
    let code = code.ok_or_else(|| ServerError::BadRequest("code is required".to_string()))?;
    if code.trim().is_empty() {
        return Err(ServerError::BadRequest("code is required".to_string()));
    }
    Ok(code)
}

fn fixture_identity_expires_at() -> i64 {
    (chrono::Utc::now() + chrono::Duration::seconds(HOSTED_FIXTURE_IDENTITY_TTL_SECONDS))
        .timestamp()
}

fn required_identity_field<'a>(value: Option<&'a str>, name: &str) -> ServerResult<&'a str> {
    value.ok_or_else(|| ServerError::Internal(format!("{name} was not generated")))
}

fn oidc_issuer(provider: &str) -> String {
    format!("http://identity.agent-harbor.local/enterprise/oidc/{provider}")
}

fn fixture_oidc_code(state: &HostedIdentityState) -> ServerResult<String> {
    let nonce = required_identity_field(state.nonce.as_deref(), "OIDC nonce")?;
    let pkce_challenge =
        required_identity_field(state.pkce_challenge.as_deref(), "OIDC PKCE challenge")?;
    let input = format!("{}|{}|{}", state.id, nonce, pkce_challenge);
    Ok(format!(
        "ahoc_{}",
        blake3::keyed_hash(HOSTED_FIXTURE_OIDC_KEY, input.as_bytes()).to_hex()
    ))
}

fn signed_fixture_oidc_id_token(
    provider: &str,
    state: &HostedIdentityState,
) -> ServerResult<String> {
    let issuer = required_identity_field(state.issuer.as_deref(), "OIDC issuer")?;
    let audience = required_identity_field(state.audience.as_deref(), "OIDC audience")?;
    let nonce = required_identity_field(state.nonce.as_deref(), "OIDC nonce")?;
    let expires_at = state
        .expires_at_unix
        .ok_or_else(|| ServerError::Internal("OIDC expiry was not generated".to_string()))?;
    let payload = format!(
        "provider={provider}|issuer={issuer}|audience={audience}|subject=fixture-user|nonce={nonce}|expiresAt={expires_at}"
    );
    let signature = blake3::keyed_hash(HOSTED_FIXTURE_OIDC_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    Ok(format!(
        "AH-OIDC-FIXTURE-V1|{payload}|signature={signature}"
    ))
}

fn verify_fixture_oidc_id_token(
    provider: &str,
    state: &HostedIdentityState,
    id_token: &str,
) -> ServerResult<()> {
    let prefix = "AH-OIDC-FIXTURE-V1|";
    let payload_and_signature = id_token
        .strip_prefix(prefix)
        .ok_or_else(|| ServerError::BadRequest("idToken is malformed".to_string()))?;
    let (payload, signature) = payload_and_signature
        .rsplit_once("|signature=")
        .ok_or_else(|| ServerError::BadRequest("idToken is unsigned".to_string()))?;
    let expected_signature = blake3::keyed_hash(HOSTED_FIXTURE_OIDC_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    if signature != expected_signature {
        return Err(ServerError::BadRequest(
            "idToken signature is invalid".to_string(),
        ));
    }
    let claims = parse_fixture_claims(payload, "idToken")?;
    let expected_issuer = required_identity_field(state.issuer.as_deref(), "OIDC issuer")?;
    let expected_audience = required_identity_field(state.audience.as_deref(), "OIDC audience")?;
    let expected_nonce = required_identity_field(state.nonce.as_deref(), "OIDC nonce")?;
    if claims.get("provider").copied() != Some(provider)
        || claims.get("issuer").copied() != Some(expected_issuer)
        || claims.get("audience").copied() != Some(expected_audience)
        || claims.get("nonce").copied() != Some(expected_nonce)
        || claims.get("subject").is_none_or(|subject| subject.trim().is_empty())
    {
        return Err(ServerError::BadRequest(
            "idToken issuer, audience, subject, or nonce is invalid".to_string(),
        ));
    }
    let expires_at = claims
        .get("expiresAt")
        .ok_or_else(|| ServerError::BadRequest("idToken expiry is required".to_string()))?
        .parse::<i64>()
        .map_err(|_| ServerError::BadRequest("idToken expiry is malformed".to_string()))?;
    if expires_at <= chrono::Utc::now().timestamp() {
        return Err(ServerError::BadRequest("idToken is expired".to_string()));
    }
    Ok(())
}

fn signed_fixture_saml_response(provider: &str, recipient: &str) -> ServerResult<String> {
    let issuer = saml_issuer(provider);
    let destination = saml_destination(provider);
    let expires_at = fixture_identity_expires_at();
    let payload = format!(
        "provider={provider}|issuer={issuer}|audience={HOSTED_FIXTURE_SAML_AUDIENCE}|recipient={recipient}|destination={destination}|expiresAt={expires_at}"
    );
    let signature = blake3::keyed_hash(HOSTED_FIXTURE_SAML_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    Ok(format!(
        "AH-SAML-FIXTURE-V1|{payload}|signature={signature}"
    ))
}

/// TEST-ONLY fixture check for the OSS readiness harness.
///
/// This validates a fabricated `AH-SAML-FIXTURE-V1|...` blob carrying a
/// keyed-blake3 MAC over opaque claims — it is NOT real SAML XML-dsig
/// signature verification. Production hosted-platform SAML must go through
/// `ah_auth::verify_saml_signature`, which validates an actual signed
/// `<saml:Response>` document. Do not wire this into any non-harness path.
fn verify_fixture_saml_blob(
    provider: &str,
    recipient: &str,
    saml_response: &str,
) -> ServerResult<()> {
    let prefix = "AH-SAML-FIXTURE-V1|";
    let payload_and_signature = saml_response
        .strip_prefix(prefix)
        .ok_or_else(|| ServerError::BadRequest("SAMLResponse is malformed".to_string()))?;
    let (payload, signature) = payload_and_signature
        .rsplit_once("|signature=")
        .ok_or_else(|| ServerError::BadRequest("SAMLResponse is unsigned".to_string()))?;
    let expected_signature = blake3::keyed_hash(HOSTED_FIXTURE_SAML_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    if signature != expected_signature {
        return Err(ServerError::BadRequest(
            "SAMLResponse signature is invalid".to_string(),
        ));
    }
    let claims = parse_fixture_claims(payload, "SAMLResponse")?;
    if claims.get("provider").copied() != Some(provider)
        || claims.get("issuer").copied() != Some(saml_issuer(provider).as_str())
        || claims.get("audience").copied() != Some(HOSTED_FIXTURE_SAML_AUDIENCE)
        || claims.get("recipient").copied() != Some(recipient)
        || claims.get("destination").copied() != Some(saml_destination(provider).as_str())
    {
        return Err(ServerError::BadRequest(
            "SAMLResponse issuer, audience, recipient, or destination is invalid".to_string(),
        ));
    }
    let expires_at = claims
        .get("expiresAt")
        .ok_or_else(|| ServerError::BadRequest("SAMLResponse expiry is required".to_string()))?
        .parse::<i64>()
        .map_err(|_| ServerError::BadRequest("SAMLResponse expiry is malformed".to_string()))?;
    if expires_at <= chrono::Utc::now().timestamp() {
        return Err(ServerError::BadRequest(
            "SAMLResponse is expired".to_string(),
        ));
    }
    Ok(())
}

fn parse_fixture_claims<'a>(
    payload: &'a str,
    label: &str,
) -> ServerResult<std::collections::HashMap<&'a str, &'a str>> {
    let mut claims = std::collections::HashMap::new();
    for part in payload.split('|') {
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| ServerError::BadRequest(format!("{label} claim is malformed")))?;
        if key.is_empty() || value.is_empty() || claims.insert(key, value).is_some() {
            return Err(ServerError::BadRequest(format!(
                "{label} claim is missing or duplicated"
            )));
        }
    }
    Ok(claims)
}

fn saml_issuer(provider: &str) -> String {
    format!("http://identity.agent-harbor.local/enterprise/saml/{provider}")
}

fn saml_destination(provider: &str) -> String {
    format!("http://app.agent-harbor.local/api/v1/auth/sso/{provider}/saml/acs")
}

fn saml_recipient(provider: &str) -> String {
    format!("/api/v1/auth/sso/{provider}/saml/acs")
}

async fn hosted_claims(state: &AppState, headers: &HeaderMap) -> ServerResult<Claims> {
    if let Some(auth_header) =
        headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok())
    {
        if let Some(token) = auth_header.strip_prefix("Bearer ") {
            return crate::auth::AuthConfig::with_jwt_secret(
                state.config.jwt_secret.clone().ok_or_else(|| {
                    ServerError::Internal("AH_JWT_SECRET is required".to_string())
                })?,
            )
            .validate_jwt(token);
        }
    }

    let session_id = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookie| cookie_value(cookie, HOSTED_SESSION_COOKIE))
        .ok_or_else(|| ServerError::Auth("missing hosted session cookie".to_string()))?;
    let csrf = headers
        .get(HOSTED_CSRF_HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::Forbidden("CSRF token is required".to_string()))?;

    let (session, user) = state
        .hosted_platform
        .browser_session_user(&session_id)
        .await
        .ok_or_else(|| ServerError::Auth("invalid hosted session cookie".to_string()))?;
    if csrf != session.csrf_token {
        return Err(ServerError::Forbidden("CSRF token is invalid".to_string()));
    }
    Ok(Claims {
        sub: session.user_id,
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: Some("agent-harbor-local-session".to_string()),
        aud: None,
        tenant_id: Some(session.tenant_id),
        project_id: None,
        roles: user.roles,
    })
}

async fn hosted_session_user_from_headers(
    state: &AppState,
    headers: &HeaderMap,
) -> ServerResult<(HostedBrowserSession, HostedUser)> {
    let session_id = headers
        .get(header::COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|cookie| cookie_value(cookie, HOSTED_SESSION_COOKIE))
        .ok_or_else(|| ServerError::Auth("missing hosted session cookie".to_string()))?;

    state
        .hosted_platform
        .browser_session_user(&session_id)
        .await
        .ok_or_else(|| ServerError::Auth("invalid hosted session cookie".to_string()))
}

fn require_claim_tenant(claims: &Claims) -> ServerResult<&str> {
    claims
        .tenant_id
        .as_deref()
        .ok_or_else(|| ServerError::Forbidden("tenant_id claim is required".to_string()))
}

fn cookie_value(cookie_header: &str, name: &str) -> Option<String> {
    cookie_header.split(';').find_map(|part| {
        let (cookie_name, cookie_value) = part.trim().split_once('=')?;
        (cookie_name == name).then(|| cookie_value.to_string())
    })
}
