// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OSS single-user API-key → session exchange (Self-Hosted-Fleet.md §3.1).
//!
//! An OSS single-user server (SQLite, API-key authentication) does not serve the
//! hosted platform's browser / device-authorization OAuth endpoints. `ah login`
//! still needs a platform-shaped session so the rest of the fleet flow
//! (`/executors/self-enroll` and the client's session store) is one mechanism
//! rather than two. These two routes provide exactly that, and nothing more:
//!
//! * `POST /api/v1/auth/api-key/session` exchanges a valid `Authorization: ApiKey
//!   <key>` for an HS256 session: `{ access_token, refresh_token, token_type,
//!   expires_in, user_id }`. The access token's subject is the deployment's fixed
//!   owner id (the same id `executor_enrollment::owner_principal` anchors a
//!   single-user self-enrollment to), so self-enroll's ownership anchoring
//!   applies unchanged. A key that the server attributes to a specific user
//!   (`api_keys`) yields a session for that user instead, so the exchange never
//!   widens what the presented key could already do. The API key itself is
//!   never embedded in either token.
//! * `POST /api/v1/auth/token` implements the `grant_type=refresh_token` grant
//!   for the sessions minted above, so a stored session can be renewed without
//!   presenting the API key again.
//!
//! Both routes are mounted only on a single-user, non-hosted server (the hosted
//! platform router owns `/api/v1/auth/token` there), are tenant-exempt (see
//! `middleware::tenant::is_tenant_exempt_path`), and authenticate their caller
//! themselves: the exchange validates the API key, the refresh grant validates
//! the refresh token. The signing key is the server's configured `jwt_secret`;
//! without one, both routes fail closed with 503 (a minted token could never be
//! validated by the auth layer anyway).
//!
//! # Why the refresh token is not a usable access token
//!
//! Both tokens are HS256 JWTs, but the refresh token is signed with a key
//! *derived* from the deployment signing key (domain-separated, see
//! [`refresh_signing_secret`]). The REST auth layer only knows the base signing
//! key, so a refresh token presented as `Authorization: Bearer` fails signature
//! validation there — it can only be spent at `/api/v1/auth/token`. This keeps
//! the grant stateless (no server-side refresh-token store) without letting a
//! long-lived refresh token stand in for a short-lived access token. The
//! `token_use` marker additionally keeps an access token from being replayed as
//! a refresh token.

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};

use crate::auth::{AuthConfig, Claims};
use crate::state::AppState;

/// Access-token lifetime handed back as `expires_in` (seconds). Matches the
/// hosted platform's session TTL so a client's early-refresh skew logic behaves
/// the same against either edition.
const ACCESS_TOKEN_TTL_SECS: i64 = 3600;

/// Refresh-token lifetime (seconds). Long enough that a machine that sleeps for
/// a weekend can still refresh without a fresh `ah login`, short enough that a
/// leaked refresh token is not indefinitely useful.
const REFRESH_TOKEN_TTL_SECS: i64 = 30 * 24 * 3600;

/// Marks a refresh JWT so a token minted for one purpose cannot be replayed as
/// the other. Access tokens carry no `token_use`.
const REFRESH_TOKEN_USE: &str = "oss_refresh";

/// Domain-separation tag for the refresh-token signing key.
const REFRESH_KEY_TAG: &str = "ah-oss-session-refresh-v1";

/// Request body for `POST /api/v1/auth/api-key/session`. Every field is
/// optional: the credential is the `Authorization: ApiKey` header, and the body
/// only carries display / scoping hints.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ApiKeySessionRequest {
    /// Human-readable device name advertised at login (display metadata only).
    #[serde(default)]
    pub device_name: Option<String>,
    /// Requested scopes. Recorded in the audit line; the single-user owner
    /// session is not scope-narrowed, so they do not gate access here.
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// Request body for `POST /api/v1/auth/token`.
#[derive(Debug, Clone, Deserialize)]
pub struct TokenGrantRequest {
    pub grant_type: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

/// Success body shared by both routes. `snake_case` to match the OAuth token
/// response the CLI already decodes.
#[derive(Debug, Clone, Serialize)]
pub struct SessionTokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
    pub user_id: String,
}

/// Claims carried by a refresh JWT: only "this subject may be re-issued a
/// session", nothing more.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefreshClaims {
    sub: String,
    exp: usize,
    token_use: String,
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// The deployment signing key, or a 503 when none is configured.
fn signing_secret(state: &AppState) -> Result<String, Box<Response>> {
    state
        .config
        .jwt_secret
        .clone()
        .filter(|secret| !secret.is_empty())
        .ok_or_else(|| {
            Box::new(error(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_signing_unavailable",
                "this server has no session signing key configured (set a JWT secret); the API-key \
             session exchange is unavailable",
            ))
        })
}

/// Derive the refresh-token signing key from the deployment signing key.
///
/// A pure function of the signing key, so it survives restarts with no stored
/// state, and domain-separated so a refresh token never validates against the
/// base key the REST auth layer uses.
fn refresh_signing_secret(jwt_secret: &str) -> String {
    format!("{jwt_secret}\0{REFRESH_KEY_TAG}")
}

/// Mint an access + refresh pair for `subject`.
///
/// The access token is a [`Claims`] so the auth layer's `validate_jwt` accepts
/// it unchanged on `/executors/self-enroll` and every other Bearer-gated route.
/// When the server pins an issuer / audience, the token carries the first
/// configured value so it still validates.
fn mint_session(
    state: &AppState,
    jwt_secret: &str,
    subject: &str,
) -> Result<SessionTokenResponse, Box<Response>> {
    let now = chrono::Utc::now().timestamp();
    let mint_failed = |_: jsonwebtoken::errors::Error| {
        Box::new(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_mint_failed",
            "failed to sign the session tokens",
        ))
    };

    let access_claims = Claims {
        sub: subject.to_string(),
        exp: (now + ACCESS_TOKEN_TTL_SECS) as usize,
        iss: state.config.jwt_issuers.as_ref().and_then(|issuers| issuers.first().cloned()),
        aud: state.config.jwt_audiences.as_ref().and_then(|auds| auds.first().cloned()),
        org_id: None,
        project_id: None,
        roles: Vec::new(),
        active_team_id: None,
    };
    let access_token = encode(
        &Header::new(Algorithm::HS256),
        &access_claims,
        &EncodingKey::from_secret(jwt_secret.as_bytes()),
    )
    .map_err(mint_failed)?;

    let refresh_claims = RefreshClaims {
        sub: subject.to_string(),
        exp: (now + REFRESH_TOKEN_TTL_SECS) as usize,
        token_use: REFRESH_TOKEN_USE.to_string(),
    };
    let refresh_token = encode(
        &Header::new(Algorithm::HS256),
        &refresh_claims,
        &EncodingKey::from_secret(refresh_signing_secret(jwt_secret).as_bytes()),
    )
    .map_err(mint_failed)?;

    Ok(SessionTokenResponse {
        access_token,
        refresh_token,
        token_type: "Bearer",
        expires_in: ACCESS_TOKEN_TTL_SECS,
        user_id: subject.to_string(),
    })
}

/// `POST /api/v1/auth/api-key/session`
///
/// Exchange a valid `Authorization: ApiKey <key>` for an HS256 session. A
/// missing, unknown, or unconfigured key is 401; a server without a signing
/// key is 503.
pub async fn api_key_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<ApiKeySessionRequest>>,
) -> Response {
    let request = body.map(|Json(req)| req).unwrap_or_default();

    let Some(api_key) = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("ApiKey "))
        .map(str::trim)
        .filter(|key| !key.is_empty())
    else {
        return error(
            StatusCode::UNAUTHORIZED,
            "missing_api_key",
            "an `Authorization: ApiKey <key>` header is required to exchange a session",
        );
    };

    // The route is tenant-exempt, so the middleware did not validate the key:
    // check it here against the deployment's configured key material. Only the
    // key material matters; JWT settings are irrelevant to an inbound ApiKey.
    let auth = AuthConfig {
        api_key: state.config.api_key.clone(),
        api_keys: state.config.api_keys.clone(),
        jwt_secret: None,
        jwt_issuers: None,
        jwt_audiences: None,
    };
    let attributed_user = match auth.validate_api_key(api_key) {
        Ok(user) => user,
        Err(_) => {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_api_key",
                "the API key was not recognized",
            );
        }
    };

    let jwt_secret = match signing_secret(&state) {
        Ok(secret) => secret,
        Err(response) => return *response,
    };

    // The shared scalar key carries no attribution: the session belongs to the
    // deployment owner — the very principal single-user self-enrollment anchors
    // ownership to, so the two sides cannot disagree.
    let subject = attributed_user.unwrap_or_else(|| {
        crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID.to_string()
    });

    match mint_session(&state, &jwt_secret, &subject) {
        Ok(session) => {
            tracing::info!(
                target: "ah_audit",
                event = "api_key_session_minted",
                subject = %subject,
                device_name = request.device_name.as_deref().unwrap_or("<unset>"),
                scopes = ?request.scopes,
                "minted an OSS API-key session"
            );
            (StatusCode::OK, Json(session)).into_response()
        }
        Err(response) => *response,
    }
}

/// `POST /api/v1/auth/token`
///
/// The `grant_type=refresh_token` grant for OSS API-key sessions. Validates the
/// refresh token against the derived key and mints a fresh pair for the same
/// subject. Any other grant type is 400; an invalid or expired refresh token
/// is 401.
pub async fn token_grant(
    State(state): State<AppState>,
    Json(req): Json<TokenGrantRequest>,
) -> Response {
    if req.grant_type != "refresh_token" {
        return error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "this server implements only the refresh_token grant",
        );
    }
    let Some(refresh_token) =
        req.refresh_token.as_deref().map(str::trim).filter(|token| !token.is_empty())
    else {
        return error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "a refresh_token is required for the refresh_token grant",
        );
    };

    let jwt_secret = match signing_secret(&state) {
        Ok(secret) => secret,
        Err(response) => return *response,
    };

    let mut validation = Validation::new(Algorithm::HS256);
    validation.validate_exp = true;
    validation.leeway = 60;
    // A refresh token embeds no audience; jsonwebtoken validates `aud` by
    // default, so disable it explicitly (mirrors `AuthConfig::validate_jwt`).
    validation.validate_aud = false;
    validation.set_required_spec_claims(&["exp"]);
    let claims = match decode::<RefreshClaims>(
        refresh_token,
        &DecodingKey::from_secret(refresh_signing_secret(&jwt_secret).as_bytes()),
        &validation,
    ) {
        Ok(data) if data.claims.token_use == REFRESH_TOKEN_USE => data.claims,
        _ => {
            return error(
                StatusCode::UNAUTHORIZED,
                "invalid_grant",
                "the refresh token is invalid or expired",
            );
        }
    };

    match mint_session(&state, &jwt_secret, &claims.sub) {
        Ok(session) => (StatusCode::OK, Json(session)).into_response(),
        Err(response) => *response,
    }
}
