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
//!   never embedded in either token. A *named* per-client key
//!   ([`crate::auth::NamedApiKeys`], Self-Hosted-Fleet M3) yields an owner
//!   session that carries the key's name in the `ah_api_key` claim and a
//!   binding to the key's value in `ah_api_key_binding`; once that key is
//!   removed from the server or its value replaced, both the access token and
//!   the refresh grant refuse the session, so revoking one client's key
//!   revokes only that client.
//! * `POST /api/v1/auth/token` implements the `grant_type=refresh_token` grant
//!   for the sessions minted above, so a stored session can be renewed without
//!   presenting the API key again, and for the user logins of the
//!   device-authorization grant (`crate::handlers::hub_login`), whose refresh
//!   tokens rotate.
//!
//! Every token minted here names its kind in the `ah_scope` claim
//! (`specs/Hub-User-Login.md` § 4): a session exchanged for a named key (a
//! device key, Q6) is a **device** session, renewed as one, and authorizes
//! enrolment only (`crate::hub_login`); a session exchanged for the owner key
//! or a per-user key is a **user** session.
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

use crate::auth::{AuthConfig, Claims, DEVICE_SCOPE, KeyBoundClaims, USER_SCOPE};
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

/// Lifetime of every access token minted here, in seconds (HUL-AREQ4: one
/// hour).
pub(crate) const ACCESS_TOKEN_LIFETIME_SECS: i64 = ACCESS_TOKEN_TTL_SECS;

/// The access token's claims: the [`KeyBoundClaims`] the auth layer decodes,
/// plus the issue time and a per-grant unique id (RFC 7519 §4.1.6, §4.1.7)
/// that make every minted access token distinct, for the same reason as
/// [`RefreshClaims::jti`]. The auth layer ignores both claims.
#[derive(Debug, Clone, Serialize)]
struct MintedAccessClaims {
    #[serde(flatten)]
    claims: KeyBoundClaims,
    iat: usize,
    jti: String,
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
/// session", plus the claims that make each grant's token distinct.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RefreshClaims {
    sub: String,
    exp: usize,
    token_use: String,
    /// When the token was issued and a per-grant unique id (RFC 7519 §4.1.6
    /// `iat`, §4.1.7 `jti`). Without them a refresh token is a pure function
    /// of the subject and the current second, so two grants in one second
    /// returned byte-identical pairs and a renewal could not be told from no
    /// renewal (Self-Hosted-Fleet.md § "Session renewal": every grant returns
    /// a new pair). `default` keeps a token minted before these claims
    /// decodable until it expires.
    #[serde(default)]
    iat: usize,
    #[serde(default)]
    jti: String,
    /// Self-Hosted-Fleet M3: the named API key the session chain started
    /// from, and its binding to that key's value. A refresh is refused once
    /// the key is removed or its value replaced.
    #[serde(
        rename = "ah_api_key",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    api_key_name: Option<String>,
    #[serde(
        rename = "ah_api_key_binding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    api_key_binding: Option<String>,
    /// `ah_scope` ([`crate::auth::CREDENTIAL_SCOPE_CLAIM`]): a device session's
    /// refresh grant stays a device session's. Informational: the scope of
    /// the renewed pair follows from the named key the chain is bound to, so
    /// a token minted before this claim renews as the same kind.
    #[serde(rename = "ah_scope", default, skip_serializing_if = "Option::is_none")]
    scope: Option<String>,
}

/// The named API key a session is bound to (Self-Hosted-Fleet M3): its client
/// name and its binding to the key's value
/// ([`crate::auth::NamedApiKeys::session_binding`]). Never the key itself.
pub(crate) struct NamedKeySession {
    name: String,
    binding: String,
}

/// The JSON error body of the OSS session routes (`{"error", "message"}`).
pub(crate) fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

/// The deployment signing key, or a 503 when none is configured.
pub(crate) fn signing_secret(state: &AppState) -> Result<String, Box<Response>> {
    state
        .config
        .jwt_secret
        .clone()
        .filter(|secret| !secret.is_empty())
        .ok_or_else(|| {
            Box::new(error(
                StatusCode::SERVICE_UNAVAILABLE,
                "session_signing_unavailable",
                "this server has no session signing key configured (set AH_JWT_SECRET or start the \
             server with --server-token-key <PATH>); the API-key session exchange is unavailable",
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

fn mint_failed(_: jsonwebtoken::errors::Error) -> Box<Response> {
    Box::new(error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "session_mint_failed",
        "failed to sign the session tokens",
    ))
}

/// What an access token says beyond its subject: the named key a device
/// session is bound to, or the user login (and the device it was granted to)
/// a user session belongs to.
#[derive(Default)]
pub(crate) struct AccessTokenBinding<'a> {
    pub(crate) named_key: Option<&'a NamedKeySession>,
    pub(crate) login_id: Option<&'a str>,
    pub(crate) granted_device: Option<&'a str>,
}

/// Mint one access token for `subject`, valid for [`ACCESS_TOKEN_TTL_SECS`],
/// with grant id `grant_id`.
///
/// The token is a [`KeyBoundClaims`] so the auth layer's `validate_jwt`
/// accepts it unchanged on `/executors/self-enroll` and every other
/// Bearer-gated route. When the server pins an issuer / audience, the token
/// carries the first configured value so it still validates. Its `ah_scope`
/// is `device` exactly when it is bound to a named key.
pub(crate) fn mint_access_token(
    state: &AppState,
    jwt_secret: &str,
    subject: &str,
    binding: &AccessTokenBinding<'_>,
    grant_id: &str,
    now: i64,
) -> Result<String, Box<Response>> {
    let named_key = binding.named_key;
    let access_claims = MintedAccessClaims {
        claims: KeyBoundClaims {
            claims: Claims {
                sub: subject.to_string(),
                exp: (now + ACCESS_TOKEN_TTL_SECS) as usize,
                iss: state.config.jwt_issuers.as_ref().and_then(|issuers| issuers.first().cloned()),
                aud: state.config.jwt_audiences.as_ref().and_then(|auds| auds.first().cloned()),
                org_id: None,
                project_id: None,
                roles: Vec::new(),
                active_team_id: None,
            },
            api_key_name: named_key.map(|key| key.name.clone()),
            api_key_binding: named_key.map(|key| key.binding.clone()),
            scope: Some(
                if named_key.is_some() {
                    DEVICE_SCOPE
                } else {
                    USER_SCOPE
                }
                .to_string(),
            ),
            login_id: binding.login_id.map(str::to_string),
            granted_device: binding.granted_device.map(str::to_string),
        },
        iat: now as usize,
        jti: grant_id.to_string(),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &access_claims,
        &EncodingKey::from_secret(jwt_secret.as_bytes()),
    )
    .map_err(mint_failed)
}

/// Mint an access + refresh pair for `subject`: a device session when
/// `named_key` binds it to a named (device) key, else a user session.
pub(crate) fn mint_session(
    state: &AppState,
    jwt_secret: &str,
    subject: &str,
    named_key: Option<&NamedKeySession>,
) -> Result<SessionTokenResponse, Box<Response>> {
    let now = chrono::Utc::now().timestamp();

    // One id per grant, shared by its two tokens: they are minted together
    // and identify the same grant.
    let grant_id = uuid::Uuid::new_v4().to_string();
    let access_token = mint_access_token(
        state,
        jwt_secret,
        subject,
        &AccessTokenBinding {
            named_key,
            ..AccessTokenBinding::default()
        },
        &grant_id,
        now,
    )?;

    let refresh_claims = RefreshClaims {
        sub: subject.to_string(),
        exp: (now + REFRESH_TOKEN_TTL_SECS) as usize,
        token_use: REFRESH_TOKEN_USE.to_string(),
        iat: now as usize,
        jti: grant_id,
        api_key_name: named_key.map(|key| key.name.clone()),
        api_key_binding: named_key.map(|key| key.binding.clone()),
        scope: Some(
            if named_key.is_some() {
                DEVICE_SCOPE
            } else {
                USER_SCOPE
            }
            .to_string(),
        ),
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
        jwt_secret: None,
        jwt_issuers: None,
        jwt_audiences: None,
        ..AuthConfig::from_server_config(&state.config)
    };
    let identity = match auth.authenticate_api_key(api_key) {
        Ok(identity) => identity,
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
    let subject = identity.user_id.unwrap_or_else(|| {
        crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID.to_string()
    });

    // A named key binds its client name and its current value into the
    // session (Self-Hosted-Fleet M3), so removing that key from the server, or
    // replacing its value, revokes the session too.
    let key_name = identity.key_name;
    let named_key = match key_name.as_deref() {
        None => None,
        Some(name) => {
            let binding = auth
                .named_api_keys
                .as_ref()
                .and_then(|keys| keys.session_binding(name, jwt_secret.as_bytes()));
            let Some(binding) = binding else {
                // The key matched a moment ago, so this cannot happen; refuse
                // rather than mint an unbound session.
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "session_mint_failed",
                    "failed to bind the session to its API key",
                );
            };
            Some(NamedKeySession {
                name: name.to_string(),
                binding,
            })
        }
    };
    match mint_session(&state, &jwt_secret, &subject, named_key.as_ref()) {
        Ok(session) => {
            tracing::info!(
                target: "ah_audit",
                event = "api_key_session_minted",
                subject = %subject,
                api_key_name = key_name.as_deref().unwrap_or("<shared>"),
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

    // A user login's refresh token (HUL-AREQ4) is not a JWT: it rotates, and
    // its login can be revoked, so it is renewed against the login store.
    if refresh_token.starts_with(crate::hub_login::USER_LOGIN_REFRESH_PREFIX) {
        return crate::handlers::hub_login::refresh_user_login(&state, &jwt_secret, refresh_token)
            .await;
    }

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

    // Self-Hosted-Fleet M3: a session chain started from a named API key ends
    // when that key is removed or its value replaced — otherwise a revoked
    // client could keep refreshing for the refresh token's whole lifetime.
    let named_key = match claims.api_key_name {
        None => None,
        Some(name) => {
            let binding = claims.api_key_binding.unwrap_or_default();
            if !AuthConfig::from_server_config(&state.config).named_key_session_is_current(
                &name,
                Some(&binding),
                &jwt_secret,
            ) {
                return error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_grant",
                    "the API key this session was issued for has been revoked",
                );
            }
            Some(NamedKeySession { name, binding })
        }
    };

    match mint_session(&state, &jwt_secret, &claims.sub, named_key.as_ref()) {
        Ok(session) => (StatusCode::OK, Json(session)).into_response(),
        Err(response) => *response,
    }
}
