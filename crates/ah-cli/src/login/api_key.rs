// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OSS single-user API-key login (Self-Hosted-Fleet §3.1).
//!
//! When `ah login` resolves a server whose catalog entry authenticates with an
//! API key (`auth_mode = "api_key"`), it does NOT run a browser or device
//! OAuth flow. It exchanges the API key for a platform-shaped HS256 session at
//! `POST /api/v1/auth/api-key/session`, stores the resulting access + refresh
//! token in the [`SessionStore`] exactly like an OAuth session, and pokes the
//! daemon to join the fleet. The API key itself is NEVER written to the session
//! store — only the tokens the server mints from it.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::login::SignInOutcome;
use crate::login::session::{SessionEntry, SessionStore};

/// The scopes `ah login` requests for the exchanged session. A single-user
/// server does not scope-narrow its owner session, but the request still names
/// what the session is for so the server can record it.
const REQUESTED_SCOPES: &[&str] = &["executor.self_enroll", "sessions", "vault"];

/// The session the OSS exchange returns.
#[derive(Debug, Deserialize)]
pub(crate) struct SessionResponse {
    pub(crate) access_token: String,
    pub(crate) refresh_token: String,
    #[serde(default)]
    pub(crate) expires_in: Option<i64>,
}

/// Sign in to an OSS single-user `server` by exchanging `api_key` for a session,
/// persist it, and let the daemon join the fleet.
///
/// Mirrors [`crate::login::sign_in`]'s side effects (store + daemon poke) so the
/// OSS path and the OAuth path cannot drift in where the session lives or in
/// whether signing in is what makes a machine reachable. The `api_key` is used
/// only to authenticate the exchange request; it is never persisted.
pub async fn sign_in_with_api_key(
    server: &str,
    api_key: &str,
    device_name: String,
    credentials_dir: &std::path::Path,
) -> Result<SignInOutcome> {
    let session = exchange_api_key_for_session(server, api_key, &device_name).await?;
    complete_sign_in(server, session, device_name, credentials_dir).await
}

/// Exchange `api_key` for a session at `server` and store it in the
/// [`SessionStore`] under `credentials_dir`, replacing any session stored for
/// `server`. Returns the store's path and whether a session was replaced.
///
/// The one place an API key becomes a stored session: `ah login`
/// ([`sign_in_with_api_key`]) and the per-user daemon's declared enrollment
/// (Self-Hosted-Fleet.md §3.2.1, `crate::fleet::declared`) both call it, so the
/// two cannot store sessions of a different shape. Nothing is stored when the
/// exchange fails, and the key reaches neither the store nor any error.
pub async fn exchange_and_store_session(
    server: &str,
    api_key: &str,
    device_name: String,
    credentials_dir: &std::path::Path,
) -> Result<(std::path::PathBuf, bool)> {
    let session = exchange_api_key_for_session(server, api_key, &device_name).await?;
    store_session(server, session, device_name, credentials_dir)
}

/// Store an exchanged OSS `session` for `server` and let the daemon join the
/// fleet: everything after the credential has been turned into a session.
///
/// Shared by the API-key exchange above and the bootstrap-token redemption
/// ([`crate::login::bootstrap_token`]), whose response carries the same
/// session, so the two cannot disagree about where the session lives, what it
/// is tagged as, or whether signing in is what makes a machine reachable.
pub(crate) async fn complete_sign_in(
    server: &str,
    session: SessionResponse,
    device_name: String,
    credentials_dir: &std::path::Path,
) -> Result<SignInOutcome> {
    let (session_path, refreshed) = store_session(server, session, device_name, credentials_dir)?;

    // Signing in is precisely the moment the user asked to be reachable, so poke
    // the per-user daemon to reconcile the fleet now (best-effort; an unreachable
    // fleet never un-signs-in the user).
    let fleet_summary =
        crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::IfAbsent).await;

    // Same vault bookkeeping as the OAuth sign-in: logging in re-arms the
    // "unlocked since login" marker (only when a vault exists).
    crate::login::write_unlock_marker(credentials_dir)?;

    Ok(SignInOutcome {
        session_path,
        refreshed,
        fleet_summary,
        notes: Vec::new(),
    })
}

/// Store-only half of [`complete_sign_in`]: write `session` for `server` into
/// the [`SessionStore`] and return the store's path and whether a session was
/// replaced. No daemon poke: the daemon's own declared enrollment calls this
/// path ([`exchange_and_store_session`]) and must not poke itself.
pub(crate) fn store_session(
    server: &str,
    session: SessionResponse,
    device_name: String,
    credentials_dir: &std::path::Path,
) -> Result<(std::path::PathBuf, bool)> {
    let now = chrono::Utc::now().timestamp();
    let expires_at = session.expires_in.map(|ttl| now + ttl);

    let session_path = SessionStore::path_in(credentials_dir);
    let refreshed = SessionStore::update(&session_path, |store| {
        let refreshed = store.get(server).is_some();
        store.upsert(SessionEntry {
            server: server.to_owned(),
            access_token: session.access_token,
            refresh_token: session.refresh_token,
            access_token_expires_at: expires_at,
            device_name: Some(device_name),
            kind: Some(crate::login::session::SessionKind::OssApiKey),
        });
        refreshed
    })?;
    Ok((session_path, refreshed))
}

/// POST the API key to the OSS session-exchange endpoint and return the session.
///
/// The key travels only in the `Authorization: ApiKey <key>` header of this one
/// request. Errors never include the key or the response body verbatim.
pub(crate) async fn exchange_api_key_for_session(
    server: &str,
    api_key: &str,
    device_name: &str,
) -> Result<SessionResponse> {
    let base = url::Url::parse(server).with_context(|| format!("server is not a URL: {server}"))?;
    let url = base
        .join("/api/v1/auth/api-key/session")
        .context("build the API-key session URL")?;

    let client = ah_rest_client::trust::client_builder(server)
        .timeout(Duration::from_secs(30))
        .build()
        .context("build the API-key login HTTP client")?;
    let response = client
        .post(url.clone())
        .header(reqwest::header::AUTHORIZATION, format!("ApiKey {api_key}"))
        .json(&serde_json::json!({
            "device_name": device_name,
            "scopes": REQUESTED_SCOPES,
        }))
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;

    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        if status == reqwest::StatusCode::UNAUTHORIZED {
            bail!(
                "the server rejected the API key for {server}: check the server's `api_key` / \
                 `api_key_file` entry (HTTP 401)"
            );
        }
        if let Some(message) = known_exchange_failure(server, &body) {
            bail!("{message} (HTTP {status})");
        }
        bail!(
            "API-key session exchange against {server} failed: HTTP {status}: {}",
            crate::login::oauth_error_summary(&body)
        );
    }
    serde_json::from_slice(&body).context("decode the API-key session response")
}

/// Fixed CLI text for the session exchange's own error codes, or `None` for any
/// other body.
///
/// The server's `message` is free-form prose, so the CLI never echoes it: each
/// code the exchange returns (`api_key_session.rs`) maps to a message written
/// here. Otherwise the operator sees only the error code, and cannot tell that
/// the fix is a flag on the hub. Unknown codes and bodies return `None`, so the
/// caller keeps the redacted [`crate::login::oauth_error_summary`] for them.
pub(crate) fn known_exchange_failure(server: &str, body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    match value.get("error")?.as_str()? {
        "session_signing_unavailable" => Some(format!(
            "the server at {server} cannot issue sessions: it has no session signing key. \
             Start it with `--server-token-key <path>` (or set `AH_JWT_SECRET`)"
        )),
        "session_mint_failed" => Some(format!(
            "the server at {server} could not sign the session tokens; check the server's log"
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::known_exchange_failure;

    const SERVER: &str = "https://hub.example:39030";

    #[test]
    fn session_signing_unavailable_names_the_hub_side_remedy() {
        // The body the server returns for a hub with no session signing key;
        // its prose is deliberately not what the CLI prints.
        let body = br#"{"error":"session_signing_unavailable","message":"this server has no session signing key configured (set AH_JWT_SECRET or start the server with --server-token-key <PATH>); the API-key session exchange is unavailable"}"#;
        let Some(message) = known_exchange_failure(SERVER, body) else {
            panic!("session_signing_unavailable must map to a fixed message");
        };
        assert!(
            message.starts_with("the server at https://hub.example:39030 cannot issue sessions"),
            "{message}"
        );
        assert!(message.contains("--server-token-key <path>"), "{message}");
        assert!(message.contains("AH_JWT_SECRET"), "{message}");
        assert!(!message.contains("this server has no session"), "{message}");
    }

    #[test]
    fn unknown_codes_and_bodies_are_not_echoed() {
        let unknown = br#"{"error":"brand_new_code","message":"attacker-controlled text"}"#;
        assert!(known_exchange_failure(SERVER, unknown).is_none());
        assert!(known_exchange_failure(SERVER, b"<html>proxy error</html>").is_none());
        assert!(known_exchange_failure(SERVER, b"{}").is_none());
    }
}
