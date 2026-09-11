// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Portal authentication: turning a credential into an org, and nothing else.
//!
//! # Why this module exists at all
//!
//! The portal is tenant self-service, so the single most important property of
//! the whole surface is that **the org is derived from the credential, never
//! from the request**. No portal route takes an org id in its path, query, or
//! body; the only way an org id enters a handler is through the
//! [`PortalActor`] this middleware attaches. That makes "can tenant A name
//! tenant B's id and read its data?" unanswerable rather than merely
//! defended-against: there is no parameter to put B's id into.
//!
//! # Accepted credentials
//!
//! Two kinds, both resolved server-side:
//!
//! 1. **Tenant API keys** (`Authorization: Bearer ah_…`). Resolved against the
//!    `api_keys` table by verifying the presented secret against the stored
//!    Argon2id hash. The owning org comes from the matched row. This is the
//!    credential the `api_keys` migration was designed for — it documents the
//!    prefix index as being "for the authentication path (narrow the Argon2
//!    verify set)" and `last_used_at` as "written by whichever service
//!    authenticates with the key", which is exactly what happens here.
//! 2. **Portal session tokens** (`Authorization: Bearer <token>`). An explicit
//!    out-of-band token→org mapping, mirroring [`crate::auth::AdminAuthConfig`]'s
//!    fail-closed style. This is what a browser session (or a dev/test harness)
//!    presents before the tenant has minted any API key — the bootstrap case
//!    API-key auth cannot serve.
//!
//! Both paths are off by default: [`PortalAuthConfig::deny_all`] is the library
//! default, so forgetting to configure auth yields a portal that rejects
//! everything rather than one that is silently open.
//!
//! # What this middleware deliberately does not do
//!
//! It does not grant admin capability. Admin routes are a separate router with
//! a separate middleware and a separate credential list ([`crate::auth`]); a
//! portal credential presented to `/admin/*` is rejected there, and an admin
//! bearer token presented to `/portal/*` is rejected here. Neither config can
//! be reached from the other.

use crate::api_keys::extract_key_prefix;
use crate::auth::constant_time_compare;
use crate::models::ErrorResponse;
use crate::tenants::{AdminApiError, AdminApiState};
use ah_local_db::TenantId;
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordVerifier},
};
use axum::{
    body::Body,
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::sync::Arc;
use tracing::{error, warn};

/// Environment variable holding comma-separated `token=org_id` portal sessions.
pub const PORTAL_SESSION_TOKENS_ENV: &str = "PORTAL_API_SESSION_TOKENS";

/// Environment variable enabling tenant API keys as a portal credential.
pub const PORTAL_ACCEPT_API_KEYS_ENV: &str = "PORTAL_API_ACCEPT_API_KEYS";

/// A configured portal session token and the org it authenticates as.
#[derive(Clone, Eq, PartialEq)]
struct PortalSessionToken {
    token: String,
    org_id: String,
}

/// Credentials the portal router will accept.
#[derive(Clone, Eq, PartialEq, Default)]
pub struct PortalAuthConfig {
    session_tokens: Vec<PortalSessionToken>,
    accept_api_keys: bool,
}

/// The authenticated tenant behind a portal request.
///
/// `org_id` is the *only* source of org identity available to a portal
/// handler. It is produced here from a verified credential and can never be
/// influenced by request content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortalActor {
    org_id: String,
    credential_id: String,
}

impl PortalActor {
    /// The authenticated org. Every portal query must be scoped by this.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// Stable, non-secret identifier for the credential that authenticated.
    ///
    /// Used for audit trails. For an API key this is the key's own id (which
    /// belongs to the caller's org); for a session token it is a truncated
    /// SHA-256 fingerprint, never the token itself.
    pub fn credential_id(&self) -> &str {
        &self.credential_id
    }
}

/// Error returned for invalid portal auth configuration.
#[derive(Debug, thiserror::Error)]
pub enum PortalAuthConfigError {
    #[error("portal session token entries must not be empty")]
    EmptyToken,

    #[error("portal session token entries must be `token=org_id`")]
    MalformedEntry,

    #[error("portal session token org id must be a UUID: {0}")]
    InvalidOrgId(String),

    #[error(
        "the same portal session token cannot map to two different orgs; \
         this would let one credential impersonate both"
    )]
    ConflictingOrgs,

    #[error("missing portal auth configuration; set {PORTAL_SESSION_TOKENS_ENV}")]
    MissingConfiguration,
}

impl PortalAuthConfig {
    /// Build a config that rejects every portal request.
    ///
    /// The safe library default, for the same reason
    /// [`crate::auth::AdminAuthConfig::deny_all`] is: a caller that forgets to
    /// pass auth config gets a closed door, not an open tenant portal.
    pub fn deny_all() -> Self {
        Self::default()
    }

    /// Build a config from explicit `(token, org_id)` session pairs.
    ///
    /// Tokens are trimmed, empty tokens are rejected, org ids must be UUIDs,
    /// and a token mapped twice to *different* orgs is a hard error rather than
    /// a last-writer-wins surprise.
    pub fn new<I, T, O>(sessions: I) -> Result<Self, PortalAuthConfigError>
    where
        I: IntoIterator<Item = (T, O)>,
        T: Into<String>,
        O: Into<String>,
    {
        let mut session_tokens: Vec<PortalSessionToken> = Vec::new();

        for (token, org_id) in sessions {
            let token = token.into();
            let token = token.trim().to_string();
            if token.is_empty() {
                return Err(PortalAuthConfigError::EmptyToken);
            }

            let org_id = org_id.into();
            let org_id = org_id.trim().to_string();
            TenantId::new(&org_id)
                .map_err(|_| PortalAuthConfigError::InvalidOrgId(org_id.clone()))?;

            match session_tokens.iter().find(|existing| existing.token == token) {
                Some(existing) if existing.org_id != org_id => {
                    return Err(PortalAuthConfigError::ConflictingOrgs);
                }
                Some(_) => continue,
                None => session_tokens.push(PortalSessionToken { token, org_id }),
            }
        }

        Ok(Self {
            session_tokens,
            accept_api_keys: false,
        })
    }

    /// Also accept tenant API keys (`ah_…`) as a portal credential.
    pub fn with_api_keys(mut self) -> Self {
        self.accept_api_keys = true;
        self
    }

    /// Accept tenant API keys and nothing else.
    pub fn api_keys_only() -> Self {
        Self::deny_all().with_api_keys()
    }

    /// Whether any credential type is configured.
    pub fn is_deny_all(&self) -> bool {
        self.session_tokens.is_empty() && !self.accept_api_keys
    }

    /// Build a config from the environment.
    ///
    /// `PORTAL_API_SESSION_TOKENS` is a comma-separated list of `token=org_id`
    /// pairs (the org id is split off at the *last* `=` so tokens containing
    /// `=` — base64 padding, for instance — still parse). Setting
    /// `PORTAL_API_ACCEPT_API_KEYS` to `1`/`true`/`yes` additionally accepts
    /// tenant API keys.
    ///
    /// Errors if neither is configured, so a misconfigured deployment fails to
    /// start instead of serving an unreachable portal.
    pub fn from_env() -> Result<Self, PortalAuthConfigError> {
        let accept_api_keys = std::env::var(PORTAL_ACCEPT_API_KEYS_ENV)
            .map(|raw| {
                matches!(
                    raw.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            })
            .unwrap_or(false);

        let raw_sessions = std::env::var(PORTAL_SESSION_TOKENS_ENV).unwrap_or_default();
        let mut sessions = Vec::new();
        for entry in raw_sessions.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let (token, org_id) =
                entry.rsplit_once('=').ok_or(PortalAuthConfigError::MalformedEntry)?;
            sessions.push((token.to_string(), org_id.to_string()));
        }

        if sessions.is_empty() && !accept_api_keys {
            return Err(PortalAuthConfigError::MissingConfiguration);
        }

        let config = Self::new(sessions)?;
        Ok(if accept_api_keys {
            config.with_api_keys()
        } else {
            config
        })
    }

    /// Resolve a bearer token to an org via the configured session tokens.
    fn session_org_for_token(&self, provided_token: &str) -> Option<&PortalSessionToken> {
        self.session_tokens.iter().find(|session| {
            constant_time_compare(session.token.as_bytes(), provided_token.as_bytes())
        })
    }
}

/// State threaded into [`require_portal_auth`].
///
/// The middleware needs the database as well as the config because API-key
/// credentials are resolved against `api_keys` rather than against a static
/// list.
#[derive(Clone)]
pub struct PortalAuthLayerState {
    config: PortalAuthConfig,
    state: Arc<AdminApiState>,
}

impl PortalAuthLayerState {
    /// Bundle the portal auth config with the shared API state.
    pub fn new(config: PortalAuthConfig, state: Arc<AdminApiState>) -> Self {
        Self { config, state }
    }
}

/// Axum middleware that resolves the caller's org or rejects the request.
///
/// On success a [`PortalActor`] is inserted into the request extensions; portal
/// handlers take it as an `Extension` and have no other way to learn an org id.
pub async fn require_portal_auth(
    State(layer): State<PortalAuthLayerState>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let Some(presented) = bearer_token(req.headers().get(header::AUTHORIZATION)) else {
        return unauthorized_response();
    };

    // 1. Static session tokens first: a constant-time list scan with no I/O.
    if let Some(session) = layer.config.session_org_for_token(presented) {
        let org_id = session.org_id.clone();
        let credential_id = format!("portal-session:{}", token_fingerprint(&session.token));

        return match org_is_active(&layer.state, &org_id).await {
            Ok(true) => {
                req.extensions_mut().insert(PortalActor {
                    org_id,
                    credential_id,
                });
                next.run(req).await
            }
            // A session token for a suspended or deleted org authenticates as
            // nothing. The response is the same 401 an unknown token gets, so
            // it cannot be used to probe an org's status.
            Ok(false) => unauthorized_response(),
            Err(err) => internal_error_response(err),
        };
    }

    // 2. Tenant API keys, verified against the stored Argon2id hashes.
    if layer.config.accept_api_keys {
        match resolve_api_key_credential(&layer.state, presented).await {
            Ok(Some(credential)) => {
                return match org_is_active(&layer.state, &credential.org_id).await {
                    Ok(true) => {
                        stamp_api_key_last_used(
                            &layer.state,
                            &credential.org_id,
                            &credential.key_id,
                        )
                        .await;
                        req.extensions_mut().insert(PortalActor {
                            org_id: credential.org_id,
                            credential_id: format!("portal-api-key:{}", credential.key_id),
                        });
                        next.run(req).await
                    }
                    Ok(false) => unauthorized_response(),
                    Err(err) => internal_error_response(err),
                };
            }
            Ok(None) => {}
            Err(err) => return internal_error_response(err),
        }
    }

    unauthorized_response()
}

/// A tenant API key that successfully authenticated.
struct ApiKeyCredential {
    org_id: String,
    key_id: String,
}

/// Extract the `Bearer` token from an `Authorization` header value.
fn bearer_token(value: Option<&HeaderValue>) -> Option<&str> {
    let value = value?.to_str().ok()?;
    let token = value.strip_prefix("Bearer ")?;
    (!token.is_empty()).then_some(token)
}

/// Verify a presented secret against the live API keys sharing its prefix.
///
/// The prefix narrows the candidate set (that is what `idx_api_keys_prefix`
/// exists for) so a login costs one Argon2 verification in the common case
/// rather than one per key in the deployment. Correctness never depends on the
/// prefix: the org is only accepted after a full Argon2id verification of the
/// whole 256-bit secret.
///
/// Revoked keys are excluded in SQL, and expired keys are skipped here. An
/// `expires_at` that cannot be parsed is treated as expired: failing closed on
/// malformed lifecycle data is the only safe reading.
async fn resolve_api_key_credential(
    state: &Arc<AdminApiState>,
    presented: &str,
) -> Result<Option<ApiKeyCredential>, AdminApiError> {
    // Every issued key carries this prefix; anything else cannot be one, and
    // skipping the query avoids a database round trip per bogus Authorization
    // header.
    if !presented.starts_with("ah_") {
        return Ok(None);
    }

    if !state.is_local_compatibility() {
        return Err(AdminApiError::Unavailable(
            "hosted API-key portal authentication requires a narrow pre-org credential resolver"
                .to_string(),
        ));
    }

    let prefix = extract_key_prefix(presented);

    let mut tx = state.begin_global_operation("API-key credential resolution").await?;
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT id, CAST(org_id AS TEXT) AS org_id, key_hash, expires_at
         FROM api_keys
         WHERE key_prefix = ? AND revoked_at IS NULL",
    );
    let rows = sqlx::query(&sql).bind(&prefix).fetch_all(tx.as_mut()).await?;

    let now = chrono::Utc::now();

    for row in &rows {
        let stored_hash: String = row.get("key_hash");
        let Ok(parsed) = PasswordHash::new(&stored_hash) else {
            // A row whose hash will not parse can never authenticate anyone.
            warn!("skipping API key with unparseable stored hash during portal auth");
            continue;
        };

        if Argon2::default().verify_password(presented.as_bytes(), &parsed).is_err() {
            continue;
        }

        let expires_at: Option<String> = row.try_get("expires_at").ok().flatten();
        if let Some(expires_at) = expires_at {
            let still_valid = chrono::DateTime::parse_from_rfc3339(&expires_at)
                .map(|expiry| expiry.with_timezone(&chrono::Utc) > now)
                .unwrap_or(false);
            if !still_valid {
                continue;
            }
        }

        let credential = ApiKeyCredential {
            org_id: row.get("org_id"),
            key_id: row.get("id"),
        };
        tx.commit().await?;
        return Ok(Some(credential));
    }

    tx.commit().await?;
    Ok(None)
}

/// Whether the org exists and is still allowed to use the system.
///
/// Suspended and soft-deleted orgs must not be able to read usage, mint keys,
/// or open tickets, so this is checked on every request rather than only at
/// credential-issuing time.
async fn org_is_active(state: &Arc<AdminApiState>, org_id: &str) -> Result<bool, AdminApiError> {
    let mut tx = state.begin_tenant_operation(org_id).await?;
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT status FROM orgs WHERE CAST(id AS TEXT) = ?",
    );
    let status: Option<String> =
        sqlx::query_scalar(&sql).bind(org_id).fetch_optional(tx.as_mut()).await?;
    tx.commit().await?;

    Ok(status.as_deref() == Some("active"))
}

/// Record that an API key was just used.
///
/// Best-effort: the portal request has already authenticated, so a failure to
/// update this display-only column must not turn into a failed request. It is
/// logged instead.
async fn stamp_api_key_last_used(state: &Arc<AdminApiState>, org_id: &str, key_id: &str) {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let mut tx = match state.begin_tenant_operation(org_id).await {
        Ok(tx) => tx,
        Err(err) => {
            warn!(error = %err, key_id = %key_id, "failed to begin API-key last-used transaction");
            return;
        }
    };
    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "UPDATE api_keys SET last_used_at = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    );
    if let Err(err) = sqlx::query(&sql)
        .bind(&now)
        .bind(key_id)
        .bind(org_id)
        .execute(tx.as_mut())
        .await
    {
        warn!("failed to record API key last_used_at: {err}");
        return;
    }
    if let Err(err) = tx.commit().await {
        warn!("failed to commit API key last_used_at: {err}");
    }
}

/// The single rejection response for every authentication failure.
///
/// Missing header, unknown token, revoked key, expired key, suspended org, and
/// deleted org all produce byte-identical responses. Distinguishing them would
/// turn the endpoint into an oracle for which orgs and keys exist.
fn unauthorized_response() -> Response {
    let body = axum::Json(ErrorResponse {
        error: "unauthorized".to_string(),
        message: "Missing or invalid portal credentials".to_string(),
        details: None,
    });

    (StatusCode::UNAUTHORIZED, body).into_response()
}

fn internal_error_response(err: AdminApiError) -> Response {
    error!("portal authentication failed: {err}");
    err.into_response()
}

/// Stable non-secret identifier for a configured portal session token.
fn token_fingerprint(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(digest)[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
    const ORG_B: &str = "22222222-2222-4222-8222-222222222222";

    #[test]
    fn deny_all_is_the_default_and_accepts_nothing() {
        let config = PortalAuthConfig::deny_all();
        assert!(config.is_deny_all());
        assert!(config.session_org_for_token("anything").is_none());
        assert!(!config.accept_api_keys);
    }

    #[test]
    fn session_tokens_map_to_their_org_only_on_exact_match() {
        let config = PortalAuthConfig::new([("tenant-a-token", ORG_A), ("tenant-b-token", ORG_B)])
            .expect("valid session config");

        assert_eq!(
            config.session_org_for_token("tenant-a-token").unwrap().org_id,
            ORG_A
        );
        assert_eq!(
            config.session_org_for_token("tenant-b-token").unwrap().org_id,
            ORG_B
        );
        assert!(config.session_org_for_token("tenant-a-toke").is_none());
        assert!(config.session_org_for_token("tenant-a-tokenx").is_none());
        assert!(config.session_org_for_token("").is_none());
    }

    #[test]
    fn session_config_rejects_unusable_entries() {
        assert!(matches!(
            PortalAuthConfig::new([(" ", ORG_A)]),
            Err(PortalAuthConfigError::EmptyToken)
        ));
        assert!(matches!(
            PortalAuthConfig::new([("token", "not-a-uuid")]),
            Err(PortalAuthConfigError::InvalidOrgId(_))
        ));
        // The same token pointing at two orgs is the one duplicate that must
        // never be silently resolved.
        assert!(matches!(
            PortalAuthConfig::new([("token", ORG_A), ("token", ORG_B)]),
            Err(PortalAuthConfigError::ConflictingOrgs)
        ));
        // An exact duplicate is harmless and is deduplicated.
        let config = PortalAuthConfig::new([("token", ORG_A), ("token", ORG_A)]).unwrap();
        assert_eq!(config.session_tokens.len(), 1);
    }

    #[test]
    fn api_key_acceptance_is_opt_in() {
        assert!(!PortalAuthConfig::deny_all().accept_api_keys);
        assert!(PortalAuthConfig::api_keys_only().accept_api_keys);
        assert!(!PortalAuthConfig::api_keys_only().is_deny_all());
        assert!(
            PortalAuthConfig::new([("token", ORG_A)])
                .unwrap()
                .with_api_keys()
                .accept_api_keys
        );
    }

    #[test]
    fn bearer_token_parsing_matches_the_admin_scheme() {
        assert_eq!(
            bearer_token(Some(&HeaderValue::from_static("Bearer abc"))),
            Some("abc")
        );
        assert_eq!(bearer_token(None), None);
        assert_eq!(
            bearer_token(Some(&HeaderValue::from_static("Basic abc"))),
            None
        );
        assert_eq!(
            bearer_token(Some(&HeaderValue::from_static("Bearer"))),
            None
        );
        assert_eq!(
            bearer_token(Some(&HeaderValue::from_static("Bearer "))),
            None
        );
    }

    #[test]
    fn token_fingerprint_is_stable_and_hides_the_token() {
        let fingerprint = token_fingerprint("tenant-a-token");
        assert_eq!(fingerprint.len(), 16);
        assert_eq!(fingerprint, token_fingerprint("tenant-a-token"));
        assert_ne!(fingerprint, "tenant-a-token");
        assert_ne!(fingerprint, token_fingerprint("tenant-b-token"));
    }
}
