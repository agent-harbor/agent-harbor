// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code OAuth credential validation and refresh.
//!
//! Claude Code stores OAuth credentials in `claudeAiOauth`.  This module owns
//! the launch-readiness rules for that object so health checks and launchers do
//! not drift on token shape, expiry units, or the proactive refresh window.

use chrono::{DateTime, Utc};
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncReadExt as _;

/// Claude Code's OAuth token endpoint.
///
/// See: https://docs.anthropic.com/en/docs/build-with-claude/claude-code/oauth
pub const CLAUDE_OAUTH_TOKEN_URL: &str = "https://platform.claude.com/v1/oauth/token";

/// OAuth credentials inside this window must be refreshed before launch.
pub const CLAUDE_OAUTH_REFRESH_BUFFER_SECS: i64 = 300;

/// The OAuth client id Claude Code refreshes its claude.ai login with
/// (Claude Code 2.1.300's production `CLIENT_ID`; it sends it in every
/// refresh grant unless `CLAUDE_CODE_OAUTH_CLIENT_ID` overrides it).
pub const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
/// The scopes Claude Code requests when a login records none.
pub const CLAUDE_OAUTH_SCOPES: &str =
    "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload";
/// The `User-Agent` of a refresh grant.
pub const CLAUDE_OAUTH_USER_AGENT: &str = "claude-code/2.1.0";
/// Claude's refusal codes for a host that is not a trusted device of the
/// account (Claude Code 2.1.322: `require_trusted_devices`). Agent Harbor
/// enrolls no trusted device, so these are a distinct failure, never an
/// expired login (Claude-Code-Web.md § Passkeys and trusted devices).
pub const TRUSTED_DEVICE_REFUSALS: [&str; 2] = ["untrusted_device", "no_device_proof"];

/// The trusted-device refusal an answer body carries, if any: any JSON string
/// value (at most four levels deep) or the whole plain-text body equal to a
/// code of [`TRUSTED_DEVICE_REFUSALS`]. The wire shape of the refusal is not
/// verified live, so no field is assumed; a message that merely mentions a
/// code does not count. `ah-claude-cloud` applies the same rule.
pub fn trusted_device_refusal(body: &[u8]) -> Option<&'static str> {
    fn find(value: &Value, depth: u8) -> Option<&'static str> {
        match value {
            Value::String(text) => {
                TRUSTED_DEVICE_REFUSALS.iter().copied().find(|code| text.trim() == *code)
            }
            Value::Object(map) if depth > 0 => map.values().find_map(|v| find(v, depth - 1)),
            Value::Array(items) if depth > 0 => items.iter().find_map(|v| find(v, depth - 1)),
            _ => None,
        }
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(value) => find(&value, 4),
        Err(_) => {
            let text = std::str::from_utf8(body).ok()?.trim();
            TRUSTED_DEVICE_REFUSALS.iter().copied().find(|code| text == *code)
        }
    }
}

const DEFAULT_REFRESH_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_REFRESH_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_CREDENTIAL_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ACCESS_TOKEN_LIFETIME_SECS: u64 = 366 * 24 * 60 * 60;
const MAX_REFRESH_TOKEN_LIFETIME_SECS: u64 = 10 * 366 * 24 * 60 * 60;
const MAX_OAUTH_SCOPE_COUNT: usize = 64;
const MAX_OAUTH_SCOPE_BYTES: usize = 256;

/// Endpoint and timeout used for Claude OAuth refresh validation.
#[derive(Debug, Clone)]
pub struct ClaudeOAuthRefreshConfig {
    token_url: reqwest::Url,
    request_timeout: Duration,
    connect_timeout: Duration,
    max_response_bytes: usize,
}

impl Default for ClaudeOAuthRefreshConfig {
    fn default() -> Self {
        Self {
            token_url: reqwest::Url::parse(CLAUDE_OAUTH_TOKEN_URL)
                .expect("the pinned Claude OAuth endpoint must be a valid URL"),
            request_timeout: DEFAULT_REFRESH_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            max_response_bytes: MAX_REFRESH_RESPONSE_BYTES,
        }
    }
}

impl ClaudeOAuthRefreshConfig {
    /// Construct an OAuth configuration for the pinned provider or a loopback test server.
    ///
    /// Production callers should use [`Default`]. The only alternative accepted
    /// here is an IP loopback endpoint with the provider's exact token path, so
    /// no runtime or credential input can redirect a refresh token to an
    /// arbitrary host.
    #[doc(hidden)]
    pub fn for_allowlisted_endpoint(
        token_url: &str,
        request_timeout: Duration,
    ) -> Result<Self, ClaudeCredentialError> {
        let token_url = validated_token_url(token_url)?;
        Ok(Self {
            token_url,
            request_timeout,
            connect_timeout: request_timeout.min(DEFAULT_CONNECT_TIMEOUT),
            max_response_bytes: MAX_REFRESH_RESPONSE_BYTES,
        })
    }

    #[cfg(test)]
    fn with_response_limit(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }
}

/// Locally observable state of a Claude OAuth credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeOAuthState {
    /// The access token is outside the pre-launch refresh window, or carries no
    /// expiry metadata that can be evaluated locally.
    Current,
    /// The access token is expired or close enough to expiry that launch must
    /// refresh it first.
    RefreshRequired,
}

/// Secret-free assessment of a Claude OAuth credential payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeOAuthAssessment {
    /// Whether launch can use the current access token or must refresh it.
    pub state: ClaudeOAuthState,
    /// Parsed provider expiry, when the payload supplied one.
    pub expires_at: Option<DateTime<Utc>>,
}

/// Stable category for a credential validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeCredentialErrorKind {
    /// The credential payload is malformed or lacks required auth material.
    Invalid,
    /// The access token needs refresh and no usable refresh credential remains.
    Expired,
    /// Validation could not complete because of a provider or local I/O error.
    Verification,
}

/// A secret-free Claude credential validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCredentialError {
    kind: ClaudeCredentialErrorKind,
    provider_attempted: bool,
    message: String,
}

impl ClaudeCredentialError {
    fn local(kind: ClaudeCredentialErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            provider_attempted: false,
            message: message.into(),
        }
    }

    fn provider(kind: ClaudeCredentialErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            provider_attempted: true,
            message: message.into(),
        }
    }

    /// Return the stable failure category without exposing credential data.
    pub fn kind(&self) -> ClaudeCredentialErrorKind {
        self.kind
    }

    /// Return whether a provider request was attempted before the failure.
    pub fn provider_attempted(&self) -> bool {
        self.provider_attempted
    }
}

impl std::fmt::Display for ClaudeCredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ClaudeCredentialError {}

/// Result of validating and, when required, refreshing Claude OAuth.
///
/// This type intentionally does not implement `Debug`: a refreshed result owns
/// the new secret-bearing credential payload.
pub struct ClaudeOAuthValidation {
    expires_at: Option<DateTime<Utc>>,
    refreshed_credentials: Option<Value>,
}

impl ClaudeOAuthValidation {
    /// Parsed expiry after validation or refresh.
    pub fn expires_at(&self) -> Option<DateTime<Utc>> {
        self.expires_at
    }

    /// A successful refresh is a provider API verification; a current local
    /// access token with no provider call is not.
    pub fn provider_verified(&self) -> bool {
        self.refreshed_credentials.is_some()
    }

    /// Consume the result and return a refreshed payload when one was issued.
    pub fn into_refreshed_credentials(self) -> Option<Value> {
        self.refreshed_credentials
    }
}

/// Assess the `claudeAiOauth` object without making a provider request.
///
/// `Ok(None)` means the payload does not contain a Claude OAuth object.  An
/// object that is present but malformed is always an error.
pub fn assess_claude_oauth(
    credentials: &Value,
    now: DateTime<Utc>,
) -> Result<Option<ClaudeOAuthAssessment>, ClaudeCredentialError> {
    let Some(oauth_value) = credentials.get("claudeAiOauth") else {
        return Ok(None);
    };
    let oauth = oauth_value.as_object().ok_or_else(|| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Invalid,
            "Claude OAuth credential field claudeAiOauth must be an object",
        )
    })?;

    required_nonempty_string(oauth, "accessToken", "claudeAiOauth.accessToken")?;

    let expires_at = optional_credential_timestamp(
        oauth,
        "expiresAt",
        "expires_at",
        "Claude OAuth access-token expiry",
    )?;
    let refresh_token_expires_at = optional_credential_timestamp(
        oauth,
        "refreshTokenExpiresAt",
        "refresh_token_expires_at",
        "Claude OAuth refresh-token expiry",
    )?;

    let state = if expires_at
        .is_some_and(|expires_at| expires_at.timestamp() <= refresh_deadline(now))
    {
        required_nonempty_string(oauth, "refreshToken", "claudeAiOauth.refreshToken").map_err(
            |_| {
                ClaudeCredentialError::local(
                    ClaudeCredentialErrorKind::Expired,
                    "Claude OAuth access token is expired or near expiry and has no usable refresh token",
                )
            },
        )?;
        if refresh_token_expires_at.is_some_and(|expires_at| expires_at <= now) {
            return Err(ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Expired,
                "Claude OAuth access and refresh tokens are expired",
            ));
        }
        ClaudeOAuthState::RefreshRequired
    } else {
        ClaudeOAuthState::Current
    };

    Ok(Some(ClaudeOAuthAssessment { state, expires_at }))
}

/// Validate Claude OAuth and refresh credentials that are not launch-ready.
///
/// A current access token is validated locally and returns no replacement
/// payload.  A refresh-required token must receive a successful, well-formed
/// response from the provider before this function succeeds.
pub async fn validate_or_refresh_claude_oauth(
    credentials: &Value,
    now: DateTime<Utc>,
    config: &ClaudeOAuthRefreshConfig,
) -> Result<Option<ClaudeOAuthValidation>, ClaudeCredentialError> {
    let Some(assessment) = assess_claude_oauth(credentials, now)? else {
        return Ok(None);
    };
    if assessment.state == ClaudeOAuthState::Current {
        return Ok(Some(ClaudeOAuthValidation {
            expires_at: assessment.expires_at,
            refreshed_credentials: None,
        }));
    }

    let oauth = credentials
        .get("claudeAiOauth")
        .and_then(Value::as_object)
        .expect("assessment guarantees a Claude OAuth object");
    let refresh_token =
        required_nonempty_string(oauth, "refreshToken", "claudeAiOauth.refreshToken")?;
    let scope = refresh_scope(oauth)?;
    let response = refresh_claude_oauth_token(refresh_token, &scope, config).await?;
    let expires_at = checked_refreshed_expiry(now, response.expires_in)?;
    let refresh_token_expires_at = response
        .refresh_token_expires_in
        .map(|expires_in| checked_refresh_token_expiry(now, expires_in))
        .transpose()?;

    let mut refreshed_credentials = credentials.clone();
    let refreshed_oauth = refreshed_credentials
        .get_mut("claudeAiOauth")
        .and_then(Value::as_object_mut)
        .expect("assessment guarantees a mutable Claude OAuth object");
    refreshed_oauth.insert(
        "accessToken".to_string(),
        Value::String(response.access_token.trim().to_string()),
    );
    let refresh_token_rotated = response.refresh_token.is_some();
    if let Some(refresh_token) = response.refresh_token {
        refreshed_oauth.insert(
            "refreshToken".to_string(),
            Value::String(refresh_token.trim().to_string()),
        );
    }
    let expires_at_millis = expires_at.timestamp_millis();
    refreshed_oauth.insert(
        "expiresAt".to_string(),
        Value::Number(expires_at_millis.into()),
    );
    refreshed_oauth.remove("expires_at");
    if let Some(refresh_token_expires_at) = refresh_token_expires_at {
        refreshed_oauth.insert(
            "refreshTokenExpiresAt".to_string(),
            Value::Number(refresh_token_expires_at.timestamp_millis().into()),
        );
    } else if refresh_token_rotated {
        // Expiry metadata attached to the prior refresh token must not be
        // carried over to a rotated token when the provider omits a new bound.
        refreshed_oauth.remove("refreshTokenExpiresAt");
        refreshed_oauth.remove("refresh_token_expires_at");
    }
    if let Some(scope) = response.scope {
        let scopes = parse_response_scope(&scope);
        refreshed_oauth.insert(
            "scopes".to_string(),
            Value::Array(scopes.into_iter().map(Value::String).collect()),
        );
    }

    Ok(Some(ClaudeOAuthValidation {
        expires_at: Some(expires_at),
        refreshed_credentials: Some(refreshed_credentials),
    }))
}

/// Validate a plaintext Claude credential file and atomically persist a refresh.
///
/// The transaction is serialized with an advisory lock next to the canonical
/// credential target. After acquiring the lock it re-reads the file, preventing
/// two concurrent launch preflights from both exchanging the same rotating
/// refresh token. Symlinked session credentials update their canonical target
/// without replacing the symlink.
pub async fn refresh_claude_oauth_file_if_required(
    credential_path: &Path,
    config: &ClaudeOAuthRefreshConfig,
) -> Result<bool, ClaudeCredentialError> {
    let target = canonical_credential_target(credential_path).await?;
    let _lock = acquire_refresh_lock(&target).await?;
    let credentials = read_bounded_credential_file(&target).await?;
    let validation = validate_or_refresh_claude_oauth(&credentials, Utc::now(), config)
        .await?
        .ok_or_else(|| {
            ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Invalid,
                "Credential file does not contain Claude OAuth credentials",
            )
        })?;
    let Some(refreshed) = validation.into_refreshed_credentials() else {
        return Ok(false);
    };
    let serialized = serde_json::to_vec(&refreshed).map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Failed to serialize refreshed Claude OAuth credentials",
        )
    })?;
    atomic_write_owner_only(&target, &serialized).await?;
    Ok(true)
}

fn refresh_deadline(now: DateTime<Utc>) -> i64 {
    now.timestamp().saturating_add(CLAUDE_OAUTH_REFRESH_BUFFER_SECS)
}

fn required_nonempty_string<'a>(
    object: &'a Map<String, Value>,
    field: &str,
    display_path: &str,
) -> Result<&'a str, ClaudeCredentialError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Invalid,
                format!("Missing or invalid required credential field {display_path}"),
            )
        })
}

fn optional_credential_timestamp(
    object: &Map<String, Value>,
    camel_field: &str,
    snake_field: &str,
    display_name: &str,
) -> Result<Option<DateTime<Utc>>, ClaudeCredentialError> {
    let camel_value = object.get(camel_field);
    let snake_value = object.get(snake_field);
    if camel_value.is_some() && snake_value.is_some() {
        return Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Invalid,
            format!("{display_name} must not use both {camel_field} and {snake_field}"),
        ));
    }
    camel_value
        .or(snake_value)
        .map(|value| {
            parse_credential_timestamp(value).ok_or_else(|| {
                ClaudeCredentialError::local(
                    ClaudeCredentialErrorKind::Invalid,
                    format!("{display_name} must be a bounded epoch timestamp or RFC 3339 string"),
                )
            })
        })
        .transpose()
}

fn refresh_scope(oauth: &Map<String, Value>) -> Result<String, ClaudeCredentialError> {
    let Some(scopes) = oauth.get("scopes") else {
        return Ok(CLAUDE_OAUTH_SCOPES.to_string());
    };
    let scopes = scopes.as_array().ok_or_else(|| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Invalid,
            "Claude OAuth credential scopes must be an array of valid scope strings",
        )
    })?;
    if scopes.is_empty() {
        return Ok(CLAUDE_OAUTH_SCOPES.to_string());
    }
    if scopes.len() > MAX_OAUTH_SCOPE_COUNT {
        return Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Invalid,
            "Claude OAuth credential contains too many scopes",
        ));
    }

    let mut validated = Vec::with_capacity(scopes.len());
    for scope in scopes {
        let scope = scope.as_str().map(str::trim).filter(|scope| {
            !scope.is_empty()
                && scope.len() <= MAX_OAUTH_SCOPE_BYTES
                && scope.bytes().all(|byte| {
                    byte == b'!' || (b'#'..=b'[').contains(&byte) || (b']'..=b'~').contains(&byte)
                })
        });
        let Some(scope) = scope else {
            return Err(ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Invalid,
                "Claude OAuth credential scopes must be an array of valid scope strings",
            ));
        };
        validated.push(scope);
    }
    Ok(validated.join(" "))
}

/// The `scope` a refresh grant of `credentials` (a stored login holding
/// `claudeAiOauth`) requests: its recorded `scopes`, else Claude Code's
/// default set. `None` when the login is absent or its scopes are invalid.
pub fn refresh_scope_of(credentials: &Value) -> Option<String> {
    refresh_scope(credentials.get("claudeAiOauth")?.as_object()?).ok()
}

/// When the access token of `credentials` (a stored login holding
/// `claudeAiOauth`) expires (`expiresAt`, in milliseconds or seconds), if it
/// records it.
pub fn access_expires_at_of(credentials: &Value) -> Option<DateTime<Utc>> {
    let oauth = credentials.get("claudeAiOauth")?.as_object()?;
    optional_credential_timestamp(
        oauth,
        "expiresAt",
        "expires_at",
        "Claude OAuth access-token expiry",
    )
    .ok()
    .flatten()
}

/// The scopes of a token answer's `scope` field, as Claude Code stores them
/// (space-separated, RFC 6749 §3.3).
pub fn parse_response_scope(scope: &str) -> Vec<String> {
    scope.split_ascii_whitespace().map(str::to_string).collect()
}

fn parse_credential_timestamp(value: &Value) -> Option<DateTime<Utc>> {
    let timestamp = match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|value| i64::try_from(value).ok()))?,
        Value::String(value) => {
            let value = value.trim();
            if value.is_empty() {
                return None;
            }
            if let Ok(timestamp) = value.parse::<i64>() {
                timestamp
            } else {
                return DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|timestamp| timestamp.with_timezone(&Utc));
            }
        }
        _ => return None,
    };

    // Values past year 2286 in seconds are almost certainly millisecond epochs;
    // Claude Code currently persists `expiresAt` in milliseconds.
    if timestamp.unsigned_abs() > 10_000_000_000 {
        DateTime::from_timestamp_millis(timestamp)
    } else {
        DateTime::from_timestamp(timestamp, 0)
    }
}

#[derive(Deserialize)]
struct ClaudeOAuthRefreshResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
    refresh_token_expires_in: Option<u64>,
    scope: Option<String>,
}

async fn refresh_claude_oauth_token(
    refresh_token: &str,
    scope: &str,
    config: &ClaudeOAuthRefreshConfig,
) -> Result<ClaudeOAuthRefreshResponse, ClaudeCredentialError> {
    let body = serde_json::json!({
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": CLAUDE_OAUTH_CLIENT_ID,
        "scope": scope,
    });
    let client = reqwest::Client::builder()
        .user_agent(CLAUDE_OAUTH_USER_AGENT)
        .connect_timeout(config.connect_timeout)
        .timeout(config.request_timeout)
        // 307 and 308 redirects preserve the secret-bearing POST body.  Never
        // forward it away from the configured provider endpoint.
        // https://www.rfc-editor.org/rfc/rfc9110#section-15.4.8
        // https://www.rfc-editor.org/rfc/rfc9110#section-15.4.9
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Verification,
                "Failed to build Claude OAuth refresh client",
            )
        })?;
    let response = client
        .post(config.token_url.clone())
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|_| {
            ClaudeCredentialError::provider(
                ClaudeCredentialErrorKind::Verification,
                "Claude OAuth refresh request failed",
            )
        })?;

    let status = response.status();
    if !status.is_success() {
        let kind = if matches!(
            status,
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            ClaudeCredentialErrorKind::Expired
        } else {
            ClaudeCredentialErrorKind::Verification
        };
        return Err(ClaudeCredentialError::provider(
            kind,
            format!("Claude OAuth refresh failed with HTTP {}", status.as_u16()),
        ));
    }

    if response
        .content_length()
        .is_some_and(|length| length > config.max_response_bytes as u64)
    {
        return Err(ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh response exceeded the size limit",
        ));
    }
    let mut response = response;
    let mut bytes = Vec::with_capacity(
        response
            .content_length()
            .unwrap_or_default()
            .min(config.max_response_bytes as u64) as usize,
    );
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Failed to read Claude OAuth refresh response",
        )
    })? {
        if bytes.len().saturating_add(chunk.len()) > config.max_response_bytes {
            return Err(ClaudeCredentialError::provider(
                ClaudeCredentialErrorKind::Verification,
                "Claude OAuth refresh response exceeded the size limit",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    let response = serde_json::from_slice::<ClaudeOAuthRefreshResponse>(&bytes).map_err(|_| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid response",
        )
    })?;
    if response.access_token.trim().is_empty() || response.expires_in == 0 {
        return Err(ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an unusable response",
        ));
    }
    if response.refresh_token.as_deref().is_some_and(|token| token.trim().is_empty()) {
        return Err(ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an unusable response",
        ));
    }

    Ok(response)
}

fn checked_refreshed_expiry(
    now: DateTime<Utc>,
    expires_in: u64,
) -> Result<DateTime<Utc>, ClaudeCredentialError> {
    if expires_in <= CLAUDE_OAUTH_REFRESH_BUFFER_SECS as u64
        || expires_in > MAX_ACCESS_TOKEN_LIFETIME_SECS
    {
        return Err(ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an expiry inside the launch safety window",
        ));
    }
    let expires_in = i64::try_from(expires_in).map_err(|_| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid expiry",
        )
    })?;
    now.checked_add_signed(chrono::Duration::seconds(expires_in)).ok_or_else(|| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid expiry",
        )
    })
}

fn checked_refresh_token_expiry(
    now: DateTime<Utc>,
    expires_in: u64,
) -> Result<DateTime<Utc>, ClaudeCredentialError> {
    if expires_in == 0 || expires_in > MAX_REFRESH_TOKEN_LIFETIME_SECS {
        return Err(ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid refresh-token expiry",
        ));
    }
    let expires_in = i64::try_from(expires_in).map_err(|_| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid refresh-token expiry",
        )
    })?;
    now.checked_add_signed(chrono::Duration::seconds(expires_in)).ok_or_else(|| {
        ClaudeCredentialError::provider(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth refresh returned an invalid refresh-token expiry",
        )
    })
}

fn validated_token_url(token_url: &str) -> Result<reqwest::Url, ClaudeCredentialError> {
    let url = reqwest::Url::parse(token_url).map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth token endpoint is invalid",
        )
    })?;
    let pinned = reqwest::Url::parse(CLAUDE_OAUTH_TOKEN_URL)
        .expect("the pinned Claude OAuth endpoint must be a valid URL");
    if url == pinned {
        return Ok(url);
    }

    let loopback = url
        .host_str()
        .and_then(|host| host.parse::<std::net::IpAddr>().ok())
        .is_some_and(|address| address.is_loopback());
    let exact_test_shape = loopback
        && matches!(url.scheme(), "http" | "https")
        && url.path() == "/v1/oauth/token"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    if exact_test_shape {
        Ok(url)
    } else {
        Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth token endpoint is not allowlisted",
        ))
    }
}

async fn canonical_credential_target(path: &Path) -> Result<PathBuf, ClaudeCredentialError> {
    let target = tokio::fs::canonicalize(path).await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot resolve Claude OAuth credential file",
        )
    })?;
    let metadata = tokio::fs::metadata(&target).await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot inspect Claude OAuth credential file",
        )
    })?;
    if !metadata.is_file() {
        return Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth credential path is not a regular file",
        ));
    }
    Ok(target)
}

async fn acquire_refresh_lock(
    target: &Path,
) -> Result<crate::storage::CredentialFileLock, ClaudeCredentialError> {
    crate::storage::lock_credential_file(target).await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot lock Claude OAuth credential file",
        )
    })
}

async fn read_bounded_credential_file(path: &Path) -> Result<Value, ClaudeCredentialError> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let file = options.open(path).await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot read Claude OAuth credential file",
        )
    })?;
    let metadata = file.metadata().await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot inspect Claude OAuth credential file",
        )
    })?;
    if metadata.len() > MAX_CREDENTIAL_FILE_BYTES {
        return Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth credential file exceeded the size limit",
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_CREDENTIAL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| {
            ClaudeCredentialError::local(
                ClaudeCredentialErrorKind::Verification,
                "Cannot read Claude OAuth credential file",
            )
        })?;
    if bytes.len() as u64 > MAX_CREDENTIAL_FILE_BYTES {
        return Err(ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Claude OAuth credential file exceeded the size limit",
        ));
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Invalid,
            "Claude OAuth credential file does not contain valid JSON",
        )
    })
}

async fn atomic_write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), ClaudeCredentialError> {
    crate::storage::atomic_write_private_file(path, bytes).await.map_err(|_| {
        ClaudeCredentialError::local(
            ClaudeCredentialErrorKind::Verification,
            "Cannot atomically persist refreshed Claude OAuth credentials",
        )
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn trusted_device_refusals_are_recognised_in_any_field() {
        for body in [
            r#"{"error":"untrusted_device"}"#,
            r#"{"error":{"type":"permission_error","code":"no_device_proof"}}"#,
            r#"{"type":"error","error":{"details":{"error_code":"untrusted_device"}}}"#,
            r#"{"errors":[{"code":"no_device_proof"}]}"#,
            "untrusted_device",
        ] {
            assert!(trusted_device_refusal(body.as_bytes()).is_some(), "{body}");
        }
        for body in [
            r#"{"error":"invalid_grant"}"#,
            r#"{"error":{"message":"see untrusted_device docs"}}"#,
            r#"{"a":{"b":{"c":{"d":{"e":"untrusted_device"}}}}}"#,
            "",
            "not json untrusted_device",
        ] {
            assert_eq!(trusted_device_refusal(body.as_bytes()), None, "{body}");
        }
    }

    use super::*;
    use crate::test_utils::TestLog;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-09-15T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn refresh_config(server: &MockServer) -> ClaudeOAuthRefreshConfig {
        ClaudeOAuthRefreshConfig::for_allowlisted_endpoint(
            &format!("{}/v1/oauth/token", server.uri()),
            Duration::from_secs(5),
        )
        .expect("wiremock endpoint must be loopback-allowlisted")
    }

    #[test]
    fn assessment_distinguishes_current_and_unrefreshable_expired_oauth() {
        let log = TestLog::new("claude_oauth_assessment");
        let now = fixed_now();
        let future = now.timestamp_millis() + 3_600_000;
        let current = serde_json::json!({
            "claudeAiOauth": {"accessToken": "current-secret", "expiresAt": future}
        });
        let assessment = assess_claude_oauth(&current, now).unwrap().unwrap();
        assert_eq!(assessment.state, ClaudeOAuthState::Current);

        let expired = serde_json::json!({
            "claudeAiOauth": {"accessToken": "expired-secret", "expiresAt": 1_000_000}
        });
        let error = assess_claude_oauth(&expired, now).unwrap_err();
        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Expired);
        assert!(!error.provider_attempted());
        assert!(!error.to_string().contains("expired-secret"));
        log.append("current credential accepted; expired access-only credential rejected locally");
    }

    #[test]
    fn assessment_obeys_refresh_boundary_and_timestamp_encodings() {
        let log = TestLog::new("claude_oauth_timestamp_boundaries");
        let now = fixed_now();
        let boundary = now + chrono::Duration::seconds(CLAUDE_OAUTH_REFRESH_BUFFER_SECS);
        let after_boundary = boundary + chrono::Duration::seconds(1);

        for expires_at in [
            Value::Number(boundary.timestamp().into()),
            Value::Number(boundary.timestamp_millis().into()),
            Value::String(boundary.to_rfc3339()),
        ] {
            let credentials = serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "boundary-access-secret",
                    "refreshToken": "boundary-refresh-secret",
                    "expiresAt": expires_at
                }
            });
            let assessment = assess_claude_oauth(&credentials, now).unwrap().unwrap();
            assert_eq!(assessment.state, ClaudeOAuthState::RefreshRequired);
        }

        let current = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "current-access-secret",
                "expiresAt": after_boundary.timestamp_millis()
            }
        });
        let assessment = assess_claude_oauth(&current, now).unwrap().unwrap();
        assert_eq!(assessment.state, ClaudeOAuthState::Current);

        for invalid_timestamp in [
            Value::Number(u64::MAX.into()),
            Value::Number(i64::MAX.into()),
            Value::String(i64::MAX.to_string()),
        ] {
            let credentials = serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "bounded-timestamp-secret",
                    "expiresAt": invalid_timestamp
                }
            });
            let error = assess_claude_oauth(&credentials, now)
                .expect_err("out-of-range timestamps must fail closed");
            assert_eq!(error.kind(), ClaudeCredentialErrorKind::Invalid);
            assert!(!error.to_string().contains("bounded-timestamp-secret"));
        }
        log.append("seconds, milliseconds, and RFC3339 expiries obeyed the exact refresh boundary");
    }

    #[test]
    fn refresh_endpoint_rejects_non_allowlisted_hosts() {
        let log = TestLog::new("claude_oauth_endpoint_allowlist");
        let error = ClaudeOAuthRefreshConfig::for_allowlisted_endpoint(
            "https://example.invalid/v1/oauth/token",
            Duration::from_secs(1),
        )
        .unwrap_err();

        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Verification);
        assert!(!error.provider_attempted());
        assert!(error.to_string().contains("not allowlisted"));
        log.append("non-provider, non-loopback refresh endpoint rejected before network access");
    }

    #[tokio::test]
    async fn refresh_preserves_payload_and_returns_provider_verified_credentials() {
        let log = TestLog::new("claude_oauth_refresh_preserves_payload");
        let server = MockServer::start().await;
        let refresh_token = "refresh-request-secret";
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .and(body_json(serde_json::json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
                "client_id": CLAUDE_OAUTH_CLIENT_ID,
                "scope": CLAUDE_OAUTH_SCOPES,
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "fresh-access-secret",
                "refresh_token": "fresh-refresh-secret",
                "expires_in": 28_800
            })))
            .expect(1)
            .mount(&server)
            .await;
        let credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "expired-access-secret",
                "refreshToken": refresh_token,
                "expiresAt": 1_000_000,
                "refreshTokenExpiresAt": 4_102_444_800_000_u64,
                "subscriptionType": "max"
            },
            "mcpOAuth": {"server": {"clientSecret": "preserved-mcp-secret"}}
        });

        let validation =
            validate_or_refresh_claude_oauth(&credentials, fixed_now(), &refresh_config(&server))
                .await
                .unwrap()
                .unwrap();
        assert!(validation.provider_verified());
        let expires_at = validation.expires_at().unwrap();
        assert_eq!(expires_at, fixed_now() + chrono::Duration::hours(8));
        let refreshed = validation.into_refreshed_credentials().unwrap();
        assert_eq!(
            refreshed["claudeAiOauth"]["accessToken"],
            "fresh-access-secret"
        );
        assert_eq!(
            refreshed["claudeAiOauth"]["refreshToken"],
            "fresh-refresh-secret"
        );
        assert!(
            refreshed["claudeAiOauth"]["refreshTokenExpiresAt"].is_null(),
            "rotation without a replacement lifetime must discard the old token's expiry"
        );
        assert_eq!(refreshed["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(
            refreshed["mcpOAuth"]["server"]["clientSecret"],
            "preserved-mcp-secret"
        );
        log.append("provider refresh rotated both tokens and preserved unrelated payload fields");
    }

    #[tokio::test]
    async fn rejected_refresh_never_includes_request_or_response_secrets_in_error() {
        let log = TestLog::new("claude_oauth_refresh_redaction");
        let server = MockServer::start().await;
        let response_secret = "provider-response-secret";
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": response_secret
            })))
            .expect(1)
            .mount(&server)
            .await;
        let request_secret = "rejected-refresh-secret";
        let credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "expired-access-secret",
                "refreshToken": request_secret,
                "expiresAt": 1_000_000
            }
        });

        let error =
            validate_or_refresh_claude_oauth(&credentials, fixed_now(), &refresh_config(&server))
                .await
                .err()
                .expect("provider rejection must fail validation");
        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Expired);
        assert!(error.provider_attempted());
        let rendered = error.to_string();
        assert!(rendered.contains("HTTP 401"));
        for secret in [request_secret, response_secret, "expired-access-secret"] {
            assert!(!rendered.contains(secret), "error exposed {secret}");
        }
        log.append("provider rejection remained secret-free");
    }

    #[tokio::test]
    async fn refresh_rejects_oversized_provider_response() {
        let log = TestLog::new("claude_oauth_refresh_response_limit");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 256]))
            .expect(1)
            .mount(&server)
            .await;
        let credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "expired-access-secret",
                "refreshToken": "bounded-refresh-secret",
                "expiresAt": 1_000_000
            }
        });
        let config = refresh_config(&server).with_response_limit(64);

        let error = validate_or_refresh_claude_oauth(&credentials, fixed_now(), &config)
            .await
            .err()
            .expect("oversized response must fail validation");
        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Verification);
        assert!(error.provider_attempted());
        assert!(error.to_string().contains("size limit"));
        assert!(!error.to_string().contains("bounded-refresh-secret"));
        log.append("oversized provider response was rejected without exposing refresh material");
    }

    #[tokio::test]
    async fn refresh_rejects_zero_refresh_token_lifetime() {
        let log = TestLog::new("claude_oauth_refresh_token_expiry");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "fresh-access-secret",
                "refresh_token": "fresh-refresh-secret",
                "expires_in": 28_800,
                "refresh_token_expires_in": 0
            })))
            .expect(1)
            .mount(&server)
            .await;
        let credentials = serde_json::json!({
            "claudeAiOauth": {
                "accessToken": "expired-access-secret",
                "refreshToken": "old-refresh-secret",
                "expiresAt": 1_000_000
            }
        });

        let error =
            validate_or_refresh_claude_oauth(&credentials, fixed_now(), &refresh_config(&server))
                .await
                .err()
                .expect("an already-expired rotated refresh token must fail validation");
        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Verification);
        assert!(error.provider_attempted());
        assert!(error.to_string().contains("refresh-token expiry"));
        log.append("zero provider refresh-token lifetime was rejected");
    }

    #[tokio::test]
    async fn concurrent_refreshes_exchange_a_rotating_token_once() {
        let log = TestLog::new("claude_oauth_concurrent_refresh");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "concurrent-fresh-access",
                "refresh_token": "concurrent-rotated-refresh",
                "expires_in": 28_800
            })))
            .expect(1)
            .mount(&server)
            .await;

        let directory = tempfile::TempDir::new().expect("create credential directory");
        let path = directory.path().join(".credentials.json");
        tokio::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "concurrent-expired-access",
                    "refreshToken": "concurrent-old-refresh",
                    "expiresAt": 1_000_000
                }
            }))
            .expect("serialize credentials"),
        )
        .await
        .expect("write credentials");
        let config = refresh_config(&server);

        let first = refresh_claude_oauth_file_if_required(&path, &config);
        let second = refresh_claude_oauth_file_if_required(&path, &config);
        let (first, second) = tokio::join!(first, second);
        let outcomes = [
            first.expect("first refresh"),
            second.expect("second refresh"),
        ];

        assert_eq!(outcomes.iter().filter(|refreshed| **refreshed).count(), 1);
        let persisted: Value = serde_json::from_slice(
            &tokio::fs::read(&path).await.expect("read refreshed credentials"),
        )
        .expect("parse refreshed credentials");
        assert_eq!(
            persisted["claudeAiOauth"]["refreshToken"],
            "concurrent-rotated-refresh"
        );
        log.append("two refreshers serialized; the rotating token was exchanged once");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_refresh_updates_private_target_without_replacing_link() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let log = TestLog::new("claude_oauth_symlink_private_refresh");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "symlink-fresh-access",
                "expires_in": 28_800
            })))
            .expect(1)
            .mount(&server)
            .await;

        let directory = tempfile::TempDir::new().expect("create credential directory");
        let target = directory.path().join("canonical-credentials.json");
        let link = directory.path().join("projected-credentials.json");
        tokio::fs::write(
            &target,
            serde_json::to_vec(&serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": "symlink-expired-access",
                    "refreshToken": "symlink-refresh",
                    "expiresAt": 1_000_000
                },
                "preserved": {"value": true}
            }))
            .expect("serialize credentials"),
        )
        .await
        .expect("write target credentials");
        tokio::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
            .await
            .expect("broaden target mode for regression setup");
        symlink(&target, &link).expect("create credential symlink");

        assert!(
            refresh_claude_oauth_file_if_required(&link, &refresh_config(&server))
                .await
                .expect("refresh symlinked credentials")
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("inspect credential link")
                .file_type()
                .is_symlink(),
            "refresh must preserve the projection symlink"
        );
        let metadata = std::fs::metadata(&target).expect("inspect refreshed target");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let persisted: Value =
            serde_json::from_slice(&tokio::fs::read(&target).await.expect("read refreshed target"))
                .expect("parse refreshed target");
        assert_eq!(
            persisted["claudeAiOauth"]["accessToken"],
            "symlink-fresh-access"
        );
        assert_eq!(persisted["preserved"]["value"], true);
        log.append("symlink preserved; canonical target atomically replaced with mode 0600");
    }

    #[tokio::test]
    async fn refresh_rejects_oversized_credential_file_before_network_access() {
        let log = TestLog::new("claude_oauth_credential_file_limit");
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/oauth/token"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        let directory = tempfile::TempDir::new().expect("create credential directory");
        let path = directory.path().join(".credentials.json");
        tokio::fs::write(&path, vec![b'x'; MAX_CREDENTIAL_FILE_BYTES as usize + 1])
            .await
            .expect("write oversized credentials");

        let error = refresh_claude_oauth_file_if_required(&path, &refresh_config(&server))
            .await
            .expect_err("oversized credential file must fail closed");

        assert_eq!(error.kind(), ClaudeCredentialErrorKind::Verification);
        assert!(!error.provider_attempted());
        assert!(error.to_string().contains("size limit"));
        log.append("oversized credential file rejected before provider access");
    }
}
