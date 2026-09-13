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
use crate::credential_resolver::ApiKeyCredentialCandidate;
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
                return match validate_and_stamp_api_key(&layer.state, &credential).await {
                    Ok(true) => {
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
pub(crate) struct ApiKeyCredential {
    pub(crate) org_id: String,
    pub(crate) key_id: String,
    pub(crate) key_hash: String,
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
/// Every same-prefix row receives a complete Argon2 verification, including
/// rows whose lifecycle has ended. Revocation and expiry are authority checks,
/// not candidate-selection shortcuts: after exactly one hash matches, the
/// signed request transaction re-reads and locks the lifecycle state.
pub(crate) async fn resolve_api_key_credential(
    state: &Arc<AdminApiState>,
    presented: &str,
) -> Result<Option<ApiKeyCredential>, AdminApiError> {
    // Every issued key has exactly 32 bytes rendered as 64 hexadecimal ASCII
    // characters after `ah_`. Validate the complete public shape before prefix
    // extraction so an arbitrary Unicode Authorization header cannot reach a
    // byte-index boundary or spend database/Argon2 resources.
    if !has_api_key_wire_shape(presented) {
        return Ok(None);
    }

    let prefix = extract_key_prefix(presented);
    let candidates = if state.is_local_compatibility() {
        let mut tx = state.begin_global_operation("API-key credential resolution").await?;
        let sql = state.portable_sql_conn(
            tx.as_mut(),
            "SELECT id, CAST(org_id AS TEXT) AS org_id, key_hash
             FROM api_keys
             WHERE key_prefix = ?",
        );
        let rows = sqlx::query(&sql).bind(&prefix).fetch_all(tx.as_mut()).await?;
        tx.commit().await?;
        rows.iter()
            .map(|row| {
                Ok(ApiKeyCredentialCandidate {
                    org_id: row.try_get("org_id")?,
                    key_id: row.try_get("id")?,
                    key_hash: row.try_get("key_hash")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?
    } else {
        let resolver = state.api_key_credential_resolver().ok_or_else(|| {
            AdminApiError::Unavailable(
                "hosted API-key portal authentication requires a validated narrow pre-org credential resolver"
                    .to_string(),
            )
        })?;
        resolver.candidates_for_prefix(&prefix).await?
    };

    let mut authenticated = None;
    let mut ambiguous = false;

    for candidate in candidates {
        let Ok(parsed) = PasswordHash::new(&candidate.key_hash) else {
            // A row whose hash will not parse can never authenticate anyone.
            warn!("skipping API key with unparseable stored hash during portal auth");
            continue;
        };

        if Argon2::default().verify_password(presented.as_bytes(), &parsed).is_err() {
            continue;
        }

        let credential = ApiKeyCredential {
            org_id: candidate.org_id,
            key_id: candidate.key_id,
            key_hash: candidate.key_hash,
        };
        if authenticated.is_some() {
            // Still verify every same-prefix candidate. Besides avoiding a
            // database-order-dependent choice, this keeps a second matching
            // row from shortening the verification work for later candidates.
            ambiguous = true;
        } else {
            authenticated = Some(credential);
        }
    }

    if ambiguous {
        warn!("rejecting ambiguous API key credential during portal auth");
        Ok(None)
    } else {
        Ok(authenticated)
    }
}

fn has_api_key_wire_shape(presented: &str) -> bool {
    presented.strip_prefix("ah_").is_some_and(|material| {
        material.len() == 64 && material.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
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

/// Revalidate a verified key and stamp its use in one org-signed transaction.
///
/// The maintenance resolver has already closed its read transaction before
/// this runs. Revocation, expiry, hash replacement, and organization suspension
/// are checked again under the credential-derived organization context, closing
/// the race between the pre-org candidate read and the tenant request.
pub(crate) async fn validate_and_stamp_api_key(
    state: &Arc<AdminApiState>,
    credential: &ApiKeyCredential,
) -> Result<bool, AdminApiError> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let mut tx = state.begin_tenant_operation(&credential.org_id).await?;
    // Lock the key row before reading any lifecycle state on SQLite. WAL
    // transactions start deferred, so a transaction that reads first and
    // writes later cannot promote its read snapshot once another connection
    // has committed. SQLite reports that immediately -- SQLITE_BUSY_SNAPSHOT
    // (517), or plain SQLITE_BUSY (5) while another connection holds the write
    // lock -- *without invoking the busy handler*, so `PRAGMA busy_timeout`
    // does not cover it:
    // https://www.sqlite.org/isolation.html#isolation_and_concurrency
    //
    // Every portal request stamps `last_used_at` on the same `api_keys` row,
    // and the portal dashboard issues four requests concurrently against one
    // credential, so this collided on ordinary page loads and answered 500.
    // This no-op update waits through ordinary writer contention before a read
    // snapshot exists, matching the lock-first ordering `ah_local_db` uses for
    // its own read-then-write operations. The hosted path needs no equivalent:
    // it already takes row locks via the `FOR UPDATE OF k, o` below, and an
    // extra write here would cost a row version on every authenticated
    // request.
    if state.is_local_compatibility() {
        let lock_sql = state.portable_sql_conn(
            tx.as_mut(),
            "UPDATE api_keys SET last_used_at = last_used_at \
             WHERE id = ? AND CAST(org_id AS TEXT) = ?",
        );
        if sqlx::query(&lock_sql)
            .bind(&credential.key_id)
            .bind(&credential.org_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected()
            != 1
        {
            tx.rollback().await?;
            return Ok(false);
        }
    }
    let mut sql = state.portable_sql_conn(
        tx.as_mut(),
        "SELECT k.key_hash,
                CAST(k.revoked_at AS TEXT) AS revoked_at,
                CAST(k.expires_at AS TEXT) AS expires_at,
                o.status
         FROM api_keys k
         JOIN orgs o ON o.id = k.org_id
         WHERE k.id = ? AND CAST(k.org_id AS TEXT) = ?",
    );
    if !state.is_local_compatibility() {
        // Lock both lifecycle rows before examining them. A concurrent rotate,
        // revoke, or suspension therefore either commits before this SELECT
        // returns (and is observed below) or waits until our signed stamp
        // transaction commits. SQLite retains its established local path,
        // whose dialect does not support `FOR UPDATE`.
        sql.push_str(" FOR UPDATE OF k, o");
    }
    let current = sqlx::query(&sql)
        .bind(&credential.key_id)
        .bind(&credential.org_id)
        .fetch_optional(tx.as_mut())
        .await?;
    let Some(current) = current else {
        tx.rollback().await?;
        return Ok(false);
    };
    let key_hash: String = current.try_get("key_hash")?;
    let revoked_at: Option<String> = current.try_get("revoked_at")?;
    let expires_at: Option<String> = current.try_get("expires_at")?;
    let status: String = current.try_get("status")?;
    let unexpired = expires_at
        .as_deref()
        .map(|expiry| {
            chrono::DateTime::parse_from_rfc3339(expiry)
                .map(|expiry| expiry.with_timezone(&chrono::Utc) > chrono::Utc::now())
                .unwrap_or(false)
        })
        .unwrap_or(true);
    if status != "active" || revoked_at.is_some() || key_hash != credential.key_hash || !unexpired {
        tx.rollback().await?;
        return Ok(false);
    }

    let sql = state.portable_sql_conn(
        tx.as_mut(),
        "UPDATE api_keys SET last_used_at = ? WHERE id = ? AND CAST(org_id AS TEXT) = ?",
    );
    let updated = sqlx::query(&sql)
        .bind(&now)
        .bind(&credential.key_id)
        .bind(&credential.org_id)
        .execute(tx.as_mut())
        .await?;
    if updated.rows_affected() != 1 {
        tx.rollback().await?;
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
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
    fn api_key_wire_shape_rejects_malformed_untrusted_headers() {
        assert!(has_api_key_wire_shape(&format!("ah_{}", "a1".repeat(32))));
        assert!(has_api_key_wire_shape(&format!("ah_{}", "A1".repeat(32))));

        for malformed in [
            "ah_",
            "ah_not-hex",
            "ah_ééééé",
            &format!("ah_{}", "a".repeat(63)),
            &format!("ah_{}", "a".repeat(65)),
        ] {
            assert!(!has_api_key_wire_shape(malformed));
        }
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
