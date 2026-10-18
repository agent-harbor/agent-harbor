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
struct SessionResponse {
    access_token: String,
    refresh_token: String,
    #[serde(default)]
    expires_in: Option<i64>,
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

/// POST the API key to the OSS session-exchange endpoint and return the session.
///
/// The key travels only in the `Authorization: ApiKey <key>` header of this one
/// request. Errors never include the key or the response body verbatim.
async fn exchange_api_key_for_session(
    server: &str,
    api_key: &str,
    device_name: &str,
) -> Result<SessionResponse> {
    let base = url::Url::parse(server).with_context(|| format!("server is not a URL: {server}"))?;
    let url = base
        .join("/api/v1/auth/api-key/session")
        .context("build the API-key session URL")?;

    let client = reqwest::Client::builder()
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
        bail!(
            "API-key session exchange against {server} failed: HTTP {status}: {}",
            crate::login::oauth_error_summary(&body)
        );
    }
    serde_json::from_slice(&body).context("decode the API-key session response")
}
