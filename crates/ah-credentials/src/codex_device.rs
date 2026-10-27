// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Device-code re-login for a Codex account whose refresh token is dead (CXR M5,
//! `specs/Codex-OAuth-Refresh.md` CXR-AREQ6).
//!
//! The flow follows the Codex CLI (`third-party/codex/codex-rs/login/src/device_code_auth.rs`
//! and `server.rs`):
//!
//! 1. `POST {issuer}/api/accounts/deviceauth/usercode` returns a device id, a user code
//!    and a polling interval.
//! 2. The operator opens `{issuer}/codex/device` in a browser and enters the code. This
//!    is the one human step, and AH never performs it.
//! 3. AH polls `POST {issuer}/api/accounts/deviceauth/token`. A 403 or 404 means still
//!    pending; a 200 returns an authorization code and a PKCE verifier.
//! 4. AH exchanges the code at `{issuer}/oauth/token` with a form-encoded
//!    `authorization_code` grant.
//!
//! What AH does not do, by the AUP boundary: it types no code, password or factor into
//! any page, it signs no WebAuthn assertion, and it drives no provider UI. The code is
//! passed to a display callback and nothing else. The operator's approval in the browser
//! is the only thing that authorises the login.

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::codex_account::{
    CodexAccountRecord, CodexAccountState, CodexRecordError, CodexRecordStore, CodexTokens,
};
use crate::codex_oauth::{
    CodexOAuthError, RefreshResponse, TokenEndpoint, ValidatedRefresh, validate_refresh_response,
};

/// Longest a device login may wait for the operator, matching the Codex CLI.
pub const DEVICE_LOGIN_MAX_WAIT: Duration = Duration::from_secs(15 * 60);

/// Where the device flow goes. The issuer is the origin of the token endpoint, so the
/// production default (`https://auth.openai.com`) and a loopback test server both work
/// without a new override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceFlow {
    issuer: String,
    client_id: String,
}

impl DeviceFlow {
    pub fn from_token_endpoint(endpoint: &TokenEndpoint) -> Result<Self, CodexOAuthError> {
        let url = endpoint.url();
        let host = url.host_str().ok_or(CodexOAuthError::Endpoint("token endpoint has no host"))?;
        let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
        Ok(Self {
            issuer: format!("{}://{host}{port}", url.scheme()),
            client_id: endpoint.client_id().to_string(),
        })
    }

    /// The issuer origin, as the device endpoints are rooted at it.
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    fn api(&self) -> String {
        format!("{}/api/accounts", self.issuer)
    }

    fn token_url(&self) -> String {
        format!("{}/oauth/token", self.issuer)
    }

    /// The redirect URI the Codex CLI registers for device logins. It is sent in the
    /// exchange and must match, but no browser is ever sent to it.
    pub fn redirect_uri(&self) -> String {
        format!("{}/deviceauth/callback", self.issuer)
    }
}

/// The code the operator enters, and what AH needs to poll for the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCode {
    pub device_auth_id: String,
    pub user_code: String,
    pub interval: Duration,
    /// The page the operator opens to enter `user_code`.
    pub verification_url: String,
}

#[derive(Deserialize)]
struct UserCodeResponse {
    device_auth_id: String,
    #[serde(alias = "user_code", alias = "usercode")]
    user_code: String,
    #[serde(default, deserialize_with = "deserialize_interval")]
    interval: u64,
}

fn deserialize_interval<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // The server sends the interval as a string, and may omit it.
    let raw = Option::<String>::deserialize(deserializer)?;
    match raw {
        None => Ok(0),
        Some(s) if s.trim().is_empty() => Ok(0),
        Some(s) => s.trim().parse::<u64>().map_err(serde::de::Error::custom),
    }
}

#[derive(Deserialize)]
struct PollSuccess {
    authorization_code: String,
    code_verifier: String,
}

/// Requests a user code. The response is a shape check only; nothing is stored.
pub async fn request_device_code(
    http: &reqwest::Client,
    flow: &DeviceFlow,
) -> Result<DeviceCode, CodexOAuthError> {
    let response = http
        .post(format!("{}/deviceauth/usercode", flow.api()))
        .json(&serde_json::json!({ "client_id": flow.client_id }))
        .send()
        .await
        .map_err(|_| CodexOAuthError::Transport)?;
    let status = response.status();
    if !status.is_success() {
        return Err(CodexOAuthError::Unavailable(status.as_u16()));
    }
    let body: UserCodeResponse = response
        .json()
        .await
        .map_err(|_| CodexOAuthError::InvalidResponse("user code response"))?;
    if body.device_auth_id.trim().is_empty() || body.user_code.trim().is_empty() {
        return Err(CodexOAuthError::InvalidResponse("empty user code"));
    }
    Ok(DeviceCode {
        device_auth_id: body.device_auth_id,
        user_code: body.user_code,
        // Never poll faster than once a second, whatever the server asks.
        interval: Duration::from_secs(body.interval.max(1)),
        verification_url: format!("{}/codex/device", flow.issuer),
    })
}

/// The PKCE pair and code that the operator's approval produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedCode {
    pub authorization_code: String,
    pub code_verifier: String,
}

/// Polls until the operator approves, the device code expires, or `max_wait` passes.
///
/// A 403 or 404 is "not yet". Any other status ends the wait with an error, so a server
/// that changes its answer does not leave AH polling forever.
pub async fn poll_for_approval(
    http: &reqwest::Client,
    flow: &DeviceFlow,
    code: &DeviceCode,
    max_wait: Duration,
) -> Result<ApprovedCode, CodexOAuthError> {
    let started = Instant::now();
    loop {
        let response = http
            .post(format!("{}/deviceauth/token", flow.api()))
            .json(&serde_json::json!({
                "device_auth_id": code.device_auth_id,
                "user_code": code.user_code,
            }))
            .send()
            .await
            .map_err(|_| CodexOAuthError::Transport)?;
        let status = response.status();
        if status.is_success() {
            let body: PollSuccess = response
                .json()
                .await
                .map_err(|_| CodexOAuthError::InvalidResponse("poll response"))?;
            if body.authorization_code.trim().is_empty() || body.code_verifier.trim().is_empty() {
                return Err(CodexOAuthError::InvalidResponse("empty authorization code"));
            }
            return Ok(ApprovedCode {
                authorization_code: body.authorization_code,
                code_verifier: body.code_verifier,
            });
        }
        if status != reqwest::StatusCode::FORBIDDEN && status != reqwest::StatusCode::NOT_FOUND {
            return Err(CodexOAuthError::Unavailable(status.as_u16()));
        }
        let elapsed = started.elapsed();
        if elapsed >= max_wait {
            return Err(CodexOAuthError::Expired);
        }
        tokio::time::sleep(code.interval.min(max_wait - elapsed)).await;
    }
}

/// Exchanges the approved authorization code for tokens. Form-encoded, as the Codex CLI
/// sends it. Not retried: the code is single-use.
pub async fn exchange_approved_code(
    http: &reqwest::Client,
    flow: &DeviceFlow,
    approved: &ApprovedCode,
) -> Result<RefreshResponse, CodexOAuthError> {
    let redirect_uri = flow.redirect_uri();
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", flow.client_id.as_str()),
        ("code", approved.authorization_code.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
        ("code_verifier", approved.code_verifier.as_str()),
    ];
    let response = http
        .post(flow.token_url())
        .form(&form)
        .send()
        .await
        .map_err(|_| CodexOAuthError::Transport)?;
    let status = response.status();
    if !status.is_success() {
        return Err(CodexOAuthError::Unavailable(status.as_u16()));
    }
    response
        .json()
        .await
        .map_err(|_| CodexOAuthError::InvalidResponse("exchange response"))
}

/// What a completed device re-login produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloginOutcome {
    pub generation: u64,
    pub plan: Option<String>,
    /// The committed record, for the caller to mirror into the registry copy.
    pub record: CodexAccountRecord,
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceReloginError {
    #[error("device-code re-login applies only to an account in needs-reauth, not {0}")]
    NotNeedsReauth(&'static str),
    #[error(transparent)]
    Store(#[from] CodexRecordError),
    #[error(transparent)]
    OAuth(CodexOAuthError),
    /// The login returned, but the record moved while the operator was approving. The
    /// new login is not committed, so the account is unchanged.
    #[error("the custody record changed while the device login was pending; nothing was committed")]
    Superseded,
}

/// Runs the device login for an account in `NeedsReauth`.
///
/// `announce` receives the code so it can be shown to the operator. It must only display
/// it. The new tokens are validated like any refresh response, and the commit re-keys
/// the refresh family, since the old family is dead.
pub async fn relogin_with_device_code<F>(
    store: &CodexRecordStore,
    http: &reqwest::Client,
    endpoint: &TokenEndpoint,
    account: &str,
    now: DateTime<Utc>,
    max_wait: Duration,
    announce: F,
) -> Result<ReloginOutcome, DeviceReloginError>
where
    F: FnOnce(&DeviceCode),
{
    let current = store
        .load(account)?
        .ok_or_else(|| CodexRecordError::NotFound(account.to_string()))?;
    if !store.is_authorised_refresher(&current) {
        return Err(CodexRecordError::NotAuthorisedRefresher {
            account: account.to_string(),
            host: store.host().to_string(),
        }
        .into());
    }
    if current.state != CodexAccountState::NeedsReauth {
        return Err(DeviceReloginError::NotNeedsReauth(match current.state {
            CodexAccountState::Healthy => "healthy",
            CodexAccountState::Expiring => "expiring",
            CodexAccountState::Suspect => "suspect",
            CodexAccountState::NeedsReauth => "needs-reauth",
        }));
    }
    let flow = DeviceFlow::from_token_endpoint(endpoint).map_err(DeviceReloginError::OAuth)?;
    let code = request_device_code(http, &flow).await.map_err(DeviceReloginError::OAuth)?;
    announce(&code);
    let approved = poll_for_approval(http, &flow, &code, max_wait)
        .await
        .map_err(DeviceReloginError::OAuth)?;
    let response = exchange_approved_code(http, &flow, &approved)
        .await
        .map_err(DeviceReloginError::OAuth)?;
    if response.refresh_token.as_deref().unwrap_or("").trim().is_empty() {
        return Err(DeviceReloginError::OAuth(CodexOAuthError::InvalidResponse(
            "login returned no refresh token",
        )));
    }
    let validated: ValidatedRefresh = validate_refresh_response(response, &current.account_id, now)
        .map_err(DeviceReloginError::OAuth)?;

    let next = build_relogin_record(&current, validated, now);
    let committed = match store.commit_new_login(account, current.generation, next) {
        Ok(record) => record,
        Err(CodexRecordError::GenerationConflict { .. }) => {
            return Err(DeviceReloginError::Superseded);
        }
        Err(e) => return Err(e.into()),
    };
    Ok(ReloginOutcome {
        generation: committed.generation,
        plan: committed.plan.clone(),
        record: committed,
    })
}

/// Builds the record that a successful device login commits. The family is new, the
/// state is healthy, and the plan comes from the new id token.
pub(crate) fn build_relogin_record(
    current: &CodexAccountRecord,
    validated: ValidatedRefresh,
    now: DateTime<Utc>,
) -> CodexAccountRecord {
    let mut next = current.clone();
    next.tokens = CodexTokens {
        id_token: validated.id_token.unwrap_or_else(|| current.tokens.id_token.clone()),
        access_token: validated.access_token,
        refresh_token: validated
            .refresh_token
            .unwrap_or_else(|| current.tokens.refresh_token.clone()),
    };
    next.access_expires_at = validated.access_expires_at;
    next.last_refresh = now;
    next.state = CodexAccountState::Healthy;
    next.refresh_family = Uuid::new_v4().to_string();
    if let Some(claims) = validated.id_claims {
        if let Some(plan) = claims.plan {
            next.plan = Some(plan);
            next.entitlement_checked_at = Some(claims.issued_at.unwrap_or(now));
        }
    }
    next
}
