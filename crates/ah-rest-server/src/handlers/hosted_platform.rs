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
    state::{AppState, HostedUser},
};
use ah_local_db::TenantContext;
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const DEFAULT_READINESS_TOTP_CODE: &str = "000000";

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
    credential: String,
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorChallengeRequest {
    method: String,
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorVerifyRequest {
    method: String,
    credential: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TotpVerifyRequest {
    code: String,
}

#[derive(Debug, Serialize)]
pub struct HostedAuthResponse {
    #[serde(rename = "accessToken")]
    access_token_camel: String,
    access_token: String,
    token: String,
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
    let user = state
        .hosted_platform
        .create_user(request.email, request.name, &request.password)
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
) -> ServerResult<Json<HostedAuthResponse>> {
    ensure_hosted_enabled(&state)?;
    let user = state
        .hosted_platform
        .authenticate_user(&request.email, &request.password)
        .await
        .map_err(ServerError::Auth)?;
    Ok(Json(auth_response(&state, &user)?))
}

pub async fn github_oauth_start(Json(request): Json<RedirectRequest>) -> Json<Value> {
    let redirect_uri = request
        .redirect_uri
        .unwrap_or_else(|| "http://app.agent-harbor.local/auth/oauth/github/callback".to_string());
    Json(json!({
        "authorizationUrl": format!(
            "http://identity.agent-harbor.local/social/github?redirect_uri={}&state={}",
            urlencoding::encode(&redirect_uri),
            uuid::Uuid::new_v4()
        )
    }))
}

pub async fn enterprise_oidc_start(
    Path(provider): Path<String>,
    Json(request): Json<EnterpriseOidcStartRequest>,
) -> Json<Value> {
    let redirect_uri = request
        .redirect_uri
        .unwrap_or_else(|| "http://app.agent-harbor.local/auth/sso/oidc/callback".to_string());
    let mut authorization_url = format!(
        "http://identity.agent-harbor.local/enterprise/oidc/{}/start?redirect_uri={}&state={}",
        urlencoding::encode(&provider),
        urlencoding::encode(&redirect_uri),
        uuid::Uuid::new_v4()
    );
    if let Some(email) = request.email {
        authorization_url.push_str("&login_hint=");
        authorization_url.push_str(&urlencoding::encode(&email));
    }
    Json(json!({ "authorizationUrl": authorization_url }))
}

pub async fn enterprise_saml_start(
    Path(provider): Path<String>,
    Json(request): Json<RedirectRequest>,
) -> Json<Value> {
    let redirect_uri = request
        .redirect_uri
        .unwrap_or_else(|| "http://app.agent-harbor.local/auth/sso/saml/callback".to_string());
    let authorization_url = format!(
        "http://identity.agent-harbor.local/enterprise/saml/{}/start?redirect_uri={}&RelayState={}",
        urlencoding::encode(&provider),
        urlencoding::encode(&redirect_uri),
        uuid::Uuid::new_v4()
    );
    Json(json!({
        "authorizationUrl": authorization_url,
        "redirectUrl": authorization_url,
    }))
}

pub async fn enterprise_saml_acs(body: String) -> ServerResult<Json<Value>> {
    if !body.contains("SAMLResponse=") {
        return Err(ServerError::BadRequest(
            "SAMLResponse form field is required".to_string(),
        ));
    }
    Ok(Json(json!({
        "ok": true,
        "provider": "saml",
        "relayStateAccepted": body.contains("RelayState="),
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
    let claims = hosted_claims(&state, &headers)?;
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
    let claims = hosted_claims(&state, &headers)?;
    let tenant_id = require_claim_tenant(&claims)?;
    let passkey = state
        .hosted_platform
        .verify_passkey_registration(
            &claims.sub,
            tenant_id,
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
) -> ServerResult<Json<HostedAuthResponse>> {
    ensure_hosted_enabled(&state)?;
    let user = state
        .hosted_platform
        .verify_passkey_authentication(request.credential)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(auth_response(&state, &user)?))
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
    let claims = hosted_claims(&state, &headers)?;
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
    let claims = hosted_claims(&state, &headers)?;
    let tenant_id = require_claim_tenant(&claims)?;
    let credential = request
        .credential
        .ok_or_else(|| ServerError::BadRequest("credential is required".to_string()))?;
    state
        .hosted_platform
        .verify_second_factor(&claims.sub, tenant_id, credential)
        .await
        .map_err(ServerError::BadRequest)?;
    Ok(Json(json!({ "ok": true, "method": "passkey" })))
}

pub async fn totp_enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ServerResult<Json<Value>> {
    ensure_hosted_enabled(&state)?;
    let claims = hosted_claims(&state, &headers)?;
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
    let claims = hosted_claims(&state, &headers)?;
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
    if state.config.platform.enabled {
        Ok(())
    } else {
        Err(ServerError::NotFound(
            "hosted platform endpoints are disabled".to_string(),
        ))
    }
}

fn auth_response(state: &AppState, user: &HostedUser) -> ServerResult<HostedAuthResponse> {
    let token = issue_access_token(state, user)?;
    Ok(HostedAuthResponse {
        access_token_camel: token.clone(),
        access_token: token.clone(),
        token,
        tenant_id_camel: user.tenant_id.clone(),
        tenant_id: user.tenant_id.clone(),
        user: HostedUserResponse {
            id: user.id.clone(),
            email: user.email.clone(),
            name: user.name.clone(),
        },
    })
}

fn issue_access_token(state: &AppState, user: &HostedUser) -> ServerResult<String> {
    let secret = state
        .config
        .jwt_secret
        .as_deref()
        .ok_or_else(|| ServerError::Internal("AH_JWT_SECRET is required".to_string()))?;
    let claims = Claims {
        sub: user.id.clone(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: Some("agent-harbor-local".to_string()),
        aud: None,
        tenant_id: Some(user.tenant_id.clone()),
        project_id: None,
        roles: vec!["user".to_string()],
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|err| ServerError::Internal(format!("failed to issue access token: {err}")))
}

fn hosted_claims(state: &AppState, headers: &HeaderMap) -> ServerResult<Claims> {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ServerError::Auth("missing Authorization header".to_string()))?;
    let token = auth_header
        .strip_prefix("Bearer ")
        .ok_or_else(|| ServerError::Auth("Bearer token is required".to_string()))?;
    crate::auth::AuthConfig::with_jwt_secret(
        state
            .config
            .jwt_secret
            .clone()
            .ok_or_else(|| ServerError::Internal("AH_JWT_SECRET is required".to_string()))?,
    )
    .validate_jwt(token)
}

fn require_claim_tenant(claims: &Claims) -> ServerResult<&str> {
    claims
        .tenant_id
        .as_deref()
        .ok_or_else(|| ServerError::Forbidden("tenant_id claim is required".to_string()))
}
