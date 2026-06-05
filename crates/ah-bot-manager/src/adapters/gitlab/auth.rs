// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitLab OAuth + Group Access Token auth machinery.
//!
//! GitLab's auth model is a **hybrid** of two primitives:
//!
//! 1. **OAuth 2.0 with refresh**.  AH stores per-install `client_id`,
//!    `client_secret`, `access_token`, `refresh_token`, and
//!    `expires_at` under the install's metadata JSON.  Access tokens
//!    are typically valid for 2 h and are refreshed ~5 min before
//!    expiry; refresh tokens are rotated on every refresh (a single-
//!    use chain).  OAuth is used for *user-identity* linking (Sign in
//!    with GitLab) and is exercised in M2's onboarding handler;
//!    [`refresh_oauth_token_against`] is the M1-tested core.
//!
//! 2. **Group Access Token (GAT)**.  A long-lived bearer token (no
//!    refresh, ~Owner-level scope on a group) minted by the tenant
//!    admin in the GitLab UI / API and pasted into AH.  All
//!    "service" calls (issue / MR fetches, note posts) use the GAT;
//!    `Authorization: Bearer <gat>`.  Stored under
//!    `install.extra["group_access_token"]`.
//!
//! `RealGitLabApiClient` selects the right token per call:
//!
//! | Call                       | Token source                           |
//! |----------------------------|----------------------------------------|
//! | `refresh_oauth_token`      | `refresh_token` (POST /oauth/token)    |
//! | `fetch_issue` / `_mr` / ... | `group_access_token` (GAT)             |
//! | `post_note` / `post_discussion_note` | `group_access_token` (GAT)   |
//! | `get_user` / `get_project_member`    | `group_access_token` (GAT)   |
//! | `search_issues` / `_mrs`             | `group_access_token` (GAT)   |
//!
//! Only `refresh_oauth_token` reaches for the OAuth refresh token;
//! every other M1 call uses the GAT.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::client::GitLabError;

/// Default URL prefix for GitLab's OAuth endpoints.  Overridden per
/// install via [`crate::OrgInstall::extra`]`["platform_base_url"]`.
pub const DEFAULT_GITLAB_OAUTH_BASE: &str = "https://gitlab.com";

/// Buffer applied to the OAuth `expires_at` window.  Tokens within
/// this many seconds of expiry are treated as expired so refreshes
/// always run with at least this much slack.  Mirrors the GitHub App
/// adapter's 5-minute buffer.
pub const OAUTH_REFRESH_BUFFER_SECS: i64 = 5 * 60;

/// Response from `POST /oauth/token` (refresh-token grant).  Carries
/// the rotated refresh token + the new access token + the absolute
/// expiry (server-issued + Unix-seconds).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitLabRefreshedToken {
    /// New bearer access token (carry on every subsequent
    /// user-context call).
    pub access_token: String,
    /// New refresh token (replaces the old; single-use chain).
    pub refresh_token: String,
    /// Absolute Unix-seconds expiry.  Computed locally as
    /// `now() + expires_in` because GitLab does not return an
    /// `expires_at` field directly.
    pub expires_at: i64,
    /// Seconds-from-now form GitLab returned for telemetry.
    pub expires_in: i64,
}

/// Whether the install's current access token is fresh enough to use
/// without a refresh round-trip.  The buffer applied is
/// [`OAUTH_REFRESH_BUFFER_SECS`].
pub fn token_is_fresh(expires_at: i64, now_unix: i64) -> bool {
    expires_at.saturating_sub(OAUTH_REFRESH_BUFFER_SECS) > now_unix
}

/// Execute a refresh-token grant against `oauth_token_url`.
///
/// `client_id` + `client_secret` are the GitLab OAuth-application
/// credentials.  `refresh_token` is the install's current refresh
/// token (will be rotated on success).  Returns the new
/// `(access_token, refresh_token, expires_at, expires_in)` tuple.
///
/// This function is the M1-tested core of
/// [`super::client::RealGitLabApiClient::refresh_oauth_token`]; tests
/// wiremock the endpoint and drive this directly.
pub async fn refresh_oauth_token_against(
    http: &reqwest::Client,
    oauth_token_url: &str,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> Result<GitLabRefreshedToken, GitLabError> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("refresh_token", refresh_token),
    ];
    let resp = http
        .post(oauth_token_url)
        .header(reqwest::header::ACCEPT, "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|e| GitLabError::Http(e.to_string()))?;
    let status = resp.status();
    let bytes = resp.bytes().await.map_err(|e| GitLabError::Http(e.to_string()))?;
    if !status.is_success() {
        let message: String = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| {
                v.get("error_description")
                    .or_else(|| v.get("error"))
                    .and_then(|m| m.as_str())
                    .map(String::from)
            })
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
        return Err(GitLabError::Api {
            status: status.as_u16(),
            message,
        });
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| GitLabError::Http(format!("non-JSON refresh response: {e}")))?;
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| GitLabError::Http("refresh response missing access_token".into()))?
        .to_string();
    let new_refresh = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .ok_or_else(|| GitLabError::Http("refresh response missing refresh_token".into()))?
        .to_string();
    let expires_in = value.get("expires_in").and_then(Value::as_i64).unwrap_or(2 * 60 * 60);
    let expires_at = Utc::now().timestamp() + expires_in;
    Ok(GitLabRefreshedToken {
        access_token,
        refresh_token: new_refresh,
        expires_at,
        expires_in,
    })
}
