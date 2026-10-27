// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OAuth `refresh_token` grant for stored Codex accounts (CXR M2).
//!
//! Protocol half of `specs/Codex-OAuth-Refresh.md`: the request shape, the
//! error taxonomy, response validation, and reading the id_token claims that
//! drive account identity and entitlement. It holds no storage and no state.
//! The orchestration that decides when to call it and how to commit the result
//! lives in [`crate::codex_refresh`].
//!
//! Wire details follow the Codex CLI source
//! (`third-party/codex/codex-rs/login/src/auth/manager.rs`):
//!
//! - endpoint `https://auth.openai.com/oauth/token`, overridable with
//!   `CODEX_REFRESH_TOKEN_URL_OVERRIDE`;
//! - public client `app_EMoamEEZ73f0CkXaXp7hrann`, overridable with
//!   `CODEX_APP_SERVER_LOGIN_CLIENT_ID`, with no client authentication;
//! - a JSON body `{grant_type, client_id, refresh_token}`, not a form.
//!
//! Signature note: the id_token is parsed for its claims but its signature is
//! not verified. Its only use is account identity and plan, and it arrives over
//! the TLS-authenticated token response. The spec records this as a deliberate
//! boundary; a verifier would need the issuer's JWKS, which is out of scope here.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::codex_account::{CodexAccountRecord, CodexAccountState, CodexTokens, RECORD_SCHEMA};

/// Token endpoint the Codex CLI refreshes against.
pub const DEFAULT_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// Environment override for the token endpoint (same name the Codex CLI reads).
pub const TOKEN_URL_OVERRIDE_ENV: &str = "CODEX_REFRESH_TOKEN_URL_OVERRIDE";
/// Public client id of the Codex CLI.
pub const DEFAULT_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// Environment override for the client id (same name the Codex CLI reads).
pub const CLIENT_ID_OVERRIDE_ENV: &str = "CODEX_APP_SERVER_LOGIN_CLIENT_ID";
/// Bound on a single token request. Refresh is short; a hung request must not
/// hold the account lock indefinitely.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on a token response body we are willing to parse.
const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// Claim namespace under which the Codex id_token carries account and plan.
const AUTH_CLAIM_NAMESPACE: &str = "https://api.openai.com/auth";

/// Where refresh requests go and which client they identify as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenEndpoint {
    url: Url,
    client_id: String,
}

impl TokenEndpoint {
    /// The Codex CLI defaults, with either environment override applied.
    pub fn from_env() -> Result<Self, CodexOAuthError> {
        let url = std::env::var(TOKEN_URL_OVERRIDE_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TOKEN_URL.to_string());
        let client_id = std::env::var(CLIENT_ID_OVERRIDE_ENV)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string());
        Self::new(&url, client_id)
    }

    /// Builds an endpoint. Plain `http` is accepted only for a loopback host, so a
    /// misconfigured override cannot send a refresh token in the clear.
    pub fn new(url: &str, client_id: impl Into<String>) -> Result<Self, CodexOAuthError> {
        let parsed = Url::parse(url).map_err(|_| CodexOAuthError::Endpoint("not a URL"))?;
        let loopback = matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]")
        );
        match parsed.scheme() {
            "https" => {}
            "http" if loopback => {}
            _ => {
                return Err(CodexOAuthError::Endpoint(
                    "token endpoint must be https (or http on a loopback address)",
                ));
            }
        }
        let client_id = client_id.into();
        if client_id.trim().is_empty() {
            return Err(CodexOAuthError::Endpoint("client id is empty"));
        }
        Ok(Self {
            url: parsed,
            client_id,
        })
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }
}

/// The HTTP client refresh uses: no redirects (a redirect could replay the refresh
/// token to another host) and a bounded timeout.
pub fn build_http_client() -> Result<reqwest::Client, CodexOAuthError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|_| CodexOAuthError::Transport)
}

#[derive(Serialize)]
struct RefreshGrant<'a> {
    grant_type: &'static str,
    client_id: &'a str,
    refresh_token: &'a str,
}

/// Body of a successful refresh response. Only `access_token` is guaranteed.
#[derive(Debug, Clone, Deserialize)]
pub struct RefreshResponse {
    pub access_token: String,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    /// The rotated refresh token. Absent when the server did not rotate.
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
}

/// Why the server refused a refresh token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    Expired,
    Invalidated,
    InvalidGrant,
    Unauthorized,
}

/// Failure of a refresh request or of its response. Messages never include a
/// token value or the raw response body.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum CodexOAuthError {
    /// The refresh token is dead; an operator must re-login. Terminal for the token.
    #[error("refresh token rejected ({0:?}); operator re-login required")]
    Rejected(RejectionReason),
    /// The server saw an already-spent refresh token. The family is in doubt.
    #[error("refresh token reuse detected; the token family is in doubt")]
    Reused,
    /// Transient server or rate-limit failure. The token is unchanged; retry later.
    #[error("token endpoint unavailable (HTTP {0}); retry later")]
    Unavailable(u16),
    #[error("token endpoint request failed")]
    Transport,
    #[error("token response rejected: {0}")]
    InvalidResponse(&'static str),
    #[error("id token account {got:?} does not match the stored account {expected:?}")]
    AccountMismatch { expected: String, got: String },
    #[error("invalid token endpoint: {0}")]
    Endpoint(&'static str),
    /// The device login was not approved before its deadline.
    #[error("the device login was not approved in time")]
    Expired,
}

impl CodexOAuthError {
    /// True when the failure says nothing about the token itself, so the caller
    /// may retry later with the record unchanged.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable(_) | Self::Transport)
    }
}

/// Maps a non-success response to the taxonomy in the spec (§ Error Handling).
/// Reads the error code from `error` (string) or `error.code`, and never the rest
/// of the body.
pub fn classify_rejection(status: u16, body: &[u8]) -> CodexOAuthError {
    let code = serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        v.get("error").and_then(|e| {
            e.as_str()
                .map(str::to_string)
                .or_else(|| e.get("code").and_then(Value::as_str).map(str::to_string))
        })
    });
    match code.as_deref().map(str::to_ascii_lowercase).as_deref() {
        Some("refresh_token_reused") => CodexOAuthError::Reused,
        Some("refresh_token_expired") => CodexOAuthError::Rejected(RejectionReason::Expired),
        Some("refresh_token_invalidated") => {
            CodexOAuthError::Rejected(RejectionReason::Invalidated)
        }
        Some("invalid_grant") if status == 400 => {
            CodexOAuthError::Rejected(RejectionReason::InvalidGrant)
        }
        _ if status == 401 => CodexOAuthError::Rejected(RejectionReason::Unauthorized),
        _ => CodexOAuthError::Unavailable(status),
    }
}

/// Posts one `refresh_token` grant. Does not retry: a request the server may have
/// processed must not be replayed, because a replayed refresh token can revoke
/// the whole family.
pub async fn post_refresh_grant(
    http: &reqwest::Client,
    endpoint: &TokenEndpoint,
    refresh_token: &str,
) -> Result<RefreshResponse, CodexOAuthError> {
    let grant = RefreshGrant {
        grant_type: "refresh_token",
        client_id: endpoint.client_id(),
        refresh_token,
    };
    let response = http
        .post(endpoint.url().clone())
        .json(&grant)
        .send()
        .await
        .map_err(|_| CodexOAuthError::Transport)?;
    let status = response.status();
    let body = response.bytes().await.map_err(|_| CodexOAuthError::Transport)?;
    if !status.is_success() {
        return Err(classify_rejection(status.as_u16(), &body));
    }
    if body.len() > MAX_RESPONSE_BYTES {
        return Err(CodexOAuthError::InvalidResponse("response body too large"));
    }
    serde_json::from_slice(&body)
        .map_err(|_| CodexOAuthError::InvalidResponse("body is not a token response"))
}

/// Claims read from an id_token (spec § Entitlement Linkage).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IdClaims {
    /// `chatgpt_account_id`.
    pub account_id: Option<String>,
    /// `chatgpt_plan_type`, raw.
    pub plan: Option<String>,
    pub email: Option<String>,
    /// The token's own `exp`.
    pub expires_at: Option<DateTime<Utc>>,
    /// The token's `iat`: when the plan claim was true. This is the entitlement `as_of`
    /// (`specs/Credentials-Management.md` § Entitlement gating), not the read time.
    pub issued_at: Option<DateTime<Utc>>,
}

/// Reads the claims of a JWT. The signature is not verified (see module docs).
pub fn parse_id_claims(jwt: &str) -> Result<IdClaims, CodexOAuthError> {
    let payload = jwt_payload(jwt)?;
    let auth = payload.get(AUTH_CLAIM_NAMESPACE);
    let account_id = auth
        .and_then(|a| a.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let plan = auth
        .and_then(|a| a.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let email = payload.get("email").and_then(Value::as_str).map(str::to_string);
    let expires_at = payload
        .get("exp")
        .and_then(Value::as_i64)
        .and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0));
    let issued_at = payload
        .get("iat")
        .and_then(Value::as_i64)
        .and_then(|secs| DateTime::<Utc>::from_timestamp(secs, 0));
    Ok(IdClaims {
        account_id,
        plan,
        email,
        expires_at,
        issued_at,
    })
}

fn jwt_payload(jwt: &str) -> Result<Value, CodexOAuthError> {
    let segment = jwt
        .split('.')
        .nth(1)
        .ok_or(CodexOAuthError::InvalidResponse("token is not a JWT"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(segment)
        .map_err(|_| CodexOAuthError::InvalidResponse("token payload is not base64url"))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| CodexOAuthError::InvalidResponse("token payload is not JSON"))
}

/// A refresh response that has passed validation, ready to become a record update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRefresh {
    pub access_token: String,
    /// `None` when the server did not rotate the refresh token.
    pub refresh_token: Option<String>,
    /// `None` when the response carried no id_token.
    pub id_token: Option<String>,
    pub id_claims: Option<IdClaims>,
    pub access_expires_at: Option<DateTime<Utc>>,
}

/// Checks a refresh response before anything is committed (spec § Refresh Algorithm
/// step 5). A failure here is not a transient error: the server may already have
/// spent the refresh token, so the caller marks the family suspect.
pub fn validate_refresh_response(
    response: RefreshResponse,
    expected_account_id: &str,
    now: DateTime<Utc>,
) -> Result<ValidatedRefresh, CodexOAuthError> {
    if response.access_token.trim().is_empty() {
        return Err(CodexOAuthError::InvalidResponse("no access token"));
    }
    if response
        .token_type
        .as_deref()
        .is_some_and(|t| !t.eq_ignore_ascii_case("bearer"))
    {
        return Err(CodexOAuthError::InvalidResponse("unsupported token type"));
    }
    if matches!(response.expires_in, Some(s) if s <= 0) {
        return Err(CodexOAuthError::InvalidResponse("non-positive lifetime"));
    }
    if matches!(&response.refresh_token, Some(t) if t.trim().is_empty()) {
        return Err(CodexOAuthError::InvalidResponse("empty refresh token"));
    }
    let id_claims = match &response.id_token {
        Some(jwt) => {
            let claims = parse_id_claims(jwt)?;
            match claims.account_id.as_deref() {
                None => return Err(CodexOAuthError::InvalidResponse("id token has no account")),
                Some(got) if got != expected_account_id => {
                    return Err(CodexOAuthError::AccountMismatch {
                        expected: expected_account_id.to_string(),
                        got: got.to_string(),
                    });
                }
                Some(_) => Some(claims),
            }
        }
        None => None,
    };
    let access_expires_at = match response.expires_in {
        Some(secs) => Some(now + ChronoDuration::seconds(secs)),
        None => parse_id_claims(&response.access_token).ok().and_then(|c| c.expires_at),
    };
    Ok(ValidatedRefresh {
        access_token: response.access_token,
        refresh_token: response.refresh_token,
        id_token: response.id_token,
        id_claims,
        access_expires_at,
    })
}

/// Builds a record from a Codex `auth.json` payload (`{"tokens": {...},
/// "last_refresh": ...}`), used once to adopt an existing login into custody.
pub fn record_from_auth_json(
    account: &str,
    auth: &Value,
    host: &str,
    refresh_family: &str,
    now: DateTime<Utc>,
) -> Result<CodexAccountRecord, CodexOAuthError> {
    let tokens = auth
        .get("tokens")
        .ok_or(CodexOAuthError::InvalidResponse("auth.json has no tokens"))?;
    let field = |name: &'static str| -> Result<String, CodexOAuthError> {
        tokens
            .get(name)
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string)
            .ok_or(CodexOAuthError::InvalidResponse(name))
    };
    let id_token = field("id_token")?;
    let access_token = field("access_token")?;
    let refresh_token = field("refresh_token")?;
    let claims = parse_id_claims(&id_token)?;
    let account_id = tokens
        .get("account_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| claims.account_id.clone())
        .ok_or(CodexOAuthError::InvalidResponse("no account id"))?;
    if let Some(claimed) = claims.account_id.as_deref() {
        if claimed != account_id {
            return Err(CodexOAuthError::AccountMismatch {
                expected: account_id,
                got: claimed.to_string(),
            });
        }
    }
    let last_refresh = auth
        .get("last_refresh")
        .and_then(Value::as_str)
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or(now);
    let access_expires_at = parse_id_claims(&access_token).ok().and_then(|c| c.expires_at);
    Ok(CodexAccountRecord {
        schema: RECORD_SCHEMA.to_string(),
        account: account.to_string(),
        account_id,
        plan: claims.plan,
        entitlement_checked_at: Some(claims.issued_at.unwrap_or(now)),
        generation: 0,
        last_refresh,
        access_expires_at,
        tokens: CodexTokens {
            id_token,
            access_token,
            refresh_token,
        },
        state: CodexAccountState::Healthy,
        refresh_family: refresh_family.to_string(),
        authorised_refresher: host.to_string(),
    })
}

/// Writes a record's tokens and `last_refresh` into an `auth.json` payload,
/// preserving every other field, so the registry copy never keeps a spent token.
pub fn apply_to_auth_json(auth: &mut Value, record: &CodexAccountRecord) {
    let tokens = json!({
        "id_token": record.tokens.id_token,
        "access_token": record.tokens.access_token,
        "refresh_token": record.tokens.refresh_token,
        "account_id": record.account_id,
    });
    if let Some(obj) = auth.as_object_mut() {
        obj.insert("tokens".to_string(), tokens);
        obj.insert(
            "last_refresh".to_string(),
            Value::String(record.last_refresh.to_rfc3339()),
        );
    } else {
        *auth = json!({
            "tokens": tokens,
            "last_refresh": record.last_refresh.to_rfc3339(),
        });
    }
}
