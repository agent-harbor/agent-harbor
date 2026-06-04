// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub App authentication primitives.
//!
//! GitHub Apps have a two-step auth model:
//!
//! 1. **App-level JWT** (RS256, ~10-minute TTL).  The AH server holds a
//!    single PEM private key for the registered App; the same key
//!    signs every install's JWT.  Claims: `{iss: <app_id>, iat: now,
//!    exp: now+600}`.  Used to mint per-install access tokens but
//!    NEVER as a per-install credential.
//!
//! 2. **Installation access token** (~1-hour TTL).  The adapter trades
//!    a fresh App JWT at
//!    `POST /app/installations/{installation_id}/access_tokens` for a
//!    short-lived bearer token scoped to one installation.  The token
//!    is cached per `(app_id, installation_id)` and refreshed ~5
//!    minutes before expiry so the next call has slack to retry.
//!
//! GitHub Enterprise Server installs go through the same flow against
//! the install's `platform_base_url` (M3 wiring).

use chrono::{Duration as ChronoDuration, Utc};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::client::GitHubError;

/// TTL of the App-level JWT.  GitHub allows up to 10 minutes; we sign
/// for 9 to defend against clock skew and document the choice in
/// `mint_app_jwt`.
pub const APP_JWT_TTL: Duration = Duration::from_secs(9 * 60);

/// TTL of the cached installation token.  GitHub's documented TTL is
/// 60 minutes; we cache for 55 so the dispatcher always has at least
/// 5 minutes of headroom on the next call.
pub const INSTALLATION_TOKEN_TTL: Duration = Duration::from_secs(55 * 60);

/// One installation access token + the wall-clock instant at which it
/// must be discarded.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallationToken {
    /// Bearer token (GitHub's `ghs_…` form in production).
    pub token: String,
    /// Unix-seconds at which this token expires (server-issued).
    pub expires_at: i64,
}

impl InstallationToken {
    /// True when the token is still usable.  Refresh well before this
    /// returns false — the cache uses a 5-minute buffer.
    pub fn is_valid_at(&self, now_unix: i64) -> bool {
        now_unix < self.expires_at
    }
}

/// Claims serialized into the App-level JWT.  GitHub validates `iss`
/// against the App's numeric id and `iat`/`exp` against the documented
/// window.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppJwtClaims {
    iss: u64,
    iat: u64,
    exp: u64,
}

/// Sign an App-level JWT (RS256) for `app_id` using the provided PEM
/// private key bytes.  The JWT lives for [`APP_JWT_TTL`] (9 minutes;
/// 1-minute buffer under GitHub's 10-minute ceiling to defend against
/// clock skew).
pub fn mint_app_jwt(app_id: u64, pem_bytes: &[u8]) -> Result<String, GitHubError> {
    mint_app_jwt_at(app_id, pem_bytes, Utc::now())
}

/// Test-friendly variant that takes a fixed `now` so the JWT's claims
/// are deterministic.  Production code calls [`mint_app_jwt`].
pub fn mint_app_jwt_at(
    app_id: u64,
    pem_bytes: &[u8],
    now: chrono::DateTime<Utc>,
) -> Result<String, GitHubError> {
    let key = EncodingKey::from_rsa_pem(pem_bytes)
        .map_err(|e| GitHubError::Invalid(format!("invalid App PEM: {e}")))?;
    let header = Header::new(Algorithm::RS256);
    let iat = now.timestamp() as u64;
    let exp = (now + ChronoDuration::from_std(APP_JWT_TTL).expect("APP_JWT_TTL fits chrono"))
        .timestamp() as u64;
    let claims = AppJwtClaims {
        iss: app_id,
        iat,
        exp,
    };
    encode(&header, &claims, &key)
        .map_err(|e| GitHubError::Invalid(format!("JWT encode failed: {e}")))
}

/// Process-wide per-`(app_id, installation_id)` cache of issued
/// installation tokens.  Mirrors the Slack-Chat M4 history cache
/// pattern: the cache is sized small (one entry per active install)
/// and the lookup is mutex-guarded.
#[derive(Debug, Default)]
pub struct InstallationTokenCache {
    inner: Mutex<HashMap<(u64, u64), InstallationToken>>,
}

impl InstallationTokenCache {
    /// Construct an empty cache.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    /// Look up a cached token if it's still valid at `now_unix` with a
    /// 5-minute buffer.  Returns `None` when missing or near expiry.
    pub fn get_fresh(
        &self,
        app_id: u64,
        installation_id: u64,
        now_unix: i64,
    ) -> Option<InstallationToken> {
        let cache = self.inner.lock().expect("installation token cache lock");
        let entry = cache.get(&(app_id, installation_id))?;
        if entry.expires_at - 300 > now_unix {
            Some(entry.clone())
        } else {
            None
        }
    }

    /// Insert / overwrite an entry.
    pub fn put(&self, app_id: u64, installation_id: u64, token: InstallationToken) {
        let mut cache = self.inner.lock().expect("installation token cache lock");
        cache.insert((app_id, installation_id), token);
    }

    /// Drop a cached entry (used by tests).
    pub fn invalidate(&self, app_id: u64, installation_id: u64) {
        let mut cache = self.inner.lock().expect("installation token cache lock");
        cache.remove(&(app_id, installation_id));
    }
}

/// Global process-wide cache.  Production callers use
/// [`global_installation_token_cache`] so all
/// [`super::client::RealGitHubApiClient`] instances within one process
/// share one cache — minting an installation token for a busy install
/// is "expensive" (a full TLS handshake to api.github.com), so a
/// single cache is the cheaper default.
pub fn global_installation_token_cache() -> &'static InstallationTokenCache {
    static CACHE: OnceLock<InstallationTokenCache> = OnceLock::new();
    CACHE.get_or_init(InstallationTokenCache::new)
}
