// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Authentication and authorization
//!
//! This module implements JWT and API key authentication for the REST API server.
//!
//! # Security Model
//!
//! ## JWT Validation
//!
//! JWT tokens are validated with strict security settings:
//!
//! - **Algorithm restriction**: Only HS256 is accepted. Tokens with `alg: none` or
//!   other algorithms are rejected to prevent algorithm confusion attacks.
//!   See: <https://auth0.com/blog/critical-vulnerabilities-in-json-web-token-libraries/>
//!
//! - **Expiry validation**: Tokens must have a valid `exp` claim that has not passed.
//!   A 60-second leeway is allowed for clock skew.
//!
//! - **Issuer validation**: When configured, tokens must have an `iss` claim matching
//!   one of the expected issuers.
//!
//! - **Audience validation**: When configured, tokens must have an `aud` claim matching
//!   one of the expected audiences.
//!
//! - **Required claims**: The `exp` claim is always required. When issuer or audience
//!   validation is enabled, those claims are also required.
//!
//! ## API Key Authentication
//!
//! API keys are validated using constant-time comparison to prevent timing attacks.

use crate::error::ServerError;
use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub mod bind_policy;
pub mod listener_auth;
pub mod named_api_keys;

pub use named_api_keys::{NamedApiKeyError, NamedApiKeys};

/// JWT claim carrying the *name* of the named API key a session was exchanged
/// for (never the key). A token naming a key that is no longer configured is
/// refused, so removing a client's key also revokes its sessions.
pub const API_KEY_NAME_CLAIM: &str = "ah_api_key";

/// JWT claim binding a session to the *value* of the named API key it was
/// exchanged for ([`NamedApiKeys::session_binding`]; never the key itself).
/// Replacing a client's key in place (same name, new value) changes the
/// binding, which revokes the sessions the previous value was exchanged for.
pub const API_KEY_BINDING_CLAIM: &str = "ah_api_key_binding";

/// JWT claim naming the Manager session a token was minted for (FM23). Only the
/// server sets it, when it mints the credential of a Manager session
/// ([`crate::manager_consent::mint_manager_jwt`]); it is inside the signed
/// token, so a client cannot add it. A request whose validated token carries it
/// is a Manager's, and the server enforces the target session's consent on it
/// ([`crate::manager_consent`]). Every other reader ignores it.
pub const MANAGER_SESSION_CLAIM: &str = "ah_manager_session";

/// Authentication configuration
///
/// Supports both API key and JWT authentication. JWT validation can be
/// configured with strict security settings including issuer and audience
/// validation.
#[derive(Clone, Default)]
pub struct AuthConfig {
    /// API key for simple authentication (ApiKey header)
    pub api_key: Option<String>,
    /// Per-user API keys for OSS-edition user attribution (Remote-Mode M2).
    ///
    /// Maps an api-key (the secret credential material presented in the
    /// `Authorization: ApiKey <key>` header) to the `user_id` the request is
    /// attributed to. A request whose key matches an entry here is BOTH
    /// authenticated AND attributed to the mapped user, letting a single-server
    /// OSS deployment record `tasks.created_by_user_id` /
    /// `user_questions.responder_user_id` without a full multi-tenant identity
    /// provider. See `specs/Remote-Mode.md` §3.1.
    ///
    /// SECURITY: the MAP KEYS are secret credential material — never log them.
    /// A key that matches no entry (and no scalar [`Self::api_key`]) is rejected,
    /// never silently attributed.
    pub api_keys: Option<HashMap<String, String>>,
    /// Named per-client API keys (Self-Hosted-Fleet M3). Each authenticates as
    /// the deployment owner, like [`Self::api_key`], but under a client name
    /// that the session exchange binds into the sessions it mints, so
    /// removing the key revokes that client only. `Some(empty)` still requires
    /// authentication.
    pub named_api_keys: Option<NamedApiKeys>,
    /// The owner's bootstrap-redeemed API key (One-Click-Cloud-Launchers.md):
    /// stored as a SHA-256 verifier, and honoured the moment a redemption
    /// mints it, with no restart. `Some` also means API-key authentication is
    /// configured, so a hub that has not been claimed yet still refuses
    /// everything but the redemption.
    pub bootstrap_state: Option<std::sync::Arc<crate::bootstrap_token::BootstrapState>>,
    /// JWT secret for token validation (Bearer header)
    pub jwt_secret: Option<String>,
    /// Expected JWT issuer(s). If set, tokens must have a matching `iss` claim.
    /// Multiple issuers can be specified for key rotation scenarios.
    pub jwt_issuers: Option<Vec<String>>,
    /// Expected JWT audience(s). If set, tokens must have a matching `aud` claim.
    /// Multiple audiences can be specified for multi-service environments.
    pub jwt_audiences: Option<Vec<String>>,
}

// Manual `Debug` impl: the `api_key` (a full ApiKey capability) and
// `jwt_secret` (the HS256 signing key for the entire deployment) are both
// capability-bearing and MUST NOT appear in `{:?}` output. The derived
// `Debug` would print them as `Some("sk-live-…")` / `Some("hs256-…")`,
// leaking them into any log line, error rendering, or transcript that
// formats an `AuthConfig`. Redact both while keeping the diagnostic
// present/absent shape so a "no auth configured" misdeployment can still
// be diagnosed at a glance.
impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            // The api_keys MAP KEYS are secret api-keys. Render only the entry
            // count so a misconfiguration ("no per-user keys loaded") stays
            // diagnosable without ever emitting the secret key material.
            .field(
                "api_keys",
                &self.api_keys.as_ref().map(|keys| format!("[{} REDACTED keys]", keys.len())),
            )
            // Names only; `NamedApiKeys`' own Debug never renders key material.
            .field("named_api_keys", &self.named_api_keys)
            // Paths only; the verifier it holds is a hash.
            .field("bootstrap_state", &self.bootstrap_state)
            .field(
                "jwt_secret",
                &self.jwt_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("jwt_issuers", &self.jwt_issuers)
            .field("jwt_audiences", &self.jwt_audiences)
            .finish()
    }
}

impl AuthConfig {
    /// Create auth config from API key
    pub fn with_api_key(api_key: String) -> Self {
        Self {
            api_key: Some(api_key),
            api_keys: None,
            named_api_keys: None,
            bootstrap_state: None,
            jwt_secret: None,
            jwt_issuers: None,
            jwt_audiences: None,
        }
    }

    /// Create auth config from a per-user api-key → user_id map (OSS attribution).
    ///
    /// Remote-Mode M2: a key present in this map authenticates the request AND
    /// resolves the attributed `user_id`. Used by tests and by deployments that
    /// only configure per-user keys (no shared scalar api_key).
    pub fn with_api_keys(api_keys: HashMap<String, String>) -> Self {
        Self {
            api_key: None,
            api_keys: Some(api_keys),
            named_api_keys: None,
            bootstrap_state: None,
            jwt_secret: None,
            jwt_issuers: None,
            jwt_audiences: None,
        }
    }

    /// Create auth config from JWT secret
    pub fn with_jwt_secret(secret: String) -> Self {
        Self {
            api_key: None,
            api_keys: None,
            named_api_keys: None,
            bootstrap_state: None,
            jwt_secret: Some(secret),
            jwt_issuers: None,
            jwt_audiences: None,
        }
    }

    /// The authentication a [`crate::config::ServerConfig`] describes. Every
    /// place that authenticates inbound requests builds its config here, so a
    /// newly added credential kind cannot be honored on one route and ignored
    /// on another.
    pub fn from_server_config(config: &crate::config::ServerConfig) -> Self {
        Self {
            api_key: config.api_key.clone(),
            api_keys: config.api_keys.clone(),
            named_api_keys: config.named_api_keys.clone(),
            bootstrap_state: config.bootstrap_state.clone(),
            jwt_secret: config.jwt_secret.clone(),
            jwt_issuers: config.jwt_issuers.clone(),
            jwt_audiences: config.jwt_audiences.clone(),
        }
    }

    /// Add named per-client API keys (Self-Hosted-Fleet M3).
    pub fn with_named_api_keys(mut self, keys: NamedApiKeys) -> Self {
        self.named_api_keys = Some(keys);
        self
    }

    /// Add expected JWT issuer(s) for validation.
    ///
    /// When set, tokens must have an `iss` claim matching one of the provided issuers.
    /// This is a security best practice to prevent tokens from other services being accepted.
    pub fn with_issuers(mut self, issuers: Vec<String>) -> Self {
        self.jwt_issuers = Some(issuers);
        self
    }

    /// Add expected JWT audience(s) for validation.
    ///
    /// When set, tokens must have an `aud` claim matching one of the provided audiences.
    /// This ensures tokens are intended for this service.
    pub fn with_audiences(mut self, audiences: Vec<String>) -> Self {
        self.jwt_audiences = Some(audiences);
        self
    }

    /// Check if authentication is required.
    ///
    /// An explicitly configured empty key map still requires authentication:
    /// revoking the last per-user key must not enable anonymous owner access.
    pub fn requires_auth(&self) -> bool {
        self.api_key_auth_configured() || self.jwt_secret.is_some()
    }

    /// Whether API-key authentication is configured, including an empty
    /// per-user allowlist that currently authorizes no keys.
    fn api_key_auth_configured(&self) -> bool {
        self.api_key.is_some()
            || self.api_keys.is_some()
            || self.named_api_keys.is_some()
            || self.bootstrap_state.is_some()
    }

    /// Emit a single startup log line summarising how the server will
    /// authenticate inbound requests. Used by `ah server start` so
    /// operators can immediately spot a deployment that silently
    /// accepts unauthenticated traffic.
    ///
    /// Logs at WARN when `requires_auth()` is false (the "anyone can
    /// reach this endpoint" mode), at INFO otherwise. This is purely
    /// diagnostic; the middleware behaviour is unchanged.
    ///
    /// Cross-reference: SC20 audit doc §2.1 flags this surface as the
    /// place where `--allow-unauthenticated`-style deployments need a
    /// loud advertisement.
    pub fn log_startup_summary(&self) {
        if self.requires_auth() {
            let mut modes = Vec::new();
            if self.api_key_auth_configured() {
                modes.push("api-key");
            }
            if self.jwt_secret.is_some() {
                modes.push("jwt-hs256");
            }
            tracing::info!(
                component = "ah-rest-server",
                modes = ?modes,
                issuers = ?self.jwt_issuers,
                audiences = ?self.jwt_audiences,
                "authentication enabled"
            );
        } else {
            tracing::warn!(
                component = "ah-rest-server",
                "authentication NOT configured: REST endpoints accept unauthenticated requests. \
                 Set --api-key or --jwt-secret to require authentication. \
                 See specs/Credentials-Integration-Audit.md §2.1."
            );
        }
    }

    /// Validate API key authentication using constant-time comparison, yielding
    /// the attributed `user_id` when the key maps to one.
    ///
    /// Remote-Mode M2: returns
    /// - `Ok(Some(user_id))` when `provided_key` matches an entry in the per-user
    ///   [`Self::api_keys`] map (the request is attributed to that user);
    /// - `Ok(None)` when it matches the shared scalar [`Self::api_key`] (valid,
    ///   but carries no user attribution);
    /// - `Err(..)` when it matches neither, OR when no api-key credential is
    ///   configured at all.
    ///
    /// # Security
    ///
    /// Uses constant-time comparison to prevent timing attacks that could be used
    /// to guess a key character by character. Every candidate key is compared
    /// (no early return on the first match) so the presence/position of a match
    /// does not leak through timing. An invalid or absent key is ALWAYS rejected;
    /// it is never silently attributed to a user. The secret key material is
    /// never logged.
    pub fn validate_api_key(&self, provided_key: &str) -> Result<Option<String>, ServerError> {
        self.authenticate_api_key(provided_key).map(|identity| identity.user_id)
    }

    /// [`Self::validate_api_key`], additionally reporting the client name when
    /// the key is one of the [`Self::named_api_keys`]. The session exchange
    /// binds that name into the sessions it mints.
    pub fn authenticate_api_key(&self, provided_key: &str) -> Result<ApiKeyIdentity, ServerError> {
        // `matched` distinguishes "no match" (None) from "matched". We
        // deliberately compare against every configured key rather than
        // returning early, so a caller cannot distinguish which key matched
        // (or how far a near-miss got) from response timing.
        let mut matched: Option<ApiKeyIdentity> = None;

        if let Some(expected_key) = &self.api_key {
            if constant_time_compare(expected_key.as_bytes(), provided_key.as_bytes()) {
                matched = Some(ApiKeyIdentity::default());
            }
        }

        if let Some(keys) = &self.named_api_keys {
            if let Some(name) = keys.match_key(provided_key) {
                matched = Some(ApiKeyIdentity {
                    user_id: None,
                    key_name: Some(name.to_string()),
                });
            }
        }

        if let Some(keys) = &self.api_keys {
            for (key, user_id) in keys {
                if constant_time_compare(key.as_bytes(), provided_key.as_bytes()) {
                    matched = Some(ApiKeyIdentity {
                        user_id: Some(user_id.clone()),
                        key_name: None,
                    });
                }
            }
        }

        // The bootstrap-redeemed owner key authenticates as the deployment
        // owner, exactly like the shared scalar key. Checked unconditionally
        // for the same no-early-exit reason as the loops above.
        if let Some(state) = &self.bootstrap_state {
            if state.verify_owner_key(provided_key) {
                matched = Some(ApiKeyIdentity::default());
            }
        }

        match matched {
            Some(identity) => Ok(identity),
            None if self.api_key_auth_configured() => {
                Err(ServerError::Auth("Invalid API key".to_string()))
            }
            None => Err(ServerError::Auth(
                "API key authentication not configured".to_string(),
            )),
        }
    }

    /// Validate JWT token with strict security settings.
    ///
    /// # Security
    ///
    /// This method enforces strict JWT validation:
    ///
    /// - **Algorithm**: Only HS256 is accepted. Tokens with `alg: none` are rejected
    ///   to prevent algorithm confusion attacks (CVE-2015-2951).
    ///
    /// - **Expiry**: The `exp` claim is required and must not have passed.
    ///   A 60-second leeway is allowed for clock skew.
    ///
    /// - **Issuer**: If configured, the `iss` claim must match one of the expected issuers.
    ///
    /// - **Audience**: If configured, the `aud` claim must match one of the expected audiences.
    ///
    /// # Errors
    ///
    /// Returns detailed error messages to help diagnose authentication failures:
    /// - Expired tokens get "JWT token has expired"
    /// - Algorithm mismatch gets "JWT token uses invalid algorithm"
    /// - Invalid signature gets "Invalid JWT signature"
    /// - Missing required claims get specific messages
    pub fn validate_jwt(&self, token: &str) -> Result<Claims, ServerError> {
        self.validate_key_bound_jwt(token).map(|claims| claims.claims)
    }

    /// [`Self::validate_jwt`], keeping the [`API_KEY_NAME_CLAIM`] of a session
    /// exchanged for a named API key: the client the session belongs to
    /// (milestone AL16 binds a device to it).
    pub fn validate_key_bound_jwt(&self, token: &str) -> Result<KeyBoundClaims, ServerError> {
        if let Some(secret) = &self.jwt_secret {
            let decoding_key = DecodingKey::from_secret(secret.as_ref());

            // Build validation with strict security settings
            let mut validation = Validation::new(Algorithm::HS256);

            // Require expiry claim and validate it (default behavior, but be explicit)
            validation.validate_exp = true;
            validation.leeway = 60; // 60 seconds for clock skew

            // Set required claims - exp is always required
            let mut required_claims = vec!["exp".to_string()];

            // Configure issuer validation if specified
            if let Some(issuers) = &self.jwt_issuers {
                validation.set_issuer(issuers);
                required_claims.push("iss".to_string());
            }

            // Configure audience validation if specified
            if let Some(audiences) = &self.jwt_audiences {
                validation.set_audience(audiences);
                required_claims.push("aud".to_string());
            } else {
                // If no audience is configured, we must explicitly disable audience validation
                // because jsonwebtoken validates_aud by default but with an empty set
                validation.validate_aud = false;
            }

            validation.set_required_spec_claims(&required_claims);

            // Decode and validate the token
            let token_data = decode::<KeyBoundClaims>(token, &decoding_key, &validation)
                .map_err(map_jwt_error)?;

            // Self-Hosted-Fleet M3: a session exchanged for a named API key is
            // only as alive as that key. Removing the key from the server's
            // configuration, or replacing its value, revokes the sessions
            // bound to it.
            if let Some(name) = token_data.claims.api_key_name.as_deref() {
                let binding = token_data.claims.api_key_binding.as_deref();
                if !self.named_key_session_is_current(name, binding, secret) {
                    return Err(ServerError::Auth(
                        "the API key this session was issued for has been revoked".to_string(),
                    ));
                }
            }

            Ok(token_data.claims)
        } else {
            Err(ServerError::Auth(
                "JWT authentication not configured".to_string(),
            ))
        }
    }

    /// The Manager session a request's Bearer credential names
    /// ([`MANAGER_SESSION_CLAIM`]), read from a token that validated: `None`
    /// for every other credential, for a token without the claim, and for one
    /// that does not validate (the claim of a forged or unsigned token is
    /// never read). The token is the one the validators read
    /// ([`bearer_token`]).
    pub fn manager_session_claim(&self, authorization: Option<&str>) -> Option<String> {
        let token = bearer_token(authorization?)?;
        self.validate_key_bound_jwt(token).ok()?.manager_session
    }

    /// Whether a session exchanged for the named API key `name`, carrying
    /// `binding` ([`API_KEY_BINDING_CLAIM`]), is still bound to the key
    /// configured under that name. `session_secret` is the secret the session
    /// is signed with, which also keys the binding
    /// ([`NamedApiKeys::session_binding`]). False once the key is removed or
    /// its value replaced.
    pub fn named_key_session_is_current(
        &self,
        name: &str,
        binding: Option<&str>,
        session_secret: &str,
    ) -> bool {
        self.named_api_keys.as_ref().is_some_and(|keys| {
            keys.session_binding_is_current(name, binding, session_secret.as_bytes())
        })
    }

    /// The client a request's REST credential belongs to (milestone AL16):
    /// the name of the named per-client API key it presents
    /// (`ApiKey <key>`), or that the session it presents (`Bearer <jwt>`) was
    /// exchanged for. `Ok(None)` for a valid credential that names no client:
    /// the shared key, a per-user key, a session minted otherwise. An invalid
    /// credential is an error. The credential is never logged.
    pub fn client_name_of(&self, authorization: &str) -> Result<Option<String>, ServerError> {
        if is_bearer_scheme(authorization) {
            let token = bearer_token(authorization).unwrap_or_default();
            return Ok(self.validate_key_bound_jwt(token)?.api_key_name);
        }
        if authorization.starts_with("ApiKey ") {
            let key = scheme_credential(authorization, "ApiKey")
                .ok_or_else(|| ServerError::Auth("Invalid API key".to_string()))?;
            return Ok(self.authenticate_api_key(key)?.key_name);
        }
        Err(ServerError::Auth(
            "unsupported Authorization scheme".to_string(),
        ))
    }

    /// Extract authentication headers for HTTP requests
    pub fn headers(&self) -> Result<HeaderMap, ServerError> {
        let mut headers = HeaderMap::new();

        if let Some(api_key) = &self.api_key {
            headers.insert(
                "Authorization",
                format!("ApiKey {}", api_key).parse().unwrap(),
            );
        }

        Ok(headers)
    }
}

/// JWT claims
///
/// Standard JWT claims plus Agent Harbor specific claims for multi-tenancy.
///
/// # Standard Claims
/// - `sub`: Subject (user ID)
/// - `exp`: Expiration time (Unix timestamp)
/// - `iss`: Issuer (optional, validated if AuthConfig.jwt_issuers is set)
/// - `aud`: Audience (optional, validated if AuthConfig.jwt_audiences is set)
///
/// # Custom Claims
/// - `org_id`: Tenant identifier for multi-tenant isolation
/// - `project_id`: Optional project scope within the tenant
/// - `roles`: User roles for authorization
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    /// Subject (user ID)
    pub sub: String,
    /// Expiration time (Unix timestamp)
    pub exp: usize,
    /// Issuer of the token (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iss: Option<String>,
    /// Audience (intended recipient) of the token (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    /// Tenant identifier for multi-tenant isolation
    pub org_id: Option<String>,
    /// Optional project scope within the tenant
    pub project_id: Option<String>,
    /// User roles for authorization
    #[serde(default)]
    pub roles: Vec<String>,
    /// Optional active-team selection within the org (Org-Team OT2).
    ///
    /// SECURITY: this is a *hint*, never authority. A team is an intra-org
    /// access refinement, and even though this claim is carried inside a signed
    /// JWT it MUST be re-verified against a live `team_members` membership (in
    /// the resolved org) before it is trusted — see
    /// [`ah_local_db::resolve_active_team`]. A forged, stale, or cross-org value
    /// is dropped and resolution falls back to the user's first active team, or
    /// org-level. `#[serde(default)]` keeps older tokens (no team claim)
    /// deserializing cleanly.
    #[serde(default)]
    pub active_team_id: Option<String>,
}

/// [`Claims`] plus the optional [`API_KEY_NAME_CLAIM`]. Kept separate from
/// `Claims` so the many places that construct `Claims` are unaffected; the
/// session exchange encodes this shape and [`AuthConfig::validate_jwt`]
/// decodes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyBoundClaims {
    #[serde(flatten)]
    pub claims: Claims,
    /// Name of the named API key the session was exchanged for.
    #[serde(
        rename = "ah_api_key",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub api_key_name: Option<String>,
    /// Binding to the value of that key ([`API_KEY_BINDING_CLAIM`]).
    #[serde(
        rename = "ah_api_key_binding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub api_key_binding: Option<String>,
    /// The Manager session the token was minted for ([`MANAGER_SESSION_CLAIM`]).
    #[serde(
        rename = "ah_manager_session",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub manager_session: Option<String>,
}

/// Who an accepted API key authenticates (see
/// [`AuthConfig::authenticate_api_key`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApiKeyIdentity {
    /// The user a per-user `[auth.api_keys]` key attributes requests to.
    /// `None` for the shared key and for named keys: the deployment owner.
    pub user_id: Option<String>,
    /// The client name, for a named key.
    pub key_name: Option<String>,
}

/// The credential of an authorization header of the scheme `scheme`: the
/// header is the scheme word (in any case), exactly one space and the
/// credential, which is not empty and holds no whitespace. Anything else is
/// `None`: a repeated scheme word, two spaces, a space before or after the
/// credential, a tab. Every reader of a `Bearer`, `ApiKey` or `AhSdkToken`
/// credential takes it from here and refuses a header of its scheme that is
/// not of this form.
pub fn scheme_credential<'a>(authorization: &'a str, scheme: &str) -> Option<&'a str> {
    let (word, credential) = authorization.split_once(' ')?;
    if !word.eq_ignore_ascii_case(scheme)
        || credential.is_empty()
        || credential.contains(char::is_whitespace)
    {
        return None;
    }
    Some(credential)
}

/// The credential of a `Bearer` authorization header: the header is the
/// scheme word `Bearer` (in any case), one space and the credential, which
/// holds no whitespace ([`scheme_credential`]). Anything else is `None`, and a
/// header of the `Bearer` scheme ([`is_bearer_scheme`]) that is not of this
/// form is refused. The
/// validators, [`AuthConfig::manager_session_claim`] and the chat-history
/// import's attribution take the credential from here, so a request is
/// validated and attributed from one token.
pub fn bearer_token(authorization: &str) -> Option<&str> {
    scheme_credential(authorization, "Bearer")
}

/// Whether an authorization header is of the `Bearer` scheme: its first
/// word, before a space, is `Bearer` in any case. Its credential is
/// [`bearer_token`].
pub fn is_bearer_scheme(authorization: &str) -> bool {
    authorization
        .split_once(' ')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
}

/// Authentication middleware
pub async fn auth_middleware(
    auth_config: AuthConfig,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    // Skip authentication for health checks and OpenAPI docs
    let path = req.uri().path();
    if path == "/healthz"
        || path == "/readyz"
        || path == "/version"
        || path.starts_with("/docs/")
        || path == "/openapi.json"
        || path == "/api/v1/openapi.json"
    {
        return Ok(next.run(req).await);
    }

    // Extract authorization header
    let auth_header = req.headers().get(header::AUTHORIZATION).and_then(|h| h.to_str().ok());

    let auth_result = match auth_header {
        Some(auth) if auth.starts_with("ApiKey ") => match scheme_credential(auth, "ApiKey") {
            Some(api_key) => auth_config.validate_api_key(api_key).map(|_| ()),
            None => Err(ServerError::Auth("Invalid API key".to_string())),
        },
        Some(auth) if is_bearer_scheme(auth) => {
            let token = bearer_token(auth).unwrap_or_default();
            auth_config.validate_jwt(token).map(|_| ())
        }
        _ => {
            if auth_config.requires_auth() {
                Err(ServerError::Auth(
                    "Missing or invalid authorization header".to_string(),
                ))
            } else {
                Ok(())
            }
        }
    };

    match auth_result {
        Ok(_) => Ok(next.run(req).await),
        Err(err) => {
            let response = err.into_response();
            Ok(response)
        }
    }
}

// =============================================================================
// Helper Functions
// =============================================================================

/// Map jsonwebtoken errors to user-friendly ServerError messages.
///
/// Provides detailed error messages to help diagnose authentication failures
/// while avoiding information disclosure of sensitive internal details.
fn map_jwt_error(error: jsonwebtoken::errors::Error) -> ServerError {
    use jsonwebtoken::errors::ErrorKind;

    match error.kind() {
        ErrorKind::ExpiredSignature => ServerError::Auth("JWT token has expired".to_string()),
        ErrorKind::InvalidAlgorithm => {
            // This handles alg=none and other algorithm mismatches
            ServerError::Auth("JWT token uses invalid algorithm (only HS256 accepted)".to_string())
        }
        ErrorKind::InvalidSignature => ServerError::Auth("Invalid JWT signature".to_string()),
        ErrorKind::InvalidIssuer => {
            ServerError::Auth("JWT token issuer is not trusted".to_string())
        }
        ErrorKind::InvalidAudience => {
            ServerError::Auth("JWT token audience is not valid for this service".to_string())
        }
        ErrorKind::MissingRequiredClaim(claim) => {
            ServerError::Auth(format!("JWT token is missing required claim: {}", claim))
        }
        ErrorKind::InvalidToken => ServerError::Auth("JWT token is malformed".to_string()),
        // Don't expose internal error details for other error types
        _ => ServerError::Auth("Invalid JWT token".to_string()),
    }
}

/// Constant-time comparison of two byte slices.
///
/// This function compares two byte slices in constant time to prevent
/// timing attacks. Standard equality comparisons can leak information
/// about how many bytes match through timing differences.
///
/// # Security
///
/// This implementation:
/// - Always compares all bytes regardless of where differences occur
/// - Uses XOR to accumulate differences without branching
/// - Returns false if lengths differ (but compares all bytes of the shorter)
///
/// # References
/// - <https://en.wikipedia.org/wiki/Timing_attack>
/// - <https://codahale.com/a-lesson-in-timing-attacks/>
pub(crate) fn constant_time_compare(a: &[u8], b: &[u8]) -> bool {
    // If lengths differ, we still need to compare something to avoid
    // timing leaks from the length check. We'll compare using the
    // shorter length but always return false.
    let len_matches = a.len() == b.len();
    let len = a.len().min(b.len());

    // XOR all bytes together - any difference will set bits in result
    let mut result: u8 = 0;
    for i in 0..len {
        result |= a[i] ^ b[i];
    }

    // Both lengths must match AND all bytes must be equal (result == 0)
    len_matches && result == 0
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};

    // Standard test secret for JWT tests
    const TEST_SECRET: &str = "test-secret-key-for-jwt-validation";

    /// Helper to create a valid JWT token for testing
    fn create_test_token(claims: &Claims, secret: &str) -> String {
        let header = Header::new(Algorithm::HS256);
        let key = EncodingKey::from_secret(secret.as_bytes());
        encode(&header, claims, &key).expect("Failed to encode JWT")
    }

    /// Helper to create claims with valid expiry
    fn valid_claims() -> Claims {
        Claims {
            sub: "user-123".to_string(),
            exp: (chrono::Utc::now().timestamp() + 3600) as usize, // 1 hour from now
            iss: None,
            aud: None,
            org_id: Some("123e4567-e89b-12d3-a456-426614174000".to_string()),
            project_id: None,
            roles: vec![],
            active_team_id: None,
        }
    }

    // =========================================================================
    // Test: test_jwt_alg_none_rejected
    // Verifies that JWTs with alg=none are rejected (CVE-2015-2951 prevention)
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_alg_none_rejected() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());

        // Create a token with alg=none by manually constructing the JWT
        // Format: base64(header).base64(payload).signature
        let header = r#"{"alg":"none","typ":"JWT"}"#;
        let claims = valid_claims();
        let payload = serde_json::to_string(&claims).unwrap();

        // Base64 encode header and payload
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let header_b64 = URL_SAFE_NO_PAD.encode(header.as_bytes());
        let payload_b64 = URL_SAFE_NO_PAD.encode(payload.as_bytes());

        // alg=none tokens have empty signature
        let token = format!("{}.{}.", header_b64, payload_b64);

        let result = config.validate_jwt(&token);
        assert!(result.is_err(), "alg=none token should be rejected");

        let err = result.unwrap_err();
        let err_msg = format!("{}", err);
        assert!(
            err_msg.contains("invalid algorithm") || err_msg.contains("Invalid JWT"),
            "Error should mention algorithm issue: {}",
            err_msg
        );
    }

    // =========================================================================
    // Test: test_jwt_expired_rejected
    // Verifies that expired JWTs are rejected even with valid signature
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_expired_rejected() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());

        // Create a token that expired 2 hours ago (beyond the 60s leeway)
        let mut claims = valid_claims();
        claims.exp = (chrono::Utc::now().timestamp() - 7200) as usize;

        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(result.is_err(), "Expired token should be rejected");

        let err = result.unwrap_err();
        let err_msg = format!("{}", err);
        assert!(
            err_msg.contains("expired"),
            "Error should mention expiration: {}",
            err_msg
        );
    }

    // =========================================================================
    // Test: test_jwt_wrong_issuer_rejected
    // Verifies that JWTs from unexpected issuers are rejected
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_wrong_issuer_rejected() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_issuers(vec!["trusted-issuer".to_string()]);

        // Create a token with wrong issuer
        let mut claims = valid_claims();
        claims.iss = Some("evil-issuer".to_string());

        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(
            result.is_err(),
            "Token from wrong issuer should be rejected"
        );

        let err = result.unwrap_err();
        let err_msg = format!("{}", err);
        assert!(
            err_msg.contains("issuer") || err_msg.contains("trusted"),
            "Error should mention issuer issue: {}",
            err_msg
        );
    }

    // =========================================================================
    // Additional JWT Security Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_valid_token_accepted() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());
        let claims = valid_claims();
        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(result.is_ok(), "Valid token should be accepted");

        let decoded = result.unwrap();
        assert_eq!(decoded.sub, "user-123");
        assert_eq!(
            decoded.org_id,
            Some("123e4567-e89b-12d3-a456-426614174000".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_wrong_secret_rejected() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());
        let claims = valid_claims();
        let token = create_test_token(&claims, "wrong-secret");

        let result = config.validate_jwt(&token);
        assert!(
            result.is_err(),
            "Token with wrong signature should be rejected"
        );

        let err = result.unwrap_err();
        let err_msg = format!("{}", err);
        assert!(
            err_msg.contains("signature") || err_msg.contains("Invalid JWT"),
            "Error should mention signature: {}",
            err_msg
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_correct_issuer_accepted() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_issuers(vec!["trusted-issuer".to_string()]);

        let mut claims = valid_claims();
        claims.iss = Some("trusted-issuer".to_string());

        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(
            result.is_ok(),
            "Token from trusted issuer should be accepted"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_missing_issuer_when_required() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_issuers(vec!["trusted-issuer".to_string()]);

        // Token without issuer claim
        let claims = valid_claims();
        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(
            result.is_err(),
            "Token without required issuer should be rejected"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_audience_validation() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_audiences(vec!["agent-harbor".to_string()]);

        // Token with correct audience
        let mut claims = valid_claims();
        claims.aud = Some("agent-harbor".to_string());
        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(
            result.is_ok(),
            "Token with correct audience should be accepted"
        );

        // Token with wrong audience
        claims.aud = Some("other-service".to_string());
        let token = create_test_token(&claims, TEST_SECRET);

        let result = config.validate_jwt(&token);
        assert!(
            result.is_err(),
            "Token with wrong audience should be rejected"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_jwt_malformed_token_rejected() {
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());

        // Various malformed tokens
        let malformed_tokens = vec![
            "not-a-jwt",
            "only.two.parts.missing",
            "",
            "...",
            "header.payload", // missing signature
        ];

        for token in malformed_tokens {
            let result = config.validate_jwt(token);
            assert!(
                result.is_err(),
                "Malformed token '{}' should be rejected",
                token
            );
        }
    }

    // =========================================================================
    // Constant-Time Comparison Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_constant_time_compare_equal() {
        assert!(constant_time_compare(b"hello", b"hello"));
        assert!(constant_time_compare(b"", b""));
        assert!(constant_time_compare(b"a", b"a"));
        assert!(constant_time_compare(
            b"long-api-key-value-here",
            b"long-api-key-value-here"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_constant_time_compare_not_equal() {
        assert!(!constant_time_compare(b"hello", b"world"));
        assert!(!constant_time_compare(b"hello", b"Hello")); // Case sensitive
        assert!(!constant_time_compare(b"abc", b"abd"));
        assert!(!constant_time_compare(b"key1", b"key2"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_constant_time_compare_different_lengths() {
        assert!(!constant_time_compare(b"hello", b"hell"));
        assert!(!constant_time_compare(b"hello", b"hello!"));
        assert!(!constant_time_compare(b"a", b""));
        assert!(!constant_time_compare(b"", b"a"));
    }

    // =========================================================================
    // API Key Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_api_key_valid() {
        let config = AuthConfig::with_api_key("secret-api-key".to_string());
        assert!(config.validate_api_key("secret-api-key").is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_api_key_invalid() {
        let config = AuthConfig::with_api_key("secret-api-key".to_string());
        assert!(config.validate_api_key("wrong-key").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_api_key_not_configured() {
        let config = AuthConfig::default();
        let result = config.validate_api_key("any-key");
        assert!(result.is_err());
        assert!(format!("{}", result.unwrap_err()).contains("not configured"));
    }

    // Regression: `AuthConfig` used to derive `Debug`, which would render the
    // configured API key and JWT signing secret verbatim in `{:?}` output.
    // Any caller (a startup diagnostic, an axum extractor error trace, an
    // `anyhow`-wrapped error propagation, etc.) that debug-formatted the
    // config value therefore emitted the process-wide credentials into log
    // sinks. The manual `Debug` impl MUST redact both fields while keeping
    // their present/absent shape and the non-secret issuer/audience lists.
    #[test]
    #[serial_test::parallel(env)]
    fn debug_redacts_api_key_and_jwt_secret() {
        let secret_api_key = "sk-live-attack-api-key-should-not-leak";
        let secret_jwt = "hs256-attack-jwt-signing-secret-should-not-leak";
        let secret_named = "sk-named-client-key-should-not-leak";

        let config = AuthConfig {
            api_key: Some(secret_api_key.to_string()),
            api_keys: None,
            named_api_keys: Some(
                NamedApiKeys::new([("laptop".to_string(), secret_named.to_string())]).unwrap(),
            ),
            bootstrap_state: None,
            jwt_secret: Some(secret_jwt.to_string()),
            jwt_issuers: Some(vec!["issuer-a".to_string()]),
            jwt_audiences: Some(vec!["audience-a".to_string()]),
        };

        for rendering in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(
                !rendering.contains(secret_api_key),
                "AuthConfig Debug leaked API key: {rendering}"
            );
            assert!(
                !rendering.contains(secret_jwt),
                "AuthConfig Debug leaked JWT secret: {rendering}"
            );
            assert!(
                !rendering.contains(secret_named),
                "AuthConfig Debug leaked a named API key: {rendering}"
            );
            assert!(
                rendering.contains("[REDACTED]"),
                "AuthConfig Debug must carry a redaction marker: {rendering}"
            );
            // Non-secret diagnostics stay visible so misconfigurations remain debuggable.
            assert!(
                rendering.contains("issuer-a"),
                "issuer list must remain visible: {rendering}"
            );
            assert!(
                rendering.contains("audience-a"),
                "audience list must remain visible: {rendering}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn debug_of_empty_auth_config_shows_none_without_leaking() {
        let config = AuthConfig::default();
        let rendering = format!("{config:?}");
        // A default AuthConfig should render as unauthenticated, not as
        // ambiguous [REDACTED] slots. This lets operators spot a deployment
        // that silently accepts unauthenticated requests.
        assert!(
            rendering.contains("None"),
            "empty auth config should show None: {rendering}"
        );
        assert!(
            !rendering.contains("[REDACTED]"),
            "no secret to redact: {rendering}"
        );
    }

    // =========================================================================
    // Self-Hosted-Fleet M3: named per-client API keys
    // =========================================================================

    fn named(pairs: &[(&str, &str)]) -> NamedApiKeys {
        NamedApiKeys::new(pairs.iter().map(|(n, k)| (n.to_string(), k.to_string()))).unwrap()
    }

    /// A session token as the exchange mints it: bound to the key `name` has
    /// in `keys` (or unbound when `name` is `None`).
    fn key_bound_token(name: Option<&str>, keys: &NamedApiKeys) -> String {
        let claims = KeyBoundClaims {
            claims: valid_claims(),
            api_key_name: name.map(str::to_string),
            api_key_binding: name
                .and_then(|name| keys.session_binding(name, TEST_SECRET.as_bytes())),
            manager_session: None,
        };
        let key = EncodingKey::from_secret(TEST_SECRET.as_bytes());
        encode(&Header::new(Algorithm::HS256), &claims, &key).expect("encode")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn named_keys_authenticate_as_the_owner_under_their_name() {
        let config = AuthConfig::with_api_key("shared".to_string())
            .with_named_api_keys(named(&[("laptop", "key-a"), ("ci", "key-b")]));
        assert_eq!(
            config.authenticate_api_key("key-a").unwrap(),
            ApiKeyIdentity {
                user_id: None,
                key_name: Some("laptop".to_string())
            }
        );
        assert_eq!(config.validate_api_key("key-b").unwrap(), None);
        // The shared scalar key keeps working next to the named keys.
        assert_eq!(
            config.authenticate_api_key("shared").unwrap(),
            ApiKeyIdentity::default()
        );
        assert!(config.validate_api_key("key-c").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_empty_named_key_set_still_requires_auth() {
        let config = AuthConfig::default().with_named_api_keys(named(&[]));
        assert!(
            config.requires_auth(),
            "revoking every client must not open the server"
        );
        assert!(config.validate_api_key("anything").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_bound_to_a_removed_key_is_refused() {
        let both_keys = named(&[("laptop", "key-a"), ("ci", "key-b")]);
        let with_both = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_named_api_keys(both_keys.clone());
        let ci_only = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_named_api_keys(named(&[("ci", "key-b")]));
        let no_named = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());

        let laptop = key_bound_token(Some("laptop"), &both_keys);
        let ci = key_bound_token(Some("ci"), &both_keys);
        let unbound = key_bound_token(None, &both_keys);

        assert!(with_both.validate_jwt(&laptop).is_ok());
        assert!(with_both.validate_jwt(&ci).is_ok());
        let error = ci_only.validate_jwt(&laptop).expect_err("removed key revokes its session");
        assert!(error.to_string().contains("revoked"), "{error}");
        assert!(
            ci_only.validate_jwt(&ci).is_ok(),
            "other clients are unaffected"
        );
        assert!(
            no_named.validate_jwt(&ci).is_err(),
            "no named keys at all revokes every bound session"
        );
        // Sessions not bound to a named key (shared key, platform) are unaffected.
        assert!(ci_only.validate_jwt(&unbound).is_ok());
        assert!(no_named.validate_jwt(&unbound).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_bound_to_a_replaced_key_value_is_refused() {
        // A compromised client's key is replaced in place: same name, new
        // value. Sessions exchanged for the old value must die with it.
        let before = named(&[("laptop", "key-a"), ("ci", "key-b")]);
        let rotated = AuthConfig::with_jwt_secret(TEST_SECRET.to_string())
            .with_named_api_keys(named(&[("laptop", "key-a"), ("ci", "key-b2")]));
        let error = rotated
            .validate_jwt(&key_bound_token(Some("ci"), &before))
            .expect_err("a replaced key revokes the sessions of its old value");
        assert!(error.to_string().contains("revoked"), "{error}");
        assert!(
            rotated.validate_jwt(&key_bound_token(Some("laptop"), &before)).is_ok(),
            "the untouched client keeps its session"
        );

        // A name claim without its binding is never accepted.
        let unbound_name = KeyBoundClaims {
            claims: valid_claims(),
            api_key_name: Some("laptop".to_string()),
            api_key_binding: None,
            manager_session: None,
        };
        let token = encode(
            &Header::new(Algorithm::HS256),
            &unbound_name,
            &EncodingKey::from_secret(TEST_SECRET.as_bytes()),
        )
        .expect("encode");
        assert!(rotated.validate_jwt(&token).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn key_bound_claims_use_the_documented_claim_names() {
        let claims = KeyBoundClaims {
            claims: valid_claims(),
            api_key_name: Some("laptop".to_string()),
            api_key_binding: Some("0123abcd".to_string()),
            manager_session: None,
        };
        let json = serde_json::to_value(&claims).unwrap();
        assert_eq!(json[API_KEY_NAME_CLAIM], "laptop");
        assert_eq!(json[API_KEY_BINDING_CLAIM], "0123abcd");
        assert_eq!(
            json["sub"], "user-123",
            "standard claims stay at the top level"
        );
        let unbound = serde_json::to_value(KeyBoundClaims {
            claims: valid_claims(),
            api_key_name: None,
            api_key_binding: None,
            manager_session: None,
        })
        .unwrap();
        assert!(unbound.get(API_KEY_NAME_CLAIM).is_none());
        assert!(unbound.get(API_KEY_BINDING_CLAIM).is_none());
    }

    /// An `ApiKey` or `AhSdkToken` header is read by the same rule as a
    /// `Bearer` one: one scheme word, exactly one space and a credential that
    /// holds no whitespace; a repeated scheme word has no credential.
    ///
    /// Mutation: strip every leading scheme word, or trim the credential, and
    /// a row below fails (red).
    #[test]
    #[serial_test::parallel(env)]
    fn every_scheme_carries_one_scheme_word() {
        for scheme in ["ApiKey", "AhSdkToken", "Bearer"] {
            assert_eq!(
                scheme_credential(&format!("{scheme} abc"), scheme),
                Some("abc"),
                "vacuity: the credential of {scheme}"
            );
            for header in [
                format!("{scheme} {scheme} abc"),
                format!("{scheme}  abc"),
                format!("{scheme} abc "),
                format!("{scheme} "),
                format!("{scheme}\tabc"),
            ] {
                assert_eq!(
                    scheme_credential(&header, scheme),
                    None,
                    "not one scheme word, one space and a credential: {header:?}"
                );
            }
        }
        assert_eq!(
            scheme_credential("ApiKey abc", "AhSdkToken"),
            None,
            "another scheme has no credential here"
        );
    }

    /// A bearer header is one scheme word (`Bearer`, in any case), one space
    /// and a credential that holds no whitespace; anything else has no
    /// credential. The Manager claim is read from that same credential.
    ///
    /// Mutation: accept the scheme word in one case only, or a credential
    /// holding whitespace, or read the claim after every leading `Bearer `,
    /// and a row below fails (red).
    #[test]
    #[serial_test::parallel(env)]
    fn the_bearer_header_carries_one_scheme_word() {
        assert_eq!(
            bearer_token("Bearer abc"),
            Some("abc"),
            "vacuity: the credential"
        );
        for scheme in ["bearer", "BEARER", "bEaReR"] {
            assert_eq!(
                bearer_token(&format!("{scheme} abc")),
                Some("abc"),
                "the scheme word in any case: {scheme}"
            );
            assert!(
                is_bearer_scheme(&format!("{scheme} abc")),
                "the scheme in any case"
            );
        }
        for header in [
            "Bearer  abc",
            "Bearer abc ",
            "Bearer a bc",
            "Bearer\tabc",
            "Bearer Bearer abc",
            "Bearer ",
            "Bearer",
            "Bearerabc",
            "ApiKey abc",
        ] {
            assert_eq!(
                bearer_token(header),
                None,
                "not one scheme word, one space and a credential: {header:?}"
            );
        }
        assert!(
            is_bearer_scheme("Bearer  abc"),
            "a malformed Bearer header is of the scheme"
        );
        assert!(!is_bearer_scheme("ApiKey abc"), "another scheme");
        assert!(!is_bearer_scheme("Bearerabc"), "no scheme word");
        let config = AuthConfig::with_jwt_secret(TEST_SECRET.to_string());
        let token = encode(
            &Header::new(Algorithm::HS256),
            &KeyBoundClaims {
                claims: valid_claims(),
                api_key_name: None,
                api_key_binding: None,
                manager_session: Some("sess-manager".to_string()),
            },
            &EncodingKey::from_secret(TEST_SECRET.as_bytes()),
        )
        .expect("encode a Manager token");
        let once = format!("Bearer {token}");
        let twice = format!("Bearer Bearer {token}");
        assert_eq!(
            config.manager_session_claim(Some(&once)).as_deref(),
            Some("sess-manager"),
            "vacuity: the token names its Manager session"
        );
        assert_eq!(
            config.manager_session_claim(Some(&twice)),
            None,
            "a malformed header names no session"
        );
    }
}
