// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local hosted-platform readiness endpoints.
//!
//! These handlers provide the product-side hosted auth/org/MFA contract used by
//! the local Incus readiness gate. They deliberately keep state in memory while
//! preserving tenant-bound JWTs and challenge/enrollment checks so requests pass
//! through the real tenant middleware before touching protected API state.

use crate::{
    auth::Claims,
    error::{ServerError, ServerResult},
    state::{AppState, HostedBrowserSession, HostedRateLimitKind, HostedUser},
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::form_urlencoded;

const DEFAULT_READINESS_TOTP_CODE: &str = "000000";
const HOSTED_SESSION_COOKIE: &str = "ah_hosted_session";
const HOSTED_CSRF_COOKIE: &str = "ah_csrf";
const HOSTED_CSRF_HEADER: &str = "x-csrf-token";
const HOSTED_FIXTURE_SAML_AUDIENCE: &str = "agent-harbor-hosted-fixture";
const HOSTED_FIXTURE_SAML_KEY: &[u8; 32] = b"agent-harbor-saml-fixture-key!!!";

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
}

pub async fn browser_entrypoint_redirect(headers: HeaderMap) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(':').next())
        .unwrap_or_default();

    if matches!(
        host,
        "agent-harbor.local"
            | "www.agent-harbor.local"
            | "dev.agent-harbor.local"
            | "www.dev.agent-harbor.local"
    ) {
        return (
            StatusCode::FOUND,
            [(
                header::LOCATION,
                header::HeaderValue::from_static("/auth/login"),
            )],
        )
            .into_response();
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
    let idp_state = state.hosted_platform.create_oidc_state(&provider, redirect_uri.clone()).await;
    let mut authorization_url = format!(
        "http://identity.agent-harbor.local/enterprise/oidc/{}/start?redirect_uri={}&state={}",
        urlencoding::encode(&provider),
        urlencoding::encode(&redirect_uri),
        idp_state
    );
    if let Some(email) = request.email {
        authorization_url.push_str("&login_hint=");
        authorization_url.push_str(&urlencoding::encode(&email));
    }
    Ok(Json(json!({ "authorizationUrl": authorization_url })))
}

pub async fn enterprise_oidc_callback(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    Query(query): Query<HostedIdentityCallbackQuery>,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let code = require_fixture_code(query.code)?;
    let state_id = require_callback_state(query.state)?;
    let stored = state
        .hosted_platform
        .consume_oidc_state(&provider, &state_id)
        .await
        .map_err(ServerError::BadRequest)?;
    let redirect_uri = safe_hosted_redirect(
        Some(stored.redirect_uri),
        "http://app.agent-harbor.local/auth/sso/oidc/callback",
    )?;
    Ok(Json(json!({
        "ok": true,
        "provider": provider,
        "redirectUri": redirect_uri,
        "stateAccepted": true,
        "codeAccepted": !code.is_empty(),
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
    let fixture_saml_response = signed_fixture_saml_response(&provider, &recipient);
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
    verify_fixture_saml_response(&provider, &saml_recipient(&provider), saml_response)?;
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
        },
    }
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

fn append_set_cookie(headers: &mut HeaderMap, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.append(header::SET_COOKIE, value);
    }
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

fn signed_fixture_saml_response(provider: &str, recipient: &str) -> String {
    let payload = format!(
        "provider={provider}|audience={HOSTED_FIXTURE_SAML_AUDIENCE}|recipient={recipient}"
    );
    let signature = blake3::keyed_hash(HOSTED_FIXTURE_SAML_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    format!("AH-SAML-FIXTURE-V1|{payload}|signature={signature}")
}

fn verify_fixture_saml_response(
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
    let expected_payload = format!(
        "provider={provider}|audience={HOSTED_FIXTURE_SAML_AUDIENCE}|recipient={recipient}"
    )
    .to_string();
    if payload != expected_payload {
        return Err(ServerError::BadRequest(
            "SAMLResponse audience or recipient is invalid".to_string(),
        ));
    }
    let expected_signature = blake3::keyed_hash(HOSTED_FIXTURE_SAML_KEY, payload.as_bytes())
        .to_hex()
        .to_string();
    if signature != expected_signature {
        return Err(ServerError::BadRequest(
            "SAMLResponse signature is invalid".to_string(),
        ));
    }
    Ok(())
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

    let session = state
        .hosted_platform
        .browser_session(&session_id)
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
        roles: vec!["user".to_string()],
    })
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
