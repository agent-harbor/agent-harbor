// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote LLM proxy's server side (`specs/Remote-LLM-Proxy-Trust.md`
//! § Device authentication, § Certificate distribution;
//! `specs/REST-Service/API.md` § "Remote LLM Proxy"; milestone M3 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! The server is the authority the remote proxy defers to:
//!
//! * **Device proxy tokens** (`ahpx_…`, decision Q1) are issued to an enrolled
//!   device over the user's authenticated session, listed and revoked. A
//!   token is 256 random bits; the server stores only its SHA-256
//!   (`ah_local_db::llm_proxy`) and returns the value once, at issue.
//! * **Device revocation** (Q13) revokes a device's tokens and refuses it new
//!   ones until an operator allows it again.
//! * **The proxy service token** (`ahps_…`, Q3), minted by an organization
//!   owner or operator, authenticates the proxy to two routes and nothing
//!   else: token **introspection** (Q1, after RFC 7662,
//!   <https://www.rfc-editor.org/rfc/rfc7662>) and the **registration** push.
//! * **The registration** (Q4) is the proxy's CA fingerprint report: the proxy
//!   pushes it with its service token at start and after every CA rotation;
//!   devices read it over their own session and verify the CA the proxy
//!   serves against it.
//!
//! # Authentication
//!
//! User routes run behind the tenant middleware like every other route. They
//! refuse a deployment without REST authentication (`403`
//! `llm_proxy_requires_authentication`): on such a server anyone who reaches
//! the port could mint tokens for the proxy, which injects real credentials.
//! The two issuing routes also refuse a request that reached the server over
//! plain HTTP from another host (`403` `llm_proxy_plain_http_refused`,
//! [`require_token_channel`], decision Q29), because the response carries
//! the token, unless `[llm-proxy] allow-plain-http` is set.
//!
//! The two service routes (`POST /llm-proxy/tokens/introspect`,
//! `PUT /llm-proxy/registration`) are exempt from tenant resolution
//! (`middleware::tenant::is_llm_proxy_service_request`) and authenticate the
//! caller themselves: only `Authorization: Bearer ahps_…` naming an active
//! service token is accepted. A user session, an API key or a device token
//! is refused (`401`). The service token's organization scopes everything the
//! call can see: a device token of another organization introspects as
//! `unknown`.
//!
//! # Tenancy
//!
//! Every row carries the caller's organization. Organization-level actions
//! (minting service tokens, revoking or allowing a device, listing or
//! revoking other users' tokens) require the owner or operator role
//! ([`AuthenticatedTenantPrincipal::can_access_org_level_resources`]); a
//! member sees and revokes the device tokens they issued. The routes are
//! mounted on the open server only: a remote proxy serves one user's or one
//! team's devices, and hosted multi-tenant proxying is a non-goal of the
//! spec.
//!
//! Nothing here logs a token value.

use axum::http::{HeaderMap, StatusCode, header};
use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, Query, State},
};
use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, TimeZone as _, Utc};
use rand::RngCore as _;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ah_local_db::{
    DeviceTokenRefusal, LlmProxyStore, NewProxyToken, ProxyRegistrationRow, ProxyTokenFilter,
    ProxyTokenKind, ProxyTokenRow, SERVICE_TOKEN_SCOPES, TenantContext,
};
use ah_rest_api_contract::{
    IssueDeviceTokenRequest, IssueServiceTokenRequest, IssuedLlmProxyToken,
    LLM_PROXY_DEVICE_TOKEN_PREFIX, LLM_PROXY_SERVICE_TOKEN_PREFIX, LlmProxyDeviceState,
    LlmProxyHeldAccount, LlmProxyInactiveReason, LlmProxyIntrospectionRequest,
    LlmProxyIntrospectionResponse, LlmProxyNameConstraints, LlmProxyRegistration,
    LlmProxyRegistrationRequest, LlmProxyTokenKind, LlmProxyTokenList, LlmProxyTokenSummary,
    RevokeLlmProxyDeviceRequest,
};

use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Path of the introspection route (service token only).
pub const INTROSPECT_PATH: &str = "/api/v1/llm-proxy/tokens/introspect";
/// Path of the registration route (`PUT`: service token; `GET`: user).
pub const REGISTRATION_PATH: &str = "/api/v1/llm-proxy/registration";
/// Path of the usage route (`POST`: service token with `llm-usage:write`).
pub const USAGE_PATH: &str = ah_rest_api_contract::LLM_PROXY_USAGE_PATH;

/// Default device token lifetime: 90 days.
pub const DEFAULT_DEVICE_TOKEN_TTL_SECS: u64 = 90 * 24 * 60 * 60;
/// Shortest token lifetime a caller may ask for: 1 hour.
pub const MIN_TOKEN_TTL_SECS: u64 = 60 * 60;
/// Longest device token lifetime: 365 days.
pub const MAX_DEVICE_TOKEN_TTL_SECS: u64 = 365 * 24 * 60 * 60;
/// Longest service token lifetime when one is given: 10 years.
pub const MAX_SERVICE_TOKEN_TTL_SECS: u64 = 10 * 365 * 24 * 60 * 60;

/// Random bytes in a token.
const TOKEN_RANDOM_BYTES: usize = 32;
/// Longest token value introspection looks up; longer is `unknown`.
const MAX_TOKEN_LEN: usize = 256;
/// Longest label, proxy name or reason.
const MAX_LABEL_LEN: usize = 128;
const MAX_REASON_LEN: usize = 256;
/// Bounds of a pushed registration.
const MAX_URL_LEN: usize = 2048;
const MAX_CONSTRAINT_ENTRIES: usize = 256;
const MAX_CONSTRAINT_LEN: usize = 253;
/// Bounds of the custody fields of a registration
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins).
const MAX_HELD_ACCOUNTS: usize = 512;
const MAX_CUSTODY_NAME_LEN: usize = 128;

/// `GET /llm-proxy/tokens` filters.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListTokensQuery {
    /// Only this kind (`device` or `service`).
    pub kind: Option<LlmProxyTokenKind>,
    /// Only this device's tokens.
    pub device_id: Option<String>,
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn time_of(ms: i64) -> DateTime<Utc> {
    Utc.timestamp_millis_opt(ms).single().unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

/// Lowercase hex SHA-256 of a token value: the only form stored.
pub fn token_sha256(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A new token: `prefix` + base64url of 256 random bits from the OS CSPRNG.
fn mint_token(prefix: &str) -> String {
    let mut bytes = [0u8; TOKEN_RANDOM_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    format!(
        "{prefix}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    )
}

fn store(state: &AppState) -> LlmProxyStore<'_> {
    LlmProxyStore::new(state.db.pool())
}

/// The store for the service routes' token lookups: on the database's read
/// pool, so introspection never waits for a pooled connection that a writer
/// holds while it waits for SQLite's write lock, as a session import's index
/// writes made it do (Fleet-Session-Archive FSA13; `Database::read_pool`).
/// Every lookup through it only reads: the service-token check,
/// introspection and the usage post's device-token lookups.
fn read_store(state: &AppState) -> LlmProxyStore<'_> {
    LlmProxyStore::new(state.db.read_pool())
}

/// Refuse user routes on a deployment that authenticates nobody (module
/// documentation, "Authentication").
fn require_authenticated_deployment(state: &AppState) -> ServerResult<()> {
    let authenticated = matches!(
        state.config.deployment_mode,
        crate::DeploymentMode::MultiTenant
    ) || crate::auth::AuthConfig::from_server_config(&state.config)
        .requires_auth();
    if authenticated {
        Ok(())
    } else {
        Err(ServerError::Forbidden(
            "llm_proxy_requires_authentication: the remote LLM proxy routes need REST \
             authentication (an API key or JWT) configured on this server"
                .to_string(),
        ))
    }
}

/// Decision Q29 (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication): refuse
/// to put a token value in a response that would cross a network in plain
/// HTTP, unless the server's `[llm-proxy] allow-plain-http` allows it.
///
/// A request that arrived on this server's own TLS listener
/// (`--rest-tls-dir`, [`crate::tls_serve::arrived_over_tls`]) is accepted. Any
/// other request is taken to have
/// arrived in plain HTTP from another host when
///
/// - its peer address is not a loopback address (or is unknown), or
/// - its peer is a loopback front end (a reverse proxy on this host) that
///   reports `http` in any `X-Forwarded-Proto` entry and whose
///   `X-Forwarded-For` is missing or has any entry that is not a loopback
///   address.
///
/// A loopback peer that reports nothing, or only `https`, is a local client
/// or a same-host front end that terminated TLS. Forwarding headers are
/// consulted only from a loopback peer (anyone else could set them), and
/// only to refuse: every `X-Forwarded-Proto` entry counts, so a client that
/// sends its own `https` cannot hide the front end's `http`; and every
/// `X-Forwarded-For` entry counts, because a front end appends the real
/// client to whatever the client sent, so a client's own `127.0.0.1` entry
/// cannot make it pass as local
/// (<https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/X-Forwarded-For#security_and_privacy_concerns>).
pub fn require_token_channel(
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
    allow_plain_http: bool,
) -> ServerResult<()> {
    if allow_plain_http || crate::tls_serve::arrived_over_tls(headers) {
        return Ok(());
    }
    let refused = |why: &str| {
        ServerError::Forbidden(format!(
            "llm_proxy_plain_http_refused: {why}, so the token in the response would cross the \
             network in clear text; reach the server over https:// (a TLS front end on this \
             host), or set [llm-proxy] allow-plain-http = true in the server configuration for \
             a network that protects the traffic itself"
        ))
    };
    let Some(peer) = peer else {
        return Err(refused("the request's peer address is unknown"));
    };
    if !peer.ip().to_canonical().is_loopback() {
        return Err(refused(
            "the request reached the server over plain HTTP from another host",
        ));
    }
    // Every comma-separated entry of every instance of a header, in order. A
    // value that is not visible ASCII yields one entry that matches nothing.
    let entries = |name: &str| -> Vec<String> {
        headers
            .get_all(name)
            .iter()
            .flat_map(|value| {
                value
                    .to_str()
                    .unwrap_or("\u{fffd}")
                    .split(',')
                    .map(|entry| entry.trim().to_string())
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    if entries("x-forwarded-proto")
        .iter()
        .any(|proto| proto.eq_ignore_ascii_case("http"))
    {
        let hops = entries("x-forwarded-for");
        let client_is_loopback = !hops.is_empty()
            && hops.iter().all(|hop| {
                hop.trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|hop| hop.to_canonical().is_loopback())
            });
        if !client_is_loopback {
            return Err(refused(
                "a front end on this host forwarded the request from a plain HTTP connection of \
                 another host",
            ));
        }
    }
    Ok(())
}

fn require_org_admin(principal: &AuthenticatedTenantPrincipal) -> ServerResult<()> {
    if principal.can_access_org_level_resources() {
        Ok(())
    } else {
        Err(ServerError::Forbidden(
            "llm_proxy_requires_operator: this action needs the organization owner or \
             operator role"
                .to_string(),
        ))
    }
}

fn parse_device_id(raw: &str) -> ServerResult<String> {
    ah_device_id::DeviceId::parse(raw.trim())
        .map(|device_id| device_id.as_str().to_string())
        .map_err(|_| {
            ServerError::BadRequest(
                "device_id must be 32 lowercase hexadecimal characters".to_string(),
            )
        })
}

/// A trimmed optional free-text field, bounded and without control
/// characters; empty means absent.
fn optional_text(value: Option<&str>, field: &str, max: usize) -> ServerResult<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.chars().count() > max || value.chars().any(char::is_control) {
        return Err(ServerError::BadRequest(format!(
            "{field} must be at most {max} characters without control characters"
        )));
    }
    Ok(Some(value.to_string()))
}

fn ttl_ms(seconds: u64) -> i64 {
    i64::try_from(seconds.saturating_mul(1000)).unwrap_or(i64::MAX)
}

fn kind_of(kind: ProxyTokenKind) -> LlmProxyTokenKind {
    match kind {
        ProxyTokenKind::Device => LlmProxyTokenKind::Device,
        ProxyTokenKind::Service => LlmProxyTokenKind::Service,
    }
}

fn summary(row: &ProxyTokenRow, now: i64) -> LlmProxyTokenSummary {
    LlmProxyTokenSummary {
        token_id: row.token_id.clone(),
        kind: kind_of(row.kind),
        device_id: row.device_id.clone(),
        label: row.label.clone(),
        user_id: row.user_id.clone(),
        created_at: time_of(row.created_at),
        expires_at: row.expires_at.map(time_of),
        revoked_at: row.revoked_at.map(time_of),
        device_revoked: row.device_revoked,
        active: row.is_active_at(now),
        scopes: row.scopes.clone(),
    }
}

/// Whether `principal` may see and revoke `row`: an organization owner or
/// operator any token, a member the device tokens they issued.
fn may_manage(principal: &AuthenticatedTenantPrincipal, row: &ProxyTokenRow) -> bool {
    principal.can_access_org_level_resources()
        || (row.kind == ProxyTokenKind::Device
            && row.user_id.is_some()
            && row.user_id == principal.user_id)
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/device-tokens",
    request_body = IssueDeviceTokenRequest,
    responses(
        (status = 201, description = "The token; its value appears in this response only", body = IssuedLlmProxyToken),
        (status = 400, description = "Malformed device id, label or lifetime"),
        (status = 401, description = "No authenticated session"),
        (status = 403, description = "The device is revoked (llm_proxy_device_revoked), the server has no REST authentication, or the request arrived over plain HTTP from another host (llm_proxy_plain_http_refused)")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/device-tokens`: issue a device proxy token.
pub async fn issue_device_token(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Json(request): Json<IssueDeviceTokenRequest>,
) -> ServerResult<(StatusCode, Json<IssuedLlmProxyToken>)> {
    require_authenticated_deployment(&state)?;
    require_token_channel(
        peer.map(|ConnectInfo(addr)| addr),
        &headers,
        state.config.llm_proxy_allow_plain_http,
    )?;
    let device_id = parse_device_id(&request.device_id)?;
    let label = optional_text(request.label.as_deref(), "label", MAX_LABEL_LEN)?;
    let ttl = request.expires_in_seconds.unwrap_or(DEFAULT_DEVICE_TOKEN_TTL_SECS);
    if !(MIN_TOKEN_TTL_SECS..=MAX_DEVICE_TOKEN_TTL_SECS).contains(&ttl) {
        return Err(ServerError::BadRequest(format!(
            "expires_in_seconds must be between {MIN_TOKEN_TTL_SECS} and \
             {MAX_DEVICE_TOKEN_TTL_SECS}"
        )));
    }
    let org_id = tenant.org_id().as_str();
    let token = mint_token(LLM_PROXY_DEVICE_TOKEN_PREFIX);
    let digest = token_sha256(&token);
    let token_id = uuid::Uuid::now_v7().to_string();
    let now = now_ms();
    let expires_at = now.saturating_add(ttl_ms(ttl));
    let inserted = store(&state)
        .insert_device_token(&NewProxyToken {
            token_id: &token_id,
            org_id,
            kind: ProxyTokenKind::Device,
            token_sha256: &digest,
            device_id: Some(&device_id),
            label: label.as_deref(),
            user_id: principal.user_id.as_deref(),
            created_at: now,
            expires_at: Some(expires_at),
            scopes: "",
        })
        .await?;
    if let Err(DeviceTokenRefusal::DeviceRevoked) = inserted {
        tracing::info!(target: "ah_audit", event = "llm_proxy_device_token_refused", org_id, %device_id, "device is revoked");
        return Err(ServerError::Forbidden(
            "llm_proxy_device_revoked: this device's proxy access is revoked; an operator \
             must allow it again before it can be issued a token"
                .to_string(),
        ));
    }
    tracing::info!(target: "ah_audit", event = "llm_proxy_device_token_issued", org_id, %device_id, %token_id, "issued a device proxy token");
    Ok((
        StatusCode::CREATED,
        Json(IssuedLlmProxyToken {
            token_id,
            token,
            kind: LlmProxyTokenKind::Device,
            device_id: Some(device_id),
            label,
            created_at: time_of(now),
            expires_at: Some(time_of(expires_at)),
        }),
    ))
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/service-tokens",
    request_body = IssueServiceTokenRequest,
    responses(
        (status = 201, description = "The proxy service token; its value appears in this response only", body = IssuedLlmProxyToken),
        (status = 400, description = "Malformed name or lifetime"),
        (status = 401, description = "No authenticated session"),
        (status = 403, description = "Not an organization owner or operator, the server has no REST authentication, or the request arrived over plain HTTP from another host (llm_proxy_plain_http_refused)")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/service-tokens`: mint a proxy service token.
pub async fn issue_service_token(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    peer: Option<ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Json(request): Json<IssueServiceTokenRequest>,
) -> ServerResult<(StatusCode, Json<IssuedLlmProxyToken>)> {
    require_authenticated_deployment(&state)?;
    require_token_channel(
        peer.map(|ConnectInfo(addr)| addr),
        &headers,
        state.config.llm_proxy_allow_plain_http,
    )?;
    require_org_admin(&principal)?;
    let name = optional_text(Some(&request.name), "name", MAX_LABEL_LEN)?
        .ok_or_else(|| ServerError::BadRequest("name must not be empty".to_string()))?;
    if let Some(ttl) = request.expires_in_seconds {
        if !(MIN_TOKEN_TTL_SECS..=MAX_SERVICE_TOKEN_TTL_SECS).contains(&ttl) {
            return Err(ServerError::BadRequest(format!(
                "expires_in_seconds must be between {MIN_TOKEN_TTL_SECS} and \
                 {MAX_SERVICE_TOKEN_TTL_SECS}"
            )));
        }
    }
    let scopes = service_token_scopes(&request.scopes)?;
    let org_id = tenant.org_id().as_str();
    let token = mint_token(LLM_PROXY_SERVICE_TOKEN_PREFIX);
    let digest = token_sha256(&token);
    let token_id = uuid::Uuid::now_v7().to_string();
    let now = now_ms();
    let expires_at = request.expires_in_seconds.map(|ttl| now.saturating_add(ttl_ms(ttl)));
    store(&state)
        .insert_service_token(&NewProxyToken {
            token_id: &token_id,
            org_id,
            kind: ProxyTokenKind::Service,
            token_sha256: &digest,
            device_id: None,
            label: Some(&name),
            user_id: principal.user_id.as_deref(),
            created_at: now,
            expires_at,
            scopes: &scopes,
        })
        .await?;
    tracing::info!(target: "ah_audit", event = "llm_proxy_service_token_issued", org_id, %token_id, "minted a proxy service token");
    Ok((
        StatusCode::CREATED,
        Json(IssuedLlmProxyToken {
            token_id,
            token,
            kind: LlmProxyTokenKind::Service,
            device_id: None,
            label: Some(name),
            created_at: time_of(now),
            expires_at: expires_at.map(time_of),
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/api/v1/llm-proxy/tokens",
    params(
        ("kind" = Option<String>, Query, description = "`device` or `service`"),
        ("device_id" = Option<String>, Query, description = "Only this device's tokens")
    ),
    responses(
        (status = 200, description = "Tokens visible to the caller, newest first; never a value", body = LlmProxyTokenList),
        (status = 401, description = "No authenticated session"),
        (status = 403, description = "The server has no REST authentication")
    ),
    tag = "llm-proxy"
)]
/// `GET /api/v1/llm-proxy/tokens`.
pub async fn list_tokens(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Query(query): Query<ListTokensQuery>,
) -> ServerResult<Json<LlmProxyTokenList>> {
    require_authenticated_deployment(&state)?;
    let device_id = query.device_id.as_deref().map(parse_device_id).transpose()?;
    let kind = query.kind.map(|kind| match kind {
        LlmProxyTokenKind::Device => ProxyTokenKind::Device,
        LlmProxyTokenKind::Service => ProxyTokenKind::Service,
    });
    let rows = store(&state)
        .list_tokens(
            tenant.org_id().as_str(),
            ProxyTokenFilter {
                kind,
                device_id: device_id.as_deref(),
                user_id: None,
            },
        )
        .await?;
    let now = now_ms();
    Ok(Json(LlmProxyTokenList {
        tokens: rows
            .iter()
            .filter(|row| may_manage(&principal, row))
            .map(|row| summary(row, now))
            .collect(),
    }))
}

#[utoipa::path(
    delete,
    path = "/api/v1/llm-proxy/tokens/{token_id}",
    params(("token_id" = String, Path, description = "The token id")),
    responses(
        (status = 200, description = "The token, now revoked", body = LlmProxyTokenSummary),
        (status = 401, description = "No authenticated session"),
        (status = 404, description = "No such token visible to the caller")
    ),
    tag = "llm-proxy"
)]
/// `DELETE /api/v1/llm-proxy/tokens/{token_id}`: revoke a token.
pub async fn revoke_token(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(token_id): Path<String>,
) -> ServerResult<Json<LlmProxyTokenSummary>> {
    require_authenticated_deployment(&state)?;
    let org_id = tenant.org_id().as_str();
    let store = store(&state);
    let not_found = || ServerError::NotFound(format!("llm proxy token '{token_id}' not found"));
    let row = store.get_token(org_id, &token_id).await?.ok_or_else(not_found)?;
    // Another user's token answers like a missing one, so ids cannot be
    // probed.
    if !may_manage(&principal, &row) {
        return Err(not_found());
    }
    let now = now_ms();
    if store.revoke_token(org_id, &token_id, now, "revoked by user").await? {
        tracing::info!(target: "ah_audit", event = "llm_proxy_token_revoked", org_id, %token_id, "revoked a proxy token");
    }
    let row = store.get_token(org_id, &token_id).await?.ok_or_else(not_found)?;
    Ok(Json(summary(&row, now)))
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/devices/{device_id}/revoke",
    params(("device_id" = String, Path, description = "The device id (32 lowercase hex)")),
    request_body(content = RevokeLlmProxyDeviceRequest, description = "Optional reason"),
    responses(
        (status = 200, description = "The device is revoked and its tokens with it", body = LlmProxyDeviceState),
        (status = 400, description = "Malformed device id or reason"),
        (status = 401, description = "No authenticated session"),
        (status = 403, description = "Not an organization owner or operator")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/devices/{device_id}/revoke`.
pub async fn revoke_device(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(device_id): Path<String>,
    request: Option<Json<RevokeLlmProxyDeviceRequest>>,
) -> ServerResult<Json<LlmProxyDeviceState>> {
    require_authenticated_deployment(&state)?;
    require_org_admin(&principal)?;
    let device_id = parse_device_id(&device_id)?;
    let reason = optional_text(
        request.as_ref().and_then(|Json(request)| request.reason.as_deref()),
        "reason",
        MAX_REASON_LEN,
    )?;
    let org_id = tenant.org_id().as_str();
    let store = store(&state);
    let tokens_revoked = store
        .revoke_device(
            org_id,
            &device_id,
            now_ms(),
            principal.user_id.as_deref(),
            reason.as_deref(),
        )
        .await?;
    let record = store.revoked_device(org_id, &device_id).await?;
    tracing::info!(target: "ah_audit", event = "llm_proxy_device_revoked", org_id, %device_id, tokens_revoked, "revoked a device's proxy access");
    Ok(Json(LlmProxyDeviceState {
        device_id,
        revoked: record.is_some(),
        revoked_at: record.map(|record| time_of(record.revoked_at)),
        tokens_revoked,
    }))
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/devices/{device_id}/allow",
    params(("device_id" = String, Path, description = "The device id (32 lowercase hex)")),
    responses(
        (status = 200, description = "The device may be issued tokens again; its revoked tokens stay revoked", body = LlmProxyDeviceState),
        (status = 400, description = "Malformed device id"),
        (status = 401, description = "No authenticated session"),
        (status = 403, description = "Not an organization owner or operator")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/devices/{device_id}/allow`.
pub async fn allow_device(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(device_id): Path<String>,
) -> ServerResult<Json<LlmProxyDeviceState>> {
    require_authenticated_deployment(&state)?;
    require_org_admin(&principal)?;
    let device_id = parse_device_id(&device_id)?;
    let org_id = tenant.org_id().as_str();
    if store(&state).allow_device(org_id, &device_id).await? {
        tracing::info!(target: "ah_audit", event = "llm_proxy_device_allowed", org_id, %device_id, "allowed a device's proxy access again");
    }
    Ok(Json(LlmProxyDeviceState {
        device_id,
        revoked: false,
        revoked_at: None,
        tokens_revoked: 0,
    }))
}

/// The scopes of a service token to mint, space-separated as stored: each
/// one known ([`SERVICE_TOKEN_SCOPES`]), each once.
fn service_token_scopes(requested: &[String]) -> ServerResult<String> {
    let mut scopes: Vec<&str> = Vec::new();
    for scope in requested.iter().map(|scope| scope.trim()) {
        if !SERVICE_TOKEN_SCOPES.contains(&scope) {
            return Err(ServerError::BadRequest(format!(
                "unknown service token scope {scope:?}; known: {}",
                SERVICE_TOKEN_SCOPES.join(", ")
            )));
        }
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    Ok(scopes.join(" "))
}

/// The proxy a service-token request comes from.
pub(crate) struct ServiceCaller {
    pub(crate) org_id: String,
    pub(crate) token_id: String,
    /// The token's scopes.
    pub(crate) scopes: Vec<String>,
}

/// Authenticate a service-token request: `Authorization: Bearer ahps_…`
/// naming an active service token. Everything else is `401`.
pub(crate) async fn authenticate_service(
    state: &AppState,
    headers: &HeaderMap,
) -> ServerResult<ServiceCaller> {
    let refused = || {
        ServerError::Auth(
            "llm_proxy_service_token_required: this route accepts only an active proxy \
             service token (Authorization: Bearer ahps_...)"
                .to_string(),
        )
    };
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|token| token.starts_with(LLM_PROXY_SERVICE_TOKEN_PREFIX))
        .filter(|token| token.len() <= MAX_TOKEN_LEN)
        .ok_or_else(refused)?;
    let row = read_store(state).lookup(&token_sha256(token)).await?.ok_or_else(refused)?;
    if row.kind != ProxyTokenKind::Service || !row.is_active_at(now_ms()) {
        return Err(refused());
    }
    Ok(ServiceCaller {
        org_id: row.org_id,
        token_id: row.token_id,
        scopes: row.scopes,
    })
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/tokens/introspect",
    request_body = LlmProxyIntrospectionRequest,
    responses(
        (status = 200, description = "Whether the device token is active; inactive tokens carry only the reason", body = LlmProxyIntrospectionResponse),
        (status = 401, description = "Not an active proxy service token")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/tokens/introspect`: the proxy asks whether a
/// device token is active.
pub async fn introspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LlmProxyIntrospectionRequest>,
) -> ServerResult<Json<LlmProxyIntrospectionResponse>> {
    let caller = authenticate_service(&state, &headers).await?;
    let token = request.token.trim();
    // Only a device token's shape can name a device token; a service token
    // (or anything else) introspects as unknown without a lookup.
    if !token.starts_with(LLM_PROXY_DEVICE_TOKEN_PREFIX) || token.len() > MAX_TOKEN_LEN {
        return Ok(Json(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Unknown,
        )));
    }
    let Some(row) = read_store(&state).lookup(&token_sha256(token)).await? else {
        return Ok(Json(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Unknown,
        )));
    };
    // Another organization's token is invisible to this proxy.
    if row.kind != ProxyTokenKind::Device || row.org_id != caller.org_id {
        return Ok(Json(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Unknown,
        )));
    }
    let now = now_ms();
    if row.revoked_at.is_some() || row.device_revoked {
        return Ok(Json(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Revoked,
        )));
    }
    if !row.is_active_at(now) {
        return Ok(Json(LlmProxyIntrospectionResponse::inactive(
            LlmProxyInactiveReason::Expired,
        )));
    }
    Ok(Json(LlmProxyIntrospectionResponse {
        active: true,
        reason: None,
        token_id: Some(row.token_id),
        device_id: row.device_id,
        user_id: row.user_id,
        org_id: Some(row.org_id),
        expires_at: row.expires_at.map(time_of),
    }))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_registration(request: &LlmProxyRegistrationRequest) -> ServerResult<()> {
    let bad = |message: &str| Err(ServerError::BadRequest(message.to_string()));
    if request.url.len() > MAX_URL_LEN {
        return bad("url is too long");
    }
    match url::Url::parse(&request.url) {
        Ok(url) if url.scheme() == "https" && url.host_str().is_some() => {}
        _ => return bad("url must be an https:// URL with a host"),
    }
    if !is_sha256_hex(&request.sha256) {
        return bad("sha256 must be 64 lowercase hexadecimal characters");
    }
    let constraints = &request.name_constraints;
    for list in [
        &constraints.permitted_dns,
        &constraints.permitted_ip,
        &constraints.excluded_dns,
        &constraints.excluded_ip,
    ] {
        if list.len() > MAX_CONSTRAINT_ENTRIES
            || list.iter().any(|entry| {
                entry.is_empty()
                    || entry.len() > MAX_CONSTRAINT_LEN
                    || entry.chars().any(|c| c.is_control() || c.is_whitespace())
            })
        {
            return bad(
                "name_constraints entries must be 1-253 printable characters, at most 256 per list",
            );
        }
    }
    if constraints.permitted_dns.is_empty() {
        return bad(
            "name_constraints.permitted_dns must not be empty: the proxy CA is name-constrained",
        );
    }
    validate_custody(request)?;
    Ok(())
}

/// A vault device id: 1-128 lowercase hexadecimal characters (enrollment
/// draws 128 random bits, 32 characters).
fn is_device_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CUSTODY_NAME_LEN
        && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// An agent or account name: 1-128 printable characters, no whitespace.
fn is_custody_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CUSTODY_NAME_LEN
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The custody fields of a registration: the store the proxy serves and the
/// rotating logins it holds (`specs/REST-Service/API.md`,
/// `PUT /api/v1/llm-proxy/registration`). `held_accounts` names a vault's
/// accounts, so it means nothing without the vault it belongs to.
fn validate_custody(request: &LlmProxyRegistrationRequest) -> ServerResult<()> {
    let bad = |message: &str| Err(ServerError::BadRequest(message.to_string()));
    if let Some(device) = &request.vault_device {
        if !is_device_id(device) {
            return bad("vault_device must be 1-128 lowercase hexadecimal characters");
        }
    }
    if let Some(fingerprint) = &request.vault_fingerprint {
        if !is_sha256_hex(fingerprint) {
            return bad("vault_fingerprint must be 64 lowercase hexadecimal characters");
        }
    }
    // Decisions Q75 and Q86: states from fixed lists, nothing else.
    if let Some(custodian) = &request.custodian {
        if !["fresh", "stale", "missing"].contains(&custodian.limit_view.as_str()) {
            return bad("custodian.limit_view must be fresh, stale or missing");
        }
        if !["ok", "stale", "failing", "never"].contains(&custodian.custodian_sync.as_str()) {
            return bad("custodian.custodian_sync must be ok, stale, failing or never");
        }
        if custodian.limit_view_note.as_deref().is_some_and(|note| {
            !["written", "no_sync_server", "sync_server_unreachable"].contains(&note)
        }) {
            return bad(
                "custodian.limit_view_note must be written, no_sync_server or \
                 sync_server_unreachable",
            );
        }
    }
    if request.held_accounts.is_empty() {
        return Ok(());
    }
    if request.vault_device.is_none() || request.vault_fingerprint.is_none() {
        return bad("held_accounts requires vault_device and vault_fingerprint");
    }
    if request.held_accounts.len() > MAX_HELD_ACCOUNTS {
        return bad("held_accounts must have at most 512 entries");
    }
    for held in &request.held_accounts {
        if !is_custody_name(&held.agent) || !is_custody_name(&held.account) {
            return bad(
                "held_accounts agent and account must be 1-128 printable characters without \
                 whitespace",
            );
        }
        if !is_device_id(&held.holder_device) {
            return bad(
                "held_accounts holder_device must be 1-128 lowercase hexadecimal characters",
            );
        }
    }
    Ok(())
}

/// The stored form of the custody fields (the `custody` column), `None` when
/// the proxy reported none.
#[derive(Debug, Default, serde::Serialize, Deserialize)]
struct StoredCustody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    held_accounts: Vec<LlmProxyHeldAccount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custodian: Option<ah_rest_api_contract::LlmProxyCustodianHealth>,
}

fn custody_json(request: &LlmProxyRegistrationRequest) -> ServerResult<Option<String>> {
    if request.vault_device.is_none()
        && request.vault_fingerprint.is_none()
        && request.held_accounts.is_empty()
        && request.custodian.is_none()
    {
        return Ok(None);
    }
    serde_json::to_string(&StoredCustody {
        vault_device: request.vault_device.clone(),
        vault_fingerprint: request.vault_fingerprint.clone(),
        held_accounts: request.held_accounts.clone(),
        custodian: request.custodian.clone(),
    })
    .map(Some)
    .map_err(|error| ServerError::Internal(format!("serialize registration custody: {error}")))
}

fn rfc3339(time: &DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn registration_of(row: ProxyRegistrationRow) -> ServerResult<LlmProxyRegistration> {
    let parse_time = |value: &str| {
        DateTime::parse_from_rfc3339(value)
            .map(|time| time.with_timezone(&Utc))
            .map_err(|_| {
                ServerError::Internal(
                    "stored llm proxy registration has a malformed time".to_string(),
                )
            })
    };
    let name_constraints: LlmProxyNameConstraints = serde_json::from_str(&row.name_constraints)
        .map_err(|_| {
            ServerError::Internal(
                "stored llm proxy registration has malformed name constraints".to_string(),
            )
        })?;
    let custody: StoredCustody = match row.custody.as_deref() {
        None => StoredCustody::default(),
        Some(text) => serde_json::from_str(text).map_err(|_| {
            ServerError::Internal(
                "stored llm proxy registration has a malformed custody record".to_string(),
            )
        })?,
    };
    Ok(LlmProxyRegistration {
        url: row.url,
        sha256: row.ca_sha256,
        not_after: parse_time(&row.not_after)?,
        rotated_at: parse_time(&row.rotated_at)?,
        name_constraints,
        updated_at: time_of(row.updated_at),
        vault_device: custody.vault_device,
        vault_fingerprint: custody.vault_fingerprint,
        held_accounts: custody.held_accounts,
        custodian: custody.custodian,
    })
}

#[utoipa::path(
    put,
    path = "/api/v1/llm-proxy/registration",
    request_body = LlmProxyRegistrationRequest,
    responses(
        (status = 200, description = "The stored fingerprint report", body = LlmProxyRegistration),
        (status = 400, description = "Malformed report"),
        (status = 401, description = "Not an active proxy service token")
    ),
    tag = "llm-proxy"
)]
/// `PUT /api/v1/llm-proxy/registration`: the proxy pushes its CA
/// fingerprint report.
pub async fn put_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<LlmProxyRegistrationRequest>,
) -> ServerResult<Json<LlmProxyRegistration>> {
    let caller = authenticate_service(&state, &headers).await?;
    validate_registration(&request)?;
    let row = ProxyRegistrationRow {
        org_id: caller.org_id.clone(),
        url: request.url.clone(),
        ca_sha256: request.sha256.clone(),
        not_after: rfc3339(&request.not_after),
        rotated_at: rfc3339(&request.rotated_at),
        name_constraints: serde_json::to_string(&request.name_constraints).map_err(|error| {
            ServerError::Internal(format!("serialize name constraints: {error}"))
        })?,
        service_token_id: caller.token_id.clone(),
        updated_at: now_ms(),
        custody: custody_json(&request)?,
    };
    store(&state).upsert_registration(&row).await?;
    tracing::info!(
        target: "ah_audit",
        event = "llm_proxy_registration_pushed",
        org_id = %caller.org_id,
        service_token_id = %caller.token_id,
        ca_sha256 = %request.sha256,
        held_accounts = request.held_accounts.len(),
        "stored the remote proxy's CA fingerprint report"
    );
    Ok(Json(registration_of(row)?))
}

#[utoipa::path(
    get,
    path = "/api/v1/llm-proxy/registration",
    responses(
        (status = 200, description = "The proxy's CA fingerprint report", body = LlmProxyRegistration),
        (status = 401, description = "No authenticated session"),
        (status = 404, description = "No proxy has registered")
    ),
    tag = "llm-proxy"
)]
/// `GET /api/v1/llm-proxy/registration`: the fingerprint report, for a
/// device's authenticated session.
///
/// Read on the database's read pool ([`read_store`]): every launch that needs
/// the proxy reads it, and through the writer pool it queued behind every
/// writer waiting for SQLite's write lock, past the launcher's 30 s budget
/// whenever the hub was busy (production, 2026-11-27 to 11-29).
pub async fn get_registration(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<LlmProxyRegistration>> {
    require_authenticated_deployment(&state)?;
    let row = read_store(&state)
        .registration(tenant.org_id().as_str())
        .await?
        .ok_or_else(|| ServerError::NotFound("no remote LLM proxy has registered".to_string()))?;
    Ok(Json(registration_of(row)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GET /api/v1/llm-proxy/registration` answers with every connection of
    /// the writer pool held (production, 2026-11-27 to 11-29: launches gave
    /// up after 30 s while writers held them). It reads one connection of
    /// the read pool, and takes no writer-pool connection: every one is held
    /// for the whole call, so a single acquisition would wait out the pool's
    /// acquire timeout (30 s) instead of answering within the second. Revert
    /// check: the same read through the writer pool gets no answer while it
    /// is held. A rotation (the write `PUT /llm-proxy/registration` makes)
    /// committed through the writer pool is what the next GET answers, from
    /// the read pool, with the writer pool held again: a WAL reader sees
    /// every committed transaction.
    ///
    /// @tag ah-rest-server
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_registration_answers_with_the_writer_pool_held() {
        let tmp = tempfile::tempdir().expect("a temporary directory");
        let config = crate::ServerConfig {
            api_key: Some("registration-test-key".to_string()),
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.db = std::sync::Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &tmp.path().join("hub.sqlite"),
                &Default::default(),
            )
            .await
            .expect("a file database"),
        );
        assert!(
            !std::ptr::eq(state.db.pool(), state.db.read_pool()),
            "a file database has a read pool of its own"
        );
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let registration = |url: &str, updated_at: i64| ah_local_db::ProxyRegistrationRow {
            org_id: org.to_string(),
            url: url.to_string(),
            ca_sha256: "ab".repeat(32),
            not_after: "2027-11-29T00:00:00Z".to_string(),
            rotated_at: "2026-11-29T00:00:00Z".to_string(),
            name_constraints: "{}".to_string(),
            service_token_id: "svc-1".to_string(),
            updated_at,
            custody: None,
        };
        // The write `put_registration` makes, through the writer pool.
        store(&state)
            .upsert_registration(&registration("https://proxy.test:8443", 1))
            .await
            .expect("the registration");

        let pool = state.db.pool();
        let hold = || async {
            let mut held = Vec::new();
            for _ in 0..pool.options().get_max_connections() {
                held.push(pool.acquire().await.expect("a writer-pool connection"));
            }
            held
        };
        let get = || {
            tokio::time::timeout(
                Duration::from_secs(1),
                get_registration(Extension(TenantContext::default()), State(state.clone())),
            )
        };
        let held = hold().await;
        let answer = get()
            .await
            .expect("answered with the writer pool held")
            .expect("the registration");
        assert_eq!(answer.0.url, "https://proxy.test:8443");

        assert!(
            tokio::time::timeout(Duration::from_secs(1), store(&state).registration(org))
                .await
                .is_err(),
            "the revert check: through the writer pool it waits"
        );
        drop(held);

        // A rotation, then the GET with the writer pool held again.
        store(&state)
            .upsert_registration(&registration("https://rotated.test:9443", 2))
            .await
            .expect("the rotation");
        let held = hold().await;
        let answer = get()
            .await
            .expect("answered with the writer pool held")
            .expect("the registration");
        assert_eq!(
            answer.0.url, "https://rotated.test:9443",
            "the GET after the rotation reads the new row from the read pool"
        );
        drop(held);
    }

    /// The hub's log of usage posts (`specs/REST-Service/API.md`
    /// `POST /api/v1/llm-proxy/usage`, "Diagnostics"): a failed post, a slow
    /// one (at [`USAGE_POST_SLOW`] and over) and one dropped before it was
    /// answered are each logged at warn level with the latency and the item
    /// count; a post answered under the threshold is not logged as slow.
    #[tracing_test::traced_test]
    #[test]
    #[serial_test::parallel(env)]
    fn failed_slow_and_dropped_usage_posts_are_logged_with_latency_and_items() {
        let answer = |accepted, refused| {
            Ok(Json(ah_rest_api_contract::LlmProxyUsageAccepted {
                accepted,
                refused,
            }))
        };
        log_usage_post(
            &Err(ServerError::Auth("not a service token".into())),
            7,
            Duration::from_millis(15),
        );
        log_usage_post(&answer(3, 1), 4, USAGE_POST_SLOW);
        log_usage_post(&answer(5, 0), 5, USAGE_POST_SLOW - Duration::from_millis(1));
        {
            let _abandoned = UsagePostLog::start(9);
        }
        UsagePostLog::start(6).finish(&answer(6, 0));
        logs_assert(|lines: &[&str]| {
            let warn = |needle: &str| {
                lines
                    .iter()
                    .filter(|line| line.contains(" WARN ") && line.contains(needle))
                    .copied()
                    .collect::<Vec<_>>()
            };
            let failed = warn("usage post failed");
            let slow = warn("usage post was slow");
            let dropped = warn("dropped before the hub answered");
            if failed.len() != 1
                || !failed[0].contains("latency_ms=15")
                || !failed[0].contains("items=7")
                || !failed[0].contains("not a service token")
            {
                return Err(format!("the failed post: {failed:?}"));
            }
            if slow.len() != 1
                || !slow[0].contains("latency_ms=2000")
                || !slow[0].contains("items=4")
                || !slow[0].contains("accepted=3")
            {
                return Err(format!("only the post at the threshold is slow: {slow:?}"));
            }
            if dropped.len() != 1 || !dropped[0].contains("items=9") {
                return Err(format!("the dropped post: {dropped:?}"));
            }
            let quiet = lines
                .iter()
                .filter(|line| line.contains("took a remote proxy's usage post"))
                .count();
            if quiet != 2 {
                return Err(format!(
                    "two posts under the threshold at debug, got {quiet}"
                ));
            }
            Ok(())
        });
    }

    /// Decision Q29: the token-issuing routes' channel rule.
    #[test]
    #[serial_test::parallel(env)]
    fn token_channel_refuses_plain_http_from_another_host() {
        let none = HeaderMap::new();
        let peer = |addr: &str| Some(addr.parse::<std::net::SocketAddr>().expect("addr"));
        let refused = |result: ServerResult<()>| {
            matches!(result, Err(ServerError::Forbidden(message))
                if message.starts_with("llm_proxy_plain_http_refused"))
        };
        // Loopback peers (IPv4, IPv6, IPv4-mapped) are local clients or a
        // same-host TLS front end.
        for addr in [
            "127.0.0.1:5000",
            "127.8.9.10:5000",
            "[::1]:5000",
            "[::ffff:127.0.0.1]:5000",
        ] {
            assert!(
                require_token_channel(peer(addr), &none, false).is_ok(),
                "{addr}"
            );
        }
        // Another host, or an unknown peer, is refused...
        for addr in [
            "198.51.100.7:5000",
            "[2001:db8::7]:5000",
            "[::ffff:198.51.100.7]:5000",
        ] {
            assert!(
                refused(require_token_channel(peer(addr), &none, false)),
                "{addr}"
            );
        }
        assert!(refused(require_token_channel(None, &none, false)));
        // ...unless the operator allows plain HTTP.
        assert!(require_token_channel(peer("198.51.100.7:5000"), &none, true).is_ok());
        assert!(require_token_channel(None, &none, true).is_ok());

        // A same-host front end that says the client used plain HTTP from
        // another host is refused; from a loopback client, or over https,
        // it is not.
        let forwarded = |proto: &str, client: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-proto", proto.parse().expect("header"));
            if let Some(client) = client {
                headers.insert("x-forwarded-for", client.parse().expect("header"));
            }
            headers
        };
        let local = peer("127.0.0.1:5000");
        assert!(refused(require_token_channel(
            local,
            &forwarded("http", Some("198.51.100.7, 127.0.0.1")),
            false
        )));
        assert!(refused(require_token_channel(
            local,
            &forwarded("HTTP", None),
            false
        )));
        // A remote client cannot pass as local by sending its own
        // `X-Forwarded-For: 127.0.0.1`: the front end appends the real client
        // (to the same value or as another header instance).
        assert!(refused(require_token_channel(
            local,
            &forwarded("http", Some("127.0.0.1, 198.51.100.7")),
            false
        )));
        let mut spoofed = forwarded("http", Some("127.0.0.1"));
        spoofed.append("x-forwarded-for", "198.51.100.7".parse().expect("header"));
        assert!(refused(require_token_channel(local, &spoofed, false)));
        assert!(refused(require_token_channel(
            local,
            &forwarded("http", Some("127.0.0.1, not-an-address")),
            false
        )));
        // Nor hide the front end's `http` behind an `https` of its own, in
        // the same value or another header instance.
        assert!(refused(require_token_channel(
            local,
            &forwarded("https, http", Some("198.51.100.7")),
            false
        )));
        let mut hidden = forwarded("https", Some("198.51.100.7"));
        hidden.append("x-forwarded-proto", "http".parse().expect("header"));
        assert!(refused(require_token_channel(local, &hidden, false)));
        // A chain of local hops is local.
        assert!(
            require_token_channel(local, &forwarded("http", Some("127.0.0.1, ::1")), false).is_ok()
        );
        assert!(require_token_channel(local, &forwarded("http", Some("127.0.0.1")), false).is_ok());
        assert!(require_token_channel(local, &forwarded("http", Some("[::1]")), false).is_ok());
        assert!(
            require_token_channel(local, &forwarded("https", Some("198.51.100.7")), false).is_ok()
        );
        assert!(
            require_token_channel(local, &forwarded("http", Some("198.51.100.7")), true).is_ok()
        );
        // Forwarding headers from a non-loopback peer change nothing.
        assert!(refused(require_token_channel(
            peer("198.51.100.7:5000"),
            &forwarded("https", Some("127.0.0.1")),
            false
        )));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn minted_tokens_have_the_prefix_and_256_bits() {
        let a = mint_token(LLM_PROXY_DEVICE_TOKEN_PREFIX);
        let b = mint_token(LLM_PROXY_DEVICE_TOKEN_PREFIX);
        assert_ne!(a, b);
        let body = a.strip_prefix("ahpx_").expect("prefix");
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(body)
                .expect("base64url")
                .len(),
            32
        );
        assert_eq!(token_sha256(&a).len(), 64);
    }

    fn registration(url: &str, sha256: &str, dns: &[&str]) -> LlmProxyRegistrationRequest {
        LlmProxyRegistrationRequest {
            url: url.into(),
            sha256: sha256.into(),
            not_after: Utc::now(),
            rotated_at: Utc::now(),
            name_constraints: LlmProxyNameConstraints {
                permitted_dns: dns.iter().map(|s| s.to_string()).collect(),
                ..Default::default()
            },
            vault_device: None,
            vault_fingerprint: None,
            held_accounts: Vec::new(),
            custodian: None,
        }
    }

    fn held(agent: &str, account: &str, device: &str) -> LlmProxyHeldAccount {
        LlmProxyHeldAccount {
            agent: agent.into(),
            account: account.into(),
            holder_device: device.into(),
            since: Utc::now(),
            state: ah_rest_api_contract::LlmProxyHeldState::Ok,
            state_changed_at: Utc::now(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn custody_validation_and_storage() {
        let sha = "a".repeat(64);
        let device = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
        let base = || registration("https://proxy.example.com", &sha, &["chatgpt.com"]);

        let none = base();
        assert!(validate_registration(&none).is_ok());
        assert_eq!(custody_json(&none).unwrap(), None, "no custody, no column");

        let mut full = base();
        full.vault_device = Some(device.into());
        full.vault_fingerprint = Some("b".repeat(64));
        full.held_accounts = vec![held("codex", "work", device)];
        assert!(validate_registration(&full).is_ok());
        let stored = custody_json(&full).unwrap().expect("custody column");
        let row = ProxyRegistrationRow {
            org_id: "org".into(),
            url: full.url.clone(),
            ca_sha256: sha.clone(),
            not_after: rfc3339(&full.not_after),
            rotated_at: rfc3339(&full.rotated_at),
            name_constraints: serde_json::to_string(&full.name_constraints).unwrap(),
            service_token_id: "svc".into(),
            updated_at: 0,
            custody: Some(stored),
        };
        let read = registration_of(row).unwrap();
        assert_eq!(read.vault_device, full.vault_device);
        assert_eq!(read.vault_fingerprint, full.vault_fingerprint);
        assert_eq!(read.held_accounts, full.held_accounts);

        let mut orphan = base();
        orphan.held_accounts = vec![held("codex", "work", device)];
        assert!(
            validate_registration(&orphan).is_err(),
            "held_accounts without its vault"
        );

        for (field, value) in [
            ("vault_device", "ABCDEF"),
            ("vault_device", ""),
            ("vault_fingerprint", "abc"),
        ] {
            let mut bad = full.clone();
            match field {
                "vault_device" => bad.vault_device = Some(value.into()),
                _ => bad.vault_fingerprint = Some(value.into()),
            }
            assert!(validate_registration(&bad).is_err(), "{field} = {value:?}");
        }
        let mut bad_name = full.clone();
        bad_name.held_accounts = vec![held("codex", "a b", device)];
        assert!(validate_registration(&bad_name).is_err());
        let mut bad_holder = full.clone();
        bad_holder.held_accounts = vec![held("codex", "work", "not-hex")];
        assert!(validate_registration(&bad_holder).is_err());
        let mut too_many = full.clone();
        too_many.held_accounts = (0..=MAX_HELD_ACCOUNTS)
            .map(|index| held("codex", &format!("a{index}"), device))
            .collect();
        assert!(validate_registration(&too_many).is_err());
    }

    /// Decisions Q75 and Q86: the custodian's health is stored and read
    /// back; a state outside its list is refused.
    #[test]
    #[serial_test::parallel(env)]
    fn custodian_health_is_validated_and_stored() {
        let sha = "a".repeat(64);
        let health = |view: &str, sync: &str, note: Option<&str>| {
            let mut request = registration("https://proxy.example.com", &sha, &["chatgpt.com"]);
            request.vault_device = Some("0a1b2c3d4e5f60718293a4b5c6d7e8f9".into());
            request.vault_fingerprint = Some("b".repeat(64));
            request.custodian = Some(ah_rest_api_contract::LlmProxyCustodianHealth {
                limit_view: view.into(),
                limit_view_written_at: Some(Utc::now()),
                limit_view_note: note.map(str::to_string),
                custodian_sync: sync.into(),
                custodian_sync_succeeded_at: None,
            });
            request
        };
        let good = health("stale", "failing", Some("sync_server_unreachable"));
        assert!(validate_registration(&good).is_ok());
        let row = ProxyRegistrationRow {
            org_id: "org".into(),
            url: good.url.clone(),
            ca_sha256: sha.clone(),
            not_after: rfc3339(&good.not_after),
            rotated_at: rfc3339(&good.rotated_at),
            name_constraints: serde_json::to_string(&good.name_constraints).unwrap(),
            service_token_id: "svc".into(),
            updated_at: 0,
            custody: custody_json(&good).unwrap(),
        };
        assert_eq!(registration_of(row).unwrap().custodian, good.custodian);
        for bad in [
            health("old", "ok", None),
            health("fresh", "fine", None),
            health("fresh", "ok", Some("anything")),
        ] {
            assert!(validate_registration(&bad).is_err(), "{:?}", bad.custodian);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn registration_validation() {
        let sha = "a".repeat(64);
        assert!(
            validate_registration(&registration(
                "https://proxy.example.com:18443",
                &sha,
                &["api.anthropic.com"]
            ))
            .is_ok()
        );
        assert!(
            validate_registration(&registration("http://proxy.example.com", &sha, &["x"])).is_err()
        );
        assert!(
            validate_registration(&registration(
                "https://proxy.example.com",
                &"A".repeat(64),
                &["x"]
            ))
            .is_err()
        );
        assert!(
            validate_registration(&registration("https://proxy.example.com", &sha, &[])).is_err()
        );
        assert!(
            validate_registration(&registration("https://proxy.example.com", &sha, &["a b"]))
                .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rfc3339_round_trips_at_full_precision() {
        let time = DateTime::parse_from_rfc3339("2026-10-17T10:00:00.123456789Z")
            .unwrap()
            .with_timezone(&Utc);
        let text = rfc3339(&time);
        assert_eq!(DateTime::parse_from_rfc3339(&text).unwrap(), time);
    }
}

#[utoipa::path(
    post,
    path = "/api/v1/llm-proxy/usage",
    request_body = ah_rest_api_contract::LlmProxyUsageBatch,
    responses(
        (status = 200, description = "The items the hub forwards", body = ah_rest_api_contract::LlmProxyUsageAccepted),
        (status = 400, description = "Malformed batch"),
        (status = 401, description = "Not an active proxy service token"),
        (status = 403, description = "The service token lacks the llm-usage:write scope")
    ),
    tag = "llm-proxy"
)]
/// `POST /api/v1/llm-proxy/usage`: the remote proxy's usage records
/// (`specs/LLM-Request-Capture.md` LRC-AREQ1). Each item announces a capture
/// session or carries the usage record of one request served under it; the
/// hub forwards the records on their session's event stream
/// ([`crate::proxy_usage`]) to callers of the token's organization. The
/// whole batch is refused when one item is malformed, so a proxy never
/// learns that part of it was taken.
///
/// A post that fails, is slow ([`USAGE_POST_SLOW`]) or is dropped before the
/// hub answers is logged with its latency and item count ([`UsagePostLog`]).
pub async fn post_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(batch): Json<ah_rest_api_contract::LlmProxyUsageBatch>,
) -> ServerResult<Json<ah_rest_api_contract::LlmProxyUsageAccepted>> {
    let log = UsagePostLog::start(batch.items.len());
    let result = take_usage_batch(&state, &headers, batch).await;
    log.finish(&result);
    result
}

/// A usage post that takes this long or longer is logged as slow: a fifth of
/// the remote proxy's 10-second limit on a request to the hub
/// (`llm_api_proxy::remote::server_verifier::DEFAULT_SERVER_TIMEOUT`), so the
/// hub's log shows posts drifting toward that limit well before the proxy
/// gives up on one (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`).
pub const USAGE_POST_SLOW: Duration = Duration::from_secs(2);

/// The log of one `POST /api/v1/llm-proxy/usage`: its latency and item count,
/// at warn level when the post failed, was slow, or was dropped unanswered
/// (the client gave up or disconnected before the hub answered, and the
/// server dropped the handler), at debug level otherwise.
pub(crate) struct UsagePostLog {
    started: Instant,
    items: usize,
    finished: bool,
}

impl UsagePostLog {
    pub(crate) fn start(items: usize) -> Self {
        Self {
            started: Instant::now(),
            items,
            finished: false,
        }
    }

    /// Log the post's answer.
    pub(crate) fn finish(
        mut self,
        result: &ServerResult<Json<ah_rest_api_contract::LlmProxyUsageAccepted>>,
    ) {
        self.finished = true;
        log_usage_post(result, self.items, self.started.elapsed());
    }
}

impl Drop for UsagePostLog {
    fn drop(&mut self) {
        if !self.finished {
            tracing::warn!(
                latency_ms = duration_ms(self.started.elapsed()),
                items = self.items,
                "a remote proxy's usage post was dropped before the hub answered \
                 (the proxy gave up or disconnected); items already attached stay"
            );
        }
    }
}

fn duration_ms(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// Log a usage post of `items` items that answered `result` after `elapsed`
/// (see [`UsagePostLog`]).
fn log_usage_post(
    result: &ServerResult<Json<ah_rest_api_contract::LlmProxyUsageAccepted>>,
    items: usize,
    elapsed: Duration,
) {
    let latency_ms = duration_ms(elapsed);
    match result {
        Err(error) => tracing::warn!(
            latency_ms,
            items,
            error = %error,
            "a remote proxy's usage post failed"
        ),
        Ok(Json(answer)) if elapsed >= USAGE_POST_SLOW => tracing::warn!(
            latency_ms,
            items,
            accepted = answer.accepted,
            refused = answer.refused,
            slow_after_ms = duration_ms(USAGE_POST_SLOW),
            "a remote proxy's usage post was slow"
        ),
        Ok(Json(answer)) => tracing::debug!(
            latency_ms,
            items,
            accepted = answer.accepted,
            refused = answer.refused,
            "took a remote proxy's usage post"
        ),
    }
}

/// How long a usage post may take to commit its records when the hub stores
/// them: half the remote proxy's 10-second limit on a request to the hub
/// (`llm_api_proxy::remote::server_verifier::DEFAULT_SERVER_TIMEOUT`), so the
/// proxy never re-posts a batch the hub is still committing (LRC-AREQ7).
pub const USAGE_COMMIT_BOUND: Duration = Duration::from_secs(5);

/// The `Retry-After` of a usage post the hub could not store now.
const USAGE_STORE_RETRY_AFTER_SECS: u64 = 1;

/// Commit the records of `admitted` (LRC-AREQ7, "Committed before the
/// answer"): one batched `INSERT … ON CONFLICT DO NOTHING` in one
/// transaction, within [`USAGE_COMMIT_BOUND`]. An item the bus would refuse
/// as another owner's is removed and counted in `refused` first, so no row is
/// written for it. Returns the `(session, request id)` of each row the post
/// added; a record of `admitted` that is not among them was stored before.
/// Answers [`ServerError::UsageStoreBusy`] when no writer is free (`429`) or
/// the commit failed or did not finish in time (`503`); then nothing of the
/// post is committed.
async fn store_usage_records(
    state: &AppState,
    org_id: &str,
    admitted: &mut Vec<(
        ah_rest_api_contract::LlmProxyUsageItem,
        crate::proxy_usage::UsageOwner,
        bool,
    )>,
    refused: &mut usize,
) -> ServerResult<HashSet<(String, Vec<u8>)>> {
    admitted.retain(|(item, owner, takeover)| {
        let takes = state.proxy_usage.would_take(org_id, owner, &item.ah_session_id, *takeover);
        if !takes {
            tracing::warn!(
                target: "ah_audit",
                event = "llm_usage_other_owner",
                org_id = %org_id,
                "refused a usage item for a session bound to another owner"
            );
            *refused += 1;
        }
        takes
    });
    let now = crate::proxy_usage::now_wall_ms();
    let rows: Vec<_> = admitted
        .iter()
        .filter_map(|(item, owner, _)| crate::proxy_usage::stored_record(org_id, owner, item, now))
        .collect();
    if rows.is_empty() {
        return Ok(HashSet::new());
    }
    let busy = |saturated| ServerError::UsageStoreBusy {
        saturated,
        retry_after_secs: USAGE_STORE_RETRY_AFTER_SECS,
    };
    let Some(_writer) = state.proxy_usage.try_usage_writer() else {
        return Err(busy(true));
    };
    let commit = async {
        let mut tx = state.db.pool().begin().await?;
        let added = ah_local_db::ProxyUsageRecordStore::insert_new(&mut tx, &rows).await?;
        tx.commit().await?;
        Ok::<_, ah_local_db::Error>(added)
    };
    match tokio::time::timeout(USAGE_COMMIT_BOUND, commit).await {
        Ok(Ok(added)) => Ok(added
            .into_iter()
            .map(|(session, request)| (session, request.into_bytes()))
            .collect()),
        Ok(Err(error)) => {
            tracing::warn!(error = %error, rows = rows.len(), "could not store a usage post's records");
            Err(busy(false))
        }
        Err(_) => {
            tracing::warn!(
                rows = rows.len(),
                bound_ms = duration_ms(USAGE_COMMIT_BOUND),
                "a usage post's records were not committed within the bound"
            );
            Err(busy(false))
        }
    }
}

/// [`post_usage`]'s work: authenticate the proxy, validate the batch and
/// attach its items.
async fn take_usage_batch(
    state: &AppState,
    headers: &HeaderMap,
    batch: ah_rest_api_contract::LlmProxyUsageBatch,
) -> ServerResult<Json<ah_rest_api_contract::LlmProxyUsageAccepted>> {
    let caller = authenticate_service(state, headers).await?;
    if !caller.scopes.iter().any(|scope| scope == ah_local_db::LLM_USAGE_WRITE_SCOPE) {
        return Err(ServerError::Forbidden(format!(
            "the proxy service token lacks the {} scope",
            ah_local_db::LLM_USAGE_WRITE_SCOPE
        )));
    }
    if batch.items.len() > ah_rest_api_contract::LLM_PROXY_USAGE_BATCH_MAX {
        return Err(ServerError::BadRequest(format!(
            "a usage batch holds at most {} items",
            ah_rest_api_contract::LLM_PROXY_USAGE_BATCH_MAX
        )));
    }
    // Validate every item before forwarding any. A malformed item refuses the
    // batch with its index and the field it breaks, never its content.
    for (index, item) in batch.items.iter().enumerate() {
        crate::proxy_usage::validate(item).map_err(|error| ServerError::UsageItemInvalid {
            index,
            reason: error.to_string(),
        })?;
    }
    // Each item's owner: the user and device of the device token its capture
    // session is bound to, which must be a device token of the proxy's own
    // organization issued for the item's device. The device cannot name
    // another identity: the proxy took the digest from the token it
    // authenticated.
    // Read through the read pool, as every lookup of this route: a usage
    // post must not queue behind the hub's writers (`read_store`).
    let mut owners: HashMap<String, Option<crate::proxy_usage::UsageOwner>> = HashMap::new();
    for item in &batch.items {
        if owners.contains_key(&item.token_sha256) {
            continue;
        }
        let owner = read_store(state).lookup(&item.token_sha256).await?.and_then(|row| {
            (row.kind == ProxyTokenKind::Device && row.org_id == caller.org_id).then(|| {
                crate::proxy_usage::UsageOwner {
                    user_id: row.user_id,
                    device_id: row.device_id.unwrap_or_default(),
                }
            })
        });
        owners.insert(item.token_sha256.clone(), owner);
    }
    // A session the hub holds a row for takes items only from its launcher on
    // record (the user who created its task), and is never bound to anyone
    // else; a session with no row is bound to the owner of its first item
    // (`crate::proxy_usage`). The launchers of the whole batch are read in
    // one statement (`session_launchers_in_org`): a lookup per session made a
    // batch of many sessions as slow as that many session reads.
    let session_ids: Vec<&str> = {
        let mut seen = HashSet::new();
        batch
            .items
            .iter()
            .map(|item| item.ah_session_id.as_str())
            .filter(|id| seen.insert(*id))
            .collect()
    };
    let launchers =
        crate::handlers::sessions::session_launchers_in_org(state, &caller.org_id, &session_ids)
            .await?;
    let (mut accepted, mut refused) = (0, 0);
    // Each item the owner and launcher checks admit, with its owner and
    // whether it replaces another's binding.
    let mut admitted = Vec::with_capacity(batch.items.len());
    for item in batch.items {
        // An item whose token is no device token of this organization for its
        // device is not attached (one bad item does not cost the others).
        let Some(owner) = owners
            .get(&item.token_sha256)
            .and_then(Option::as_ref)
            .filter(|owner| owner.device_id == item.device_id)
        else {
            refused += 1;
            continue;
        };
        // The session's launcher replaces a binding anyone else made before
        // the row existed (`ProxyUsageBus::accept_with`).
        let launchers_item = launchers.contains_key(&item.ah_session_id);
        if let Some(launcher) = launchers.get(&item.ah_session_id) {
            if launcher.as_deref() != owner.user_id.as_deref() {
                tracing::warn!(
                    target: "ah_audit",
                    event = "llm_usage_not_the_launcher",
                    org_id = %caller.org_id,
                    "refused a usage item for a session another user launched"
                );
                refused += 1;
                continue;
            }
        }
        admitted.push((item, owner.clone(), launchers_item));
    }
    // With `llm-proxy.persist-usage` on, the records are committed before the
    // answer (LRC-AREQ7): only the rows this post added are attached and sent,
    // and a record whose row exists is a re-post, taken and not sent again.
    let stored = if state.config.llm_proxy_persist_usage {
        Some(store_usage_records(state, &caller.org_id, &mut admitted, &mut refused).await?)
    } else {
        None
    };
    for (item, owner, launchers_item) in admitted {
        if let (Some(added), Some(record)) = (&stored, &item.record) {
            if !added.contains(&(item.ah_session_id.clone(), record.request_id.clone())) {
                accepted += 1;
                continue;
            }
        }
        let owner = &owner;
        // A record committed above is taken even when the bus has no room to
        // send it live: readers get it from its row.
        let committed = stored.is_some() && item.record.is_some();
        match state.proxy_usage.accept_with(&caller.org_id, owner, item, launchers_item) {
            // A re-post of a record the session holds is answered as taken,
            // so the proxy that re-posted it stops (`crate::proxy_usage`,
            // "Re-posts").
            crate::proxy_usage::Accepted::Attached | crate::proxy_usage::Accepted::Duplicate => {
                accepted += 1
            }
            crate::proxy_usage::Accepted::OtherOwner => {
                tracing::warn!(
                    target: "ah_audit",
                    event = "llm_usage_other_owner",
                    org_id = %caller.org_id,
                    "refused a usage item for a session bound to another owner"
                );
                refused += 1;
            }
            crate::proxy_usage::Accepted::NoRoom if committed => accepted += 1,
            crate::proxy_usage::Accepted::NoRoom => refused += 1,
        }
    }
    Ok(Json(ah_rest_api_contract::LlmProxyUsageAccepted {
        accepted,
        refused,
    }))
}
