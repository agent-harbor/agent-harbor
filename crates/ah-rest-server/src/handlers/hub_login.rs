// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OSS hub's device-authorization grant and user logins
//! (`specs/Hub-User-Login.md` HUL-AREQ3, HUL-AREQ4; wire in
//! `specs/REST-Service/API.md` § "Hub user login").
//!
//! A headless host asks for a user login with its device credential, the user
//! approves it from a place where they already are the user, and the host
//! collects a user session ([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628),
//! the wire `ah login --device-code` already speaks to the hosted platform,
//! `crates/ah-cli/src/login/device_flow.rs`):
//!
//! * `POST /api/v1/auth/device/code` (device credential) starts a grant;
//! * `GET /api/v1/auth/device/grants/{user_code}` shows the approver which
//!   device asks, and `POST /api/v1/auth/device/approve` / `…/deny` decide it
//!   (user credential);
//! * `POST /api/v1/auth/device/token` (the device code) returns the user
//!   session once, after the approval;
//! * `POST /api/v1/auth/token` renews it (`refresh_user_login`), rotating the
//!   refresh token with a grace for the previous one;
//! * `POST /api/v1/auth/revoke`, `GET /api/v1/auth/sessions` and
//!   `DELETE /api/v1/auth/sessions/{id}` end and list the user's logins.
//!
//! Grants and logins are kept in the hub's database
//! (`ah_local_db::hub_user_logins`), so they survive a restart.

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::auth::{AuthConfig, CredentialClass};
use crate::handlers::api_key_session::{
    ACCESS_TOKEN_LIFETIME_SECS, AccessTokenBinding, error, mint_access_token, signing_secret,
};
use crate::hub_login::{
    LOGIN_EXPIRED, LOGIN_REVOKED, LoginEnd, UserLoginRefreshToken, refusal, user_login_required,
};
use crate::state::AppState;

/// The single-user hub's organization: every grant and login belongs to it.
fn org_id() -> String {
    ah_local_db::TenantContext::default().org_id().as_str().to_string()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn unix_to_rfc3339(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

fn store_failed(error: impl std::fmt::Display) -> Response {
    tracing::error!(error = %error, "the user-login store failed");
    error_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        "login_store_failed",
        "the hub could not read or write its user logins",
    )
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    error(status, code, message)
}

/// An RFC 8628 §3.5 / RFC 6749 §5.2 error: HTTP 400 with `{error,
/// error_description}`, the shape `ah login --device-code` decodes.
fn oauth_error(code: &str, description: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": code, "error_description": description })),
    )
        .into_response()
}

/// The `Authorization` header's value, if it is text.
fn authorization(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION).and_then(|value| value.to_str().ok())
}

/// The user a request authorizes, for the user-only routes (approve, deny, the
/// login list). The tenant middleware has already admitted the request; this
/// refuses a device credential (and any credential that is not the user's)
/// under every `auth.device-credentials` setting: granting a login is the
/// user's act (HUL-AREQ3 step 2). A request with no `Authorization` header was
/// admitted as the owner (the WebUI's password session, or a hub without
/// REST authentication).
fn calling_user(state: &AppState, headers: &HeaderMap) -> Result<String, Box<Response>> {
    let Some(value) = authorization(headers) else {
        return Ok(owner_id());
    };
    match AuthConfig::from_server_config(&state.config).classify_credential(Some(value)) {
        CredentialClass::User { user_id, .. } => Ok(user_id.unwrap_or_else(owner_id)),
        CredentialClass::Device { .. } | CredentialClass::Unclassified => {
            Err(Box::new(user_login_required()))
        }
    }
}

fn owner_id() -> String {
    crate::handlers::executor_enrollment::SINGLE_USER_PRINCIPAL_ID.to_string()
}

/// The address a request came from, as the approver is shown it: the socket
/// peer, or behind a trusted proxy the address it reports (WSIGN-AREQ5).
fn remote_addr(state: &AppState, peer: Option<SocketAddr>, headers: &HeaderMap) -> String {
    crate::webui_session::request_origin(
        peer.map(|addr| addr.ip()),
        headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    )
    .client_label()
}

/// The hub's base URL for the verification address: the configured public
/// URL, else the `Host` the request named.
fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(base) = state.config.public_base_url.as_deref().filter(|base| !base.is_empty()) {
        return base.trim_end_matches('/').to_string();
    }
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|host| !host.is_empty())
        .unwrap_or("localhost");
    format!("http://{host}")
}

/// SHA-256 (hex) of a device code: what the store keys the grant by.
fn device_code_hash(device_code: &str) -> String {
    hex::encode(Sha256::digest(device_code.as_bytes()))
}

/// The user-code alphabet of RFC 8628 §6.1: consonants only, so no word is
/// spelled by accident, and none that are confused when read aloud or typed.
const USER_CODE_ALPHABET: &[u8] = b"BCDFGHJKLMNPQRSTVWXZ";

/// Characters in a user code (shown as two groups of four).
const USER_CODE_LEN: usize = 8;

/// A fresh user code, normalized (no separator).
fn new_user_code() -> String {
    let mut rng = rand::rngs::OsRng;
    (0..USER_CODE_LEN)
        .map(|_| {
            // 20 symbols; rejection sampling keeps the draw uniform.
            loop {
                let byte = (rng.next_u32() & 0xff) as u8;
                if byte < 240 {
                    break USER_CODE_ALPHABET[usize::from(byte % 20)] as char;
                }
            }
        })
        .collect()
}

/// A user code as typed (`bcdf-ghjk`, `BCDFGHJK`) in its stored form.
fn normalize_user_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// A user code as shown: `BCDF-GHJK`.
fn display_user_code(code: &str) -> String {
    if code.len() == USER_CODE_LEN {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_string()
    }
}

/// A fresh device code: 32 random bytes, base64url.
fn new_device_code() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Request body of `POST /api/v1/auth/device/code` (camelCase, as the CLI's
/// `DeviceCodeRequest` sends it).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCodeRequest {
    /// The name the host advertises; shown to the approver. Defaults to the
    /// device credential's key name.
    #[serde(default)]
    pub device_name: Option<String>,
}

/// Response of `POST /api/v1/auth/device/code` (RFC 8628 §3.2).
#[derive(Debug, Serialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub verification_uri_complete: String,
    pub expires_in: i64,
    pub interval: i64,
}

/// Where the hub's WebUI serves the approval page
/// (`webui/app/src/routes/auth/device.tsx`, which pre-fills `?user_code=`).
const VERIFICATION_PATH: &str = "/auth/device";

/// The longest device name kept; a longer one is cut (it is display text).
const MAX_DEVICE_NAME_CHARS: usize = 128;

/// `POST /api/v1/auth/device/code`: a host asks the user for a login.
///
/// Only a device credential may ask (`403 device_credential_required`
/// otherwise): the grant records which enrolled machine asks, so the approver
/// can check it is the one in front of them.
pub async fn device_code(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    body: Option<Json<DeviceCodeRequest>>,
) -> Response {
    let request = body.map(|Json(request)| request).unwrap_or_default();
    let key_name = match AuthConfig::from_server_config(&state.config)
        .classify_credential(authorization(&headers))
    {
        CredentialClass::Device { name } => name,
        _ => {
            return refusal(
                StatusCode::FORBIDDEN,
                "device_credential_required",
                "a user login is requested with the host's device credential (its device key or \
                 the session exchanged for it)",
            );
        }
    };
    let device_name: String = request
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&key_name)
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME_CHARS)
        .collect();
    let remote = remote_addr(&state, peer.map(|ConnectInfo(addr)| addr), &headers);
    let settings = &state.config.hub_login;
    let lifetime = settings.device_code_lifetime.as_secs() as i64;
    let requested_at = now();
    let org = org_id();

    let mut tx = match state.db.begin_tenant_tx(&org).await {
        Ok(tx) => tx,
        Err(error) => return store_failed(error),
    };
    if let Err(error) =
        ah_local_db::HubDeviceGrants::prune_expired(tx.as_mut(), &org, requested_at).await
    {
        return store_failed(error);
    }
    let device_code = new_device_code();
    let hash = device_code_hash(&device_code);
    // A user code may collide with a grant still kept; draw again.
    let mut user_code = None;
    for _ in 0..8 {
        let candidate = new_user_code();
        match ah_local_db::HubDeviceGrants::find_by_user_code(tx.as_mut(), &org, &candidate).await {
            Ok(None) => {
                user_code = Some(candidate);
                break;
            }
            Ok(Some(_)) => continue,
            Err(error) => return store_failed(error),
        }
    }
    let Some(user_code) = user_code else {
        return store_failed("no free user code after 8 draws");
    };
    let inserted = ah_local_db::HubDeviceGrants::insert(
        tx.as_mut(),
        &org,
        &ah_local_db::NewDeviceGrant {
            device_code_hash: &hash,
            user_code: &user_code,
            device_name: &device_name,
            key_name: Some(&key_name),
            remote_addr: &remote,
            requested_at,
            expires_at: requested_at + lifetime,
        },
    )
    .await;
    if let Err(error) = inserted {
        return store_failed(error);
    }
    if let Err(error) = tx.commit().await {
        return store_failed(error);
    }
    tracing::info!(
        target: "ah_audit",
        event = "device_authorization_requested",
        device = %key_name,
        device_name = %device_name,
        remote_addr = %remote,
        "a host asked for a user login"
    );
    let base = base_url(&state, &headers);
    let shown = display_user_code(&user_code);
    (
        StatusCode::OK,
        Json(DeviceCodeResponse {
            device_code,
            verification_uri: format!("{base}{VERIFICATION_PATH}"),
            verification_uri_complete: format!("{base}{VERIFICATION_PATH}?user_code={shown}"),
            user_code: shown,
            expires_in: lifetime,
            interval: settings.poll_interval.as_secs().max(1) as i64,
        }),
    )
        .into_response()
}

/// Request body of `POST /api/v1/auth/device/token` (snake_case, as the CLI's
/// `DeviceTokenRequest` sends it). `grant_type`, when sent, must be RFC 8628's.
#[derive(Debug, Deserialize)]
pub struct DeviceTokenRequest {
    pub device_code: String,
    #[serde(default)]
    pub grant_type: Option<String>,
}

/// The grant type RFC 8628 §3.4 names.
const DEVICE_CODE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A user login's tokens, as `device/token` and the refresh grant return them.
#[derive(Debug, Serialize)]
pub struct UserLoginTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
    pub user_id: String,
    /// The login's id: what `GET /api/v1/auth/sessions` lists and
    /// `DELETE /api/v1/auth/sessions/{id}` revokes.
    pub login_id: String,
}

/// Mint the pair of `login` at refresh generation `generation`.
fn login_tokens(
    state: &AppState,
    jwt_secret: &str,
    login: &ah_local_db::UserLogin,
    generation: i64,
) -> Result<UserLoginTokens, Box<Response>> {
    let access_token = mint_access_token(
        state,
        jwt_secret,
        &login.user_id,
        &AccessTokenBinding {
            named_key: None,
            login_id: Some(&login.login_id),
            granted_device: login.key_name.as_deref(),
        },
        &uuid::Uuid::new_v4().to_string(),
        now(),
    )?;
    Ok(UserLoginTokens {
        access_token,
        refresh_token: UserLoginRefreshToken {
            login_id: login.login_id.clone(),
            generation,
        }
        .encode(jwt_secret),
        token_type: "Bearer",
        expires_in: ACCESS_TOKEN_LIFETIME_SECS,
        user_id: login.user_id.clone(),
        login_id: login.login_id.clone(),
    })
}

/// `POST /api/v1/auth/device/token`: the host polls for its login (RFC 8628
/// §3.4, §3.5). `authorization_pending` until the user decides; then the user
/// session, once; `access_denied`, `expired_token`, or `invalid_grant` for a
/// code this hub never issued or that was already used.
pub async fn device_token(
    State(state): State<AppState>,
    Json(request): Json<DeviceTokenRequest>,
) -> Response {
    if request
        .grant_type
        .as_deref()
        .is_some_and(|grant| grant != DEVICE_CODE_GRANT_TYPE)
    {
        return oauth_error(
            "unsupported_grant_type",
            "this endpoint implements the device_code grant",
        );
    }
    let jwt_secret = match signing_secret(&state) {
        Ok(secret) => secret,
        Err(response) => return *response,
    };
    let settings = &state.config.hub_login;
    let hash = device_code_hash(request.device_code.trim());
    let org = org_id();
    let at = now();

    let mut tx = match state.db.begin_tenant_tx(&org).await {
        Ok(tx) => tx,
        Err(error) => return store_failed(error),
    };
    let grant = match ah_local_db::HubDeviceGrants::find_by_device_code_hash(
        tx.as_mut(),
        &org,
        &hash,
    )
    .await
    {
        Ok(Some(grant)) => grant,
        Ok(None) => return oauth_error("invalid_grant", "unknown device code"),
        Err(error) => return store_failed(error),
    };
    use ah_local_db::DeviceGrantState as GrantState;
    if grant.state == GrantState::Redeemed {
        return oauth_error("invalid_grant", "this device code was already used");
    }
    if at >= grant.expires_at {
        return oauth_error(
            "expired_token",
            "the device code expired before it was approved",
        );
    }
    match grant.state {
        GrantState::Denied => oauth_error("access_denied", "the user denied this login"),
        GrantState::Pending => {
            // RFC 8628 §3.5: a client polling faster than the interval is
            // told to slow down. One second of slack absorbs timer jitter.
            let interval = settings.poll_interval.as_secs() as i64;
            let too_fast = grant.last_polled_at.is_some_and(|last| at - last < interval - 1);
            if let Err(error) =
                ah_local_db::HubDeviceGrants::record_poll(tx.as_mut(), &org, &hash, at).await
            {
                return store_failed(error);
            }
            if let Err(error) = tx.commit().await {
                return store_failed(error);
            }
            if too_fast {
                oauth_error("slow_down", "poll no faster than the interval")
            } else {
                oauth_error(
                    "authorization_pending",
                    "the user has not approved this login yet",
                )
            }
        }
        GrantState::Approved => {
            let Some(user_id) = grant.decided_by.clone() else {
                return store_failed("an approved grant names no user");
            };
            let login_id = uuid::Uuid::new_v4().to_string();
            match ah_local_db::HubDeviceGrants::redeem(tx.as_mut(), &org, &hash, &login_id, at)
                .await
            {
                Ok(true) => {}
                Ok(false) => {
                    return oauth_error("invalid_grant", "this device code was already used");
                }
                Err(error) => return store_failed(error),
            }
            let refresh_expires_at = settings
                .user_refresh_lifetime
                .map(|lifetime| at.saturating_add(lifetime.as_secs() as i64));
            let new_login = ah_local_db::NewUserLogin {
                login_id: &login_id,
                user_id: &user_id,
                device_name: &grant.device_name,
                key_name: grant.key_name.as_deref(),
                remote_addr: &grant.remote_addr,
                created_at: at,
                refresh_expires_at,
            };
            if let Err(error) =
                ah_local_db::HubUserLogins::insert(tx.as_mut(), &org, &new_login).await
            {
                return store_failed(error);
            }
            if let Err(error) = tx.commit().await {
                return store_failed(error);
            }
            let login = ah_local_db::UserLogin {
                login_id: login_id.clone(),
                user_id: user_id.clone(),
                device_name: grant.device_name.clone(),
                key_name: grant.key_name.clone(),
                remote_addr: grant.remote_addr.clone(),
                created_at: at,
                last_refreshed_at: None,
                refresh_expires_at,
                generation: 0,
                previous_valid_until: None,
                revoked_at: None,
            };
            tracing::info!(
                target: "ah_audit",
                event = "user_login_granted",
                login_id = %login_id,
                user_id = %user_id,
                device = grant.key_name.as_deref().unwrap_or("<none>"),
                device_name = %grant.device_name,
                "a host collected the user login it was granted"
            );
            match login_tokens(&state, &jwt_secret, &login, 0) {
                Ok(tokens) => (StatusCode::OK, Json(tokens)).into_response(),
                Err(response) => *response,
            }
        }
        GrantState::Redeemed => unreachable!("handled above"),
    }
}

/// A pending grant as the approver is shown it.
#[derive(Debug, Serialize)]
pub struct DeviceGrantView {
    pub user_code: String,
    /// `pending`, `approved`, `denied` or `redeemed`.
    pub state: &'static str,
    pub device_name: String,
    /// The device credential's key name (its enrolment identity).
    pub key_name: Option<String>,
    pub remote_addr: String,
    pub requested_at: String,
    pub expires_at: String,
    /// Whether the device code is past its lifetime.
    pub expired: bool,
}

impl DeviceGrantView {
    fn of(grant: &ah_local_db::DeviceGrant, at: i64) -> Self {
        Self {
            user_code: display_user_code(&grant.user_code),
            state: grant.state.as_str(),
            device_name: grant.device_name.clone(),
            key_name: grant.key_name.clone(),
            remote_addr: grant.remote_addr.clone(),
            requested_at: unix_to_rfc3339(grant.requested_at),
            expires_at: unix_to_rfc3339(grant.expires_at),
            expired: at >= grant.expires_at,
        }
    }
}

async fn find_grant(
    state: &AppState,
    user_code: &str,
) -> Result<ah_local_db::DeviceGrant, Box<Response>> {
    let org = org_id();
    let mut tx = state
        .db
        .begin_tenant_tx(&org)
        .await
        .map_err(|error| Box::new(store_failed(error)))?;
    match ah_local_db::HubDeviceGrants::find_by_user_code(
        tx.as_mut(),
        &org,
        &normalize_user_code(user_code),
    )
    .await
    {
        Ok(Some(grant)) => Ok(grant),
        Ok(None) => Err(Box::new(error_response(
            StatusCode::NOT_FOUND,
            "unknown_user_code",
            "no login request has this code",
        ))),
        Err(error) => Err(Box::new(store_failed(error))),
    }
}

/// `GET /api/v1/auth/device/grants/{user_code}` (user credential): which
/// device asks, from where and when, so the approver can confirm it.
pub async fn device_grant(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_code): Path<String>,
) -> Response {
    if let Err(response) = calling_user(&state, &headers) {
        return *response;
    }
    match find_grant(&state, &user_code).await {
        Ok(grant) => (StatusCode::OK, Json(DeviceGrantView::of(&grant, now()))).into_response(),
        Err(response) => *response,
    }
}

/// Request body of `POST /api/v1/auth/device/approve` and `…/deny`.
///
/// `user_code` as `ah login approve` sends it, or `userCode` as the WebUI's
/// `/device` page sends it (`js-libs/platform-contract/src/viewmodel/
/// device-verification-vm.ts`, the body the hosted platform's approval takes
/// too).
#[derive(Debug, Deserialize)]
pub struct DecideRequest {
    #[serde(alias = "userCode")]
    pub user_code: String,
}

/// `POST /api/v1/auth/device/approve` (user credential).
pub async fn approve(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<DecideRequest>,
) -> Response {
    decide(state, headers, request, true).await
}

/// `POST /api/v1/auth/device/deny` (user credential).
pub async fn deny(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<DecideRequest>,
) -> Response {
    decide(state, headers, request, false).await
}

async fn decide(
    state: AppState,
    headers: HeaderMap,
    request: DecideRequest,
    approve: bool,
) -> Response {
    let user_id = match calling_user(&state, &headers) {
        Ok(user_id) => user_id,
        Err(response) => return *response,
    };
    let grant = match find_grant(&state, &request.user_code).await {
        Ok(grant) => grant,
        Err(response) => return *response,
    };
    let org = org_id();
    let at = now();
    let mut tx = match state.db.begin_tenant_tx(&org).await {
        Ok(tx) => tx,
        Err(error) => return store_failed(error),
    };
    let applied = match ah_local_db::HubDeviceGrants::decide(
        tx.as_mut(),
        &org,
        &grant.user_code,
        approve,
        &user_id,
        at,
    )
    .await
    {
        Ok(applied) => applied,
        Err(error) => return store_failed(error),
    };
    if let Err(error) = tx.commit().await {
        return store_failed(error);
    }
    if !applied {
        return error_response(
            StatusCode::CONFLICT,
            "grant_not_pending",
            "this login request was already decided or has expired",
        );
    }
    tracing::info!(
        target: "ah_audit",
        event = if approve { "device_authorization_approved" } else { "device_authorization_denied" },
        user_id = %user_id,
        device = grant.key_name.as_deref().unwrap_or("<none>"),
        device_name = %grant.device_name,
        remote_addr = %grant.remote_addr,
        "a user decided a host's login request"
    );
    let mut view = DeviceGrantView::of(&grant, at);
    view.state = if approve { "approved" } else { "denied" };
    (StatusCode::OK, Json(view)).into_response()
}

/// Renew a user login with its refresh token (`POST /api/v1/auth/token`,
/// `grant_type=refresh_token`; HUL-AREQ4).
///
/// The token rotates on every use. The rotated-out token is still accepted
/// for `auth`'s refresh grace (60 s) and then returns the *current* refresh
/// token, so a CLI command and the daemon renewing at once both end up with
/// the same, valid token. A revoked login is refused with `401
/// login_revoked`, one past its configured lifetime with `401 login_expired`.
pub async fn refresh_user_login(state: &AppState, jwt_secret: &str, token: &str) -> Response {
    let Some(presented) = UserLoginRefreshToken::decode(token, jwt_secret) else {
        return error_response(
            StatusCode::UNAUTHORIZED,
            "invalid_grant",
            "the refresh token is invalid",
        );
    };
    let org = org_id();
    let at = now();
    let grace = state.config.hub_login.refresh_grace.as_secs() as i64;
    // Two attempts: a lost rotation race re-reads the login and is then
    // answered as a renewal with the rotated-out token.
    for _ in 0..2 {
        let mut tx = match state.db.begin_tenant_tx(&org).await {
            Ok(tx) => tx,
            Err(error) => return store_failed(error),
        };
        let login =
            match ah_local_db::HubUserLogins::find(tx.as_mut(), &org, &presented.login_id).await {
                Ok(Some(login)) => login,
                Ok(None) => {
                    return refusal(
                        StatusCode::UNAUTHORIZED,
                        LOGIN_REVOKED,
                        "this user login no longer exists; run `ah login --server <name>` again",
                    );
                }
                Err(error) => return store_failed(error),
            };
        if login.revoked_at.is_some() {
            return crate::hub_login::ended_login(crate::hub_login::LoginState::Revoked);
        }
        if !login.is_active(at) {
            return refusal(
                StatusCode::UNAUTHORIZED,
                LOGIN_EXPIRED,
                "this user login has expired; run `ah login --server <name>` again",
            );
        }
        // HUL-AREQ4: a login granted through a device key the hub no longer
        // holds has ended; record it, with what it brings down.
        let auth = AuthConfig::from_server_config(&state.config);
        if crate::hub_login::device_key_removed(&auth, &login) {
            drop(tx);
            if let Err(error) = crate::hub_login::end_logins(
                &state.db,
                &state.login_revocations,
                &[(login.user_id.as_str(), login.login_id.as_str())],
                LoginEnd::DeviceKeyRemoved,
            )
            .await
            {
                return store_failed(error);
            }
            return crate::hub_login::ended_login(crate::hub_login::LoginState::Revoked);
        }
        let generation = if presented.generation == login.generation {
            match ah_local_db::HubUserLogins::rotate(
                tx.as_mut(),
                &org,
                &login.login_id,
                login.generation,
                at,
                at + grace,
            )
            .await
            {
                Ok(true) => login.generation + 1,
                Ok(false) => continue,
                Err(error) => return store_failed(error),
            }
        } else if presented.generation + 1 == login.generation
            && login.previous_valid_until.is_some_and(|until| at <= until)
        {
            if let Err(error) =
                ah_local_db::HubUserLogins::touch(tx.as_mut(), &org, &login.login_id, at).await
            {
                return store_failed(error);
            }
            login.generation
        } else {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "invalid_grant",
                "this refresh token was rotated out; use the newest one or run `ah login` again",
            );
        };
        if let Err(error) = tx.commit().await {
            return store_failed(error);
        }
        return match login_tokens(state, jwt_secret, &login, generation) {
            Ok(tokens) => (StatusCode::OK, Json(tokens)).into_response(),
            Err(response) => *response,
        };
    }
    error_response(
        StatusCode::CONFLICT,
        "refresh_conflict",
        "the login was renewed concurrently; retry",
    )
}

/// Request body of `POST /api/v1/auth/revoke`.
#[derive(Debug, Default, Deserialize)]
pub struct RevokeRequest {
    /// The refresh token of the login to end (RFC 7009 `token`). Without it,
    /// the login of the access token the request carries ends.
    #[serde(default, alias = "token")]
    pub refresh_token: Option<String>,
}

/// `POST /api/v1/auth/revoke`: end a user login (`ah logout`, HUL-AREQ4).
///
/// The login is named by its refresh token in the body (the current or the
/// rotated-out one; holding it proves the right to end it, as in
/// [RFC 7009](https://www.rfc-editor.org/rfc/rfc7009)) or by the user-login
/// access token the request carries. `200 {"revoked": bool}`: `false` when it
/// was already revoked.
pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<RevokeRequest>>,
) -> Response {
    let request = body.map(|Json(request)| request).unwrap_or_default();
    let jwt_secret = match signing_secret(&state) {
        Ok(secret) => secret,
        Err(response) => return *response,
    };
    let login_id = match request.refresh_token.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(token) => match UserLoginRefreshToken::decode(token, &jwt_secret) {
            Some(token) => token.login_id,
            None => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_token",
                    "the refresh token is not a user login's",
                );
            }
        },
        None => match AuthConfig::from_server_config(&state.config)
            .classify_credential(authorization(&headers))
        {
            CredentialClass::User {
                login_id: Some(login_id),
                ..
            } => login_id,
            _ => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    "name the login by its refresh_token, or call with its access token",
                );
            }
        },
    };
    let org = org_id();
    let login = {
        let mut tx = match state.db.begin_tenant_tx(&org).await {
            Ok(tx) => tx,
            Err(error) => return store_failed(error),
        };
        match ah_local_db::HubUserLogins::find(tx.as_mut(), &org, &login_id).await {
            Ok(Some(login)) => login,
            Ok(None) => {
                return (
                    StatusCode::OK,
                    Json(serde_json::json!({ "revoked": false })),
                )
                    .into_response();
            }
            Err(error) => return store_failed(error),
        }
    };
    // HUL-AREQ4, decision Q2: the login ends with its open connections and
    // the proxy tokens it issued.
    let revoked = match crate::hub_login::end_logins(
        &state.db,
        &state.login_revocations,
        &[(login.user_id.as_str(), login_id.as_str())],
        LoginEnd::Holder,
    )
    .await
    {
        Ok(ended) => !ended.is_empty(),
        Err(error) => return store_failed(error),
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({ "revoked": revoked })),
    )
        .into_response()
}

/// One user login as `GET /api/v1/auth/sessions` lists it. Never a token.
#[derive(Debug, Serialize)]
pub struct UserLoginView {
    pub id: String,
    pub device_name: String,
    pub key_name: Option<String>,
    pub remote_addr: String,
    pub created_at: String,
    pub last_refreshed_at: Option<String>,
    /// When it stops renewing, when the hub configures a lifetime.
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    /// Whether it still authorizes calls.
    pub active: bool,
    /// Whether it is the login the listing request was made with.
    pub current: bool,
}

/// `GET /api/v1/auth/sessions` (user credential): the calling user's logins,
/// per device, revoked ones included.
pub async fn list_sessions(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user_id = match calling_user(&state, &headers) {
        Ok(user_id) => user_id,
        Err(response) => return *response,
    };
    let current = match AuthConfig::from_server_config(&state.config)
        .classify_credential(authorization(&headers))
    {
        CredentialClass::User { login_id, .. } => login_id,
        _ => None,
    };
    let org = org_id();
    let mut tx = match state.db.begin_tenant_tx(&org).await {
        Ok(tx) => tx,
        Err(error) => return store_failed(error),
    };
    let logins = match ah_local_db::HubUserLogins::list_for_user(tx.as_mut(), &org, &user_id).await
    {
        Ok(logins) => logins,
        Err(error) => return store_failed(error),
    };
    let at = now();
    let sessions: Vec<UserLoginView> = logins
        .iter()
        .map(|login| UserLoginView {
            id: login.login_id.clone(),
            device_name: login.device_name.clone(),
            key_name: login.key_name.clone(),
            remote_addr: login.remote_addr.clone(),
            created_at: unix_to_rfc3339(login.created_at),
            last_refreshed_at: login.last_refreshed_at.map(unix_to_rfc3339),
            expires_at: login.refresh_expires_at.map(unix_to_rfc3339),
            revoked_at: login.revoked_at.map(unix_to_rfc3339),
            active: login.is_active(at),
            current: current.as_deref() == Some(login.login_id.as_str()),
        })
        .collect();
    (
        StatusCode::OK,
        Json(serde_json::json!({ "sessions": sessions })),
    )
        .into_response()
}

/// `DELETE /api/v1/auth/sessions/{id}` (user credential): revoke one of the
/// calling user's logins. `204`; `404 unknown_session` for a login that is
/// not the user's or is already revoked.
pub async fn delete_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(login_id): Path<String>,
) -> Response {
    let user_id = match calling_user(&state, &headers) {
        Ok(user_id) => user_id,
        Err(response) => return *response,
    };
    // HUL-AREQ4, decision Q2: the login ends with its open connections and
    // the proxy tokens it issued.
    let revoked = match crate::hub_login::end_logins(
        &state.db,
        &state.login_revocations,
        &[(user_id.as_str(), login_id.as_str())],
        LoginEnd::User,
    )
    .await
    {
        Ok(ended) => !ended.is_empty(),
        Err(error) => return store_failed(error),
    };
    if !revoked {
        return error_response(
            StatusCode::NOT_FOUND,
            "unknown_session",
            "no active login of yours has this id",
        );
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_codes_use_the_rfc_8628_alphabet_and_normalize() {
        for _ in 0..64 {
            let code = new_user_code();
            assert_eq!(code.len(), USER_CODE_LEN);
            assert!(
                code.bytes().all(|b| USER_CODE_ALPHABET.contains(&b)),
                "{code}"
            );
            let shown = display_user_code(&code);
            assert_eq!(normalize_user_code(&shown), code);
            assert_eq!(normalize_user_code(&shown.to_ascii_lowercase()), code);
        }
    }
}
