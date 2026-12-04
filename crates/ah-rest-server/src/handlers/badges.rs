// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The public telemetry badge endpoints (`specs/Public-Telemetry-Badges.md`
//! § "HTTP Endpoints & Caching Contract", badge milestone M4).
//!
//! Public (no credential, tenant-exempt, see [`is_public_badge_path`]):
//!
//! - `GET /badges/users/{handle}/telemetry.svg?window=&theme=&compact=`: the
//!   rendered card ([`crate::telemetry_badge_svg`]).
//! - `GET /api/v1/users/{handle}/telemetry-badge.json`: the same numbers as
//!   JSON ([`TelemetryBadgeJson`]).
//!
//! Both answer from the user's materialized rollup
//! ([`crate::telemetry_badges::public_badge_for_handle`]), so a hit never
//! replays events. Both carry a deterministic `ETag` over the schema
//! version, the handle, the request's window / theme / compact choice, the
//! rollup's 5-minute bucket, the settings revision and the response body —
//! the public, already-redacted numbers — and nothing else, so no
//! fingerprint, digest, organization or session id is an `ETag` input
//! (§ "Privacy & Redaction Rules", item 4). A matching `If-None-Match` is
//! answered `304 Not Modified` with no body. A handle nobody holds, a
//! malformed one and a disabled badge all get one constant `404` body, with
//! the same headers, so the response does not tell them apart
//! (§ "Default-Off Gate").
//!
//! Authenticated:
//!
//! - `GET` / `PUT /api/v1/user/telemetry-badge-config`: the signed-in user's
//!   settings, with the included-organizations list
//!   ([`TelemetryBadgeConfigResponse`]). The badge owner is
//!   [`BadgeOwner::for_principal`], so a single-user installation's local
//!   owner gets the badge of the deployment owner.
//! - `GET` / `PUT /api/v1/org/telemetry-badge-settings`: the request
//!   organization's opt-out. Any member may read it; only an administrator
//!   of the organization ([`principal_is_admin`]) may change it.
//! - `POST /api/v1/user/badge-observations` ([`post_badge_observations`],
//!   badge milestone M6): a daemon's periodic detector delivers its
//!   session-less merge observations, under the user's own credential, to
//!   the caller's own ledger rows (§ "HTTP Endpoints & Caching Contract",
//!   item 4).
//!
//! Every badge store runs on [`AppState::badge_store_pool`], the badge
//! service's own pool on the real-hosted plane (class B,
//! `specs/Hosted-Tenant-Isolation.md`).

use crate::error::{ServerError, ServerResult};
use crate::handlers::config_reload::principal_is_admin;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::telemetry_badge_svg::{BadgeSvgRequest, UNAVAILABLE_SVG, render_badge_svg};
use crate::telemetry_badges::{
    BadgeOwner, BadgeService, PublicBadge, badge_org_inclusions_on, public_badge_for_handle,
    save_org_badge_opt_out_on, save_telemetry_badge_config_on,
};
use ah_analytics::{PublicBadgeRollup, PublicBadgeWindow};
use ah_domain_types::telemetry_badge::{
    BadgeTheme, BadgeWindow, TelemetryBadgeConfig, normalize_badge_handle,
};
use ah_local_db::{BadgeOrgSettingsStore, TelemetryBadgeConfigStore, TenantContext};
use ah_rest_api_contract::telemetry_badge::{
    BadgeObservationsRequest, MAX_BADGE_OBSERVATIONS, MAX_BADGE_OBSERVATIONS_BODY_BYTES,
    OrgTelemetryBadgeSettings, TELEMETRY_BADGE_SCHEMA_VERSION, TelemetryBadgeCodebaseJson,
    TelemetryBadgeConfigResponse, TelemetryBadgeJson, TelemetryBadgeOrganization,
    TelemetryBadgeWindowJson, TelemetryBadgeWindowsJson,
};
use axum::extract::{Extension, Json, Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Where the SVG badges live, before the handle.
const SVG_PREFIX: &str = "/badges/users/";
/// The SVG badge's last segment.
const SVG_SUFFIX: &str = "/telemetry.svg";
/// Where the JSON badges live, before the handle.
const JSON_PREFIX: &str = "/api/v1/users/";
/// The JSON badge's last segment.
const JSON_SUFFIX: &str = "/telemetry-badge.json";

/// The `Cache-Control` of a served badge (§1, "Response Headers").
const CACHE_SERVED: &str = "public, max-age=300, stale-while-revalidate=3600";
/// The `Cache-Control` of the unavailable badge (§ "Default-Off Gate").
const CACHE_UNAVAILABLE: &str = "public, max-age=60";
/// The `Content-Security-Policy` of every badge response: the document may
/// load nothing and run nothing.
const BADGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'";
/// The SVG media type.
const SVG_CONTENT_TYPE: &str = "image/svg+xml; charset=utf-8";
/// The JSON media type.
const JSON_CONTENT_TYPE: &str = "application/json";
/// The one body every unavailable JSON badge gets.
const UNAVAILABLE_JSON: &str = "{\"error\":\"telemetry badge unavailable\"}";

/// The most organizations a user may hide, and the longest id accepted: far
/// above any real membership count, low enough that a settings row stays
/// small.
const MAX_HIDDEN_ORGS: usize = 256;
const MAX_ORG_ID_CHARS: usize = 128;

/// Whether `path` is one of the public badge routes: one handle-shaped
/// segment between the SVG or JSON prefix and suffix. The tenant middleware
/// lets these through without a credential
/// (`crate::middleware::tenant`); the handler itself is the authority on
/// what they reveal.
pub fn is_public_badge_path(path: &str) -> bool {
    let segment = |prefix: &str, suffix: &str| {
        path.strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(suffix))
            .is_some_and(|handle| !handle.is_empty() && !handle.contains('/'))
    };
    segment(SVG_PREFIX, SVG_SUFFIX) || segment(JSON_PREFIX, JSON_SUFFIX)
}

/// The SVG badge's query (§1, "Query Parameters"). Values are checked by
/// [`SvgQuery::parse`]; a missing one takes the owner's default.
#[derive(Debug, Default, Deserialize)]
pub struct SvgQuery {
    window: Option<String>,
    theme: Option<String>,
    compact: Option<String>,
}

/// A checked [`SvgQuery`].
struct SvgChoice {
    window: Option<BadgeWindow>,
    theme: Option<BadgeTheme>,
    compact: bool,
}

impl SvgQuery {
    /// The query's values, or the name of the first one that is not an
    /// allowed value. Checked before the handle is looked up, so a refusal
    /// says nothing about the handle.
    fn parse(&self) -> Result<SvgChoice, &'static str> {
        let window = match self.window.as_deref() {
            None => None,
            Some(label) => Some(BadgeWindow::parse(label).ok_or("window")?),
        };
        let theme = match self.theme.as_deref() {
            None => None,
            Some(label) => Some(BadgeTheme::parse(label).ok_or("theme")?),
        };
        let compact = match self.compact.as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => return Err("compact"),
        };
        Ok(SvgChoice {
            window,
            theme,
            compact,
        })
    }
}

/// Now, Unix seconds.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// The headers every badge response carries, whatever its status.
fn badge_headers(content_type: &'static str, cache_control: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    headers.insert(
        HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(BADGE_CSP),
    );
    headers
}

/// The constant unavailable answer of `content_type`.
fn unavailable(content_type: &'static str, body: &'static str) -> Response {
    (
        StatusCode::NOT_FOUND,
        badge_headers(content_type, CACHE_UNAVAILABLE),
        body,
    )
        .into_response()
}

/// A public route's failure: logged here, answered with a bare status and
/// no detail (the public routes' error text must not carry anything a
/// store error might).
fn public_failure(error: &anyhow::Error) -> Response {
    tracing::error!(error = %format!("{error:#}"), "public telemetry badge failed");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CACHE_CONTROL, "no-store")],
        "",
    )
        .into_response()
}

/// A refused query value.
fn bad_query(parameter: &'static str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        [(header::CACHE_CONTROL, "no-store")],
        format!("invalid {parameter}"),
    )
        .into_response()
}

/// The badge's deterministic entity tag: `"ah-badge-v<schema>-<16 hex>"`,
/// the first 64 bits of SHA-256 over the response's identity — what it is
/// (`kind`), the handle, the window, theme and layout it was rendered for,
/// the rollup's bucket and settings revision — and its body. Every input is
/// public; the body is the redacted output itself.
fn entity_tag(
    kind: &str,
    badge: &PublicBadge,
    choice: Option<(BadgeWindow, BadgeTheme, bool)>,
    body: &[u8],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("ah-badge-v{TELEMETRY_BADGE_SCHEMA_VERSION}").as_bytes());
    for part in [
        kind.to_string(),
        badge.handle.clone(),
        choice.map_or_else(String::new, |(window, theme, compact)| {
            format!("{}|{}|{compact}", window.as_str(), theme.as_str())
        }),
        badge.bucket_start.to_string(),
        badge.config_revision.to_string(),
    ] {
        hasher.update([0]);
        hasher.update(part.as_bytes());
    }
    hasher.update([0]);
    hasher.update(body);
    let digest = hasher.finalize();
    format!(
        "\"ah-badge-v{TELEMETRY_BADGE_SCHEMA_VERSION}-{}\"",
        hex::encode(&digest[..8])
    )
}

/// Whether `If-None-Match` names `etag` (RFC 9110 §13.1.2: a list of tags,
/// weak comparison, or `*`).
fn if_none_match_hits(headers: &HeaderMap, etag: &str) -> bool {
    headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.split(',').map(str::trim).any(|candidate| {
                candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == etag
            })
        })
    })
}

/// A served badge: `304` when the client already holds `etag`, else `200`
/// with `body`.
fn served(
    request_headers: &HeaderMap,
    content_type: &'static str,
    etag: String,
    body: Vec<u8>,
) -> Response {
    let mut headers = badge_headers(content_type, CACHE_SERVED);
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(header::ETAG, value);
    }
    if if_none_match_hits(request_headers, &etag) {
        headers.remove(header::CONTENT_TYPE);
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    (StatusCode::OK, headers, body).into_response()
}

/// The server's public origin: `public_base_url`, else the hosted canonical
/// origin, trimmed and without a trailing `/`; `None` when neither is
/// configured (or one is blank). Never the request's `Host`, which the
/// client chooses. The header address ([`badge_url`]) and the settings
/// response's `public_origin` (the embed snippet's origin) both come from it.
fn public_origin(state: &AppState) -> Option<String> {
    state
        .config
        .public_base_url
        .as_deref()
        .or(state.config.platform.canonical_origin.as_deref())
        .map(|origin| origin.trim().trim_end_matches('/').to_string())
        .filter(|origin| !origin.is_empty())
}

/// The badge's address as the header shows it: the server's public origin
/// ([`public_origin`]) without its scheme, then the badge path; the bare
/// path when no origin is configured.
fn badge_url(state: &AppState, handle: &str) -> String {
    let path = format!("{SVG_PREFIX}{handle}{SVG_SUFFIX}");
    let host = public_origin(state).map(|origin| {
        origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://"))
            .unwrap_or(&origin)
            .to_string()
    });
    match host.filter(|host| !host.is_empty()) {
        Some(host) => format!("{host}{path}"),
        None => path,
    }
}

/// `GET /badges/users/{handle}/telemetry.svg`.
pub async fn get_badge_svg(
    State(state): State<AppState>,
    Path(handle): Path<String>,
    Query(query): Query<SvgQuery>,
    headers: HeaderMap,
) -> Response {
    let choice = match query.parse() {
        Ok(choice) => choice,
        Err(parameter) => return bad_query(parameter),
    };
    let badge = match public_badge_for_handle(
        BadgeService::of(&state),
        state.config.deployment_mode,
        &handle,
        unix_now(),
    )
    .await
    {
        Ok(Some(badge)) => badge,
        Ok(None) => return unavailable(SVG_CONTENT_TYPE, UNAVAILABLE_SVG),
        Err(error) => return public_failure(&error),
    };
    let window = choice.window.unwrap_or(badge.default_window);
    let theme = choice.theme.unwrap_or(badge.default_theme);
    let url = badge_url(&state, &badge.handle);
    let body = render_badge_svg(
        &BadgeSvgRequest {
            handle: &badge.handle,
            window,
            theme,
            compact: choice.compact,
            badge_url: &url,
        },
        &badge.rollup,
    )
    .into_bytes();
    let etag = entity_tag("svg", &badge, Some((window, theme, choice.compact)), &body);
    served(&headers, SVG_CONTENT_TYPE, etag, body)
}

/// One window of the public JSON.
fn window_json(window: &PublicBadgeWindow) -> TelemetryBadgeWindowJson {
    let breakdown = window.token_breakdown;
    let git = window.git;
    TelemetryBadgeWindowJson {
        tokens_total: window.tokens_total,
        tokens_cached: breakdown.map(|split| split.cached),
        tokens_input: breakdown.map(|split| split.input),
        tokens_output: breakdown.map(|split| split.output),
        agent_families: window.agent_families.clone(),
        autonomous_sessions: window.autonomous_sessions,
        prevented_halts: window.prevented_halts,
        deep_research_briefs: window.deep_research_briefs,
        deep_research_providers: window.deep_research_providers.clone(),
        commits: git.map(|git| git.commits),
        lines_added: git.map(|git| git.lines_added),
        lines_removed: git.map(|git| git.lines_removed),
        pull_requests_opened: git.map(|git| git.pull_requests_opened),
        pull_requests_merged: git.map(|git| git.pull_requests_merged),
    }
}

/// The public JSON of `rollup` (§2).
pub fn badge_json(
    handle: &str,
    default_window: BadgeWindow,
    rollup: &PublicBadgeRollup,
) -> TelemetryBadgeJson {
    TelemetryBadgeJson {
        schema_version: TELEMETRY_BADGE_SCHEMA_VERSION,
        handle: handle.to_string(),
        default_window,
        evaluated_at: rollup.evaluated_at,
        active_projects: rollup.active_projects,
        active_repos: rollup.active_repos,
        windows: TelemetryBadgeWindowsJson {
            days_7: window_json(&rollup.days_7),
            days_30: window_json(&rollup.days_30),
            days_90: window_json(&rollup.days_90),
        },
        codebase: rollup.codebase.map(|codebase| TelemetryBadgeCodebaseJson {
            code_loc: codebase.code_loc,
            doc_loc: codebase.doc_loc,
            tests: codebase.tests.map(|tests| tests.count),
            tests_partial: codebase.tests.map(|tests| tests.partial),
        }),
    }
}

/// `GET /api/v1/users/{handle}/telemetry-badge.json`.
pub async fn get_badge_json(
    State(state): State<AppState>,
    Path(handle): Path<String>,
    headers: HeaderMap,
) -> Response {
    let badge = match public_badge_for_handle(
        BadgeService::of(&state),
        state.config.deployment_mode,
        &handle,
        unix_now(),
    )
    .await
    {
        Ok(Some(badge)) => badge,
        Ok(None) => return unavailable(JSON_CONTENT_TYPE, UNAVAILABLE_JSON),
        Err(error) => return public_failure(&error),
    };
    let body = match serde_json::to_vec(&badge_json(
        &badge.handle,
        badge.default_window,
        &badge.rollup,
    )) {
        Ok(body) => body,
        Err(error) => return public_failure(&error.into()),
    };
    let etag = entity_tag("json", &badge, None, &body);
    served(&headers, JSON_CONTENT_TYPE, etag, body)
}

/// The badge owner of the signed-in principal, or a refusal for a request
/// that names no user (a multi-tenant request without one).
fn owner_of(
    state: &AppState,
    principal: &AuthenticatedTenantPrincipal,
) -> ServerResult<BadgeOwner> {
    BadgeOwner::for_principal(state.config.deployment_mode, principal.user_id.as_deref())
        .ok_or_else(|| {
            ServerError::Forbidden("telemetry badge settings need a signed-in user".to_string())
        })
}

fn internal(error: anyhow::Error) -> ServerError {
    ServerError::Internal(format!("telemetry badge settings: {error:#}"))
}

/// The settings response of `owner`.
async fn config_response(
    state: &AppState,
    owner: &BadgeOwner,
) -> ServerResult<TelemetryBadgeConfigResponse> {
    let stored = TelemetryBadgeConfigStore::new(state.badge_store_pool())
        .get(&owner.user_id)
        .await?;
    let organizations = badge_org_inclusions_on(BadgeService::of(state), owner)
        .await
        .map_err(internal)?
        .into_iter()
        .map(|inclusion| TelemetryBadgeOrganization {
            included: inclusion.included(),
            hidden: inclusion.hidden,
            opted_out: inclusion.opted_out,
            former_member: inclusion.former_member,
            org_id: inclusion.org_id,
        })
        .collect();
    Ok(TelemetryBadgeConfigResponse {
        config: stored.config,
        revision: stored.revision,
        organizations,
        public_origin: public_origin(state),
    })
}

/// `GET /api/v1/user/telemetry-badge-config`.
pub async fn get_badge_config(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
) -> ServerResult<Json<TelemetryBadgeConfigResponse>> {
    let owner = owner_of(&state, &principal)?;
    Ok(Json(config_response(&state, &owner).await?))
}

/// `config` checked and in its stored form: a well-formed handle
/// ([`normalize_badge_handle`], an empty one meaning none), a handle when the
/// badge is enabled, and a bounded list of hidden organization ids.
fn validated_config(mut config: TelemetryBadgeConfig) -> ServerResult<TelemetryBadgeConfig> {
    config.handle = match config.handle.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(handle) => Some(normalize_badge_handle(handle).ok_or_else(|| {
            ServerError::BadRequest(
                "handle must be 1 to 39 ASCII letters, digits, '-' or '_', starting with a \
                 letter or digit"
                    .to_string(),
            )
        })?),
    };
    if config.enabled && config.handle.is_none() {
        return Err(ServerError::BadRequest(
            "an enabled telemetry badge needs a handle".to_string(),
        ));
    }
    let hidden = config.normalized_hidden_org_ids();
    if hidden.len() > MAX_HIDDEN_ORGS
        || hidden.iter().any(|org_id| {
            org_id.chars().count() > MAX_ORG_ID_CHARS || org_id.chars().any(char::is_control)
        })
    {
        return Err(ServerError::BadRequest(format!(
            "hidden_org_ids takes at most {MAX_HIDDEN_ORGS} organization ids of at most \
             {MAX_ORG_ID_CHARS} characters"
        )));
    }
    config.hidden_org_ids = hidden;
    Ok(config)
}

/// `PUT /api/v1/user/telemetry-badge-config`: replace the signed-in user's
/// settings (and so their materialized rollup); a handle another user holds
/// is `409`.
pub async fn put_badge_config(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Json(config): Json<TelemetryBadgeConfig>,
) -> ServerResult<Json<TelemetryBadgeConfigResponse>> {
    let owner = owner_of(&state, &principal)?;
    let config = validated_config(config)?;
    save_telemetry_badge_config_on(state.badge_store_pool(), &owner.user_id, &config).await?;
    Ok(Json(config_response(&state, &owner).await?))
}

/// `GET /api/v1/org/telemetry-badge-settings`: the request organization's
/// badge opt-out.
pub async fn get_org_badge_settings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
) -> ServerResult<Json<OrgTelemetryBadgeSettings>> {
    let badges_opt_out = BadgeOrgSettingsStore::new(state.badge_store_pool())
        .opted_out(tenant.org_id().as_str())
        .await?;
    Ok(Json(OrgTelemetryBadgeSettings { badges_opt_out }))
}

/// `PUT /api/v1/org/telemetry-badge-settings`: set the request
/// organization's badge opt-out. An administrator of the organization only.
pub async fn put_org_badge_settings(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    Json(settings): Json<OrgTelemetryBadgeSettings>,
) -> ServerResult<Json<OrgTelemetryBadgeSettings>> {
    if !principal_is_admin(&principal) {
        return Err(ServerError::Forbidden(
            "an organization's badge opt-out is set by its administrators".to_string(),
        ));
    }
    save_org_badge_opt_out_on(
        state.badge_store_pool(),
        tenant.org_id().as_str(),
        settings.badges_opt_out,
    )
    .await?;
    Ok(Json(settings))
}

/// `POST /api/v1/user/badge-observations` (§ "HTTP Endpoints & Caching
/// Contract", item 4): apply a daemon's session-less merge observations
/// (§2 item 2, "Session-less merge observations") to the caller's own
/// ledger rows.
///
/// * **Caller**: a user credential only. A recording-upload token (the
///   tenant middleware already confines it to its recording routes) and an
///   SDK token (outside the SDK allowlist) are refused here too, by the
///   credential the middleware validated, and so is a multi-tenant request
///   that names no user ([`owner_of`]).
/// * **Body**: at most [`MAX_BADGE_OBSERVATIONS_BODY_BYTES`] and
///   [`MAX_BADGE_OBSERVATIONS`] observations of exactly the six blinded
///   fields; a malformed body or field, or an unknown field, is `400` and
///   nothing is written.
/// * **Effect**: each goes through the ledger's update-only rule for the
///   caller's rows only (`BadgeLedgerStore::record_session_less_merges`,
///   on [`AppState::badge_store_pool`], the badge service pool on the
///   real-hosted plane), which drops the caller's rollup when a row
///   changed; a timestamp later than the receipt counts as the receipt.
/// * **Answer**: `204` whether or not a row changed, so the route cannot
///   probe the ledger. The log carries the counts, never a fingerprint or a
///   head.
pub async fn post_badge_observations(
    State(state): State<AppState>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<crate::sdk_auth::SdkAuthContext>>,
    recording: Option<Extension<crate::recording_upload_auth::RecordingUploadAuthorization>>,
    body: axum::body::Body,
) -> ServerResult<StatusCode> {
    if sdk.is_some() || recording.is_some() {
        return Err(ServerError::Forbidden(
            "badge observations are delivered under a user credential".to_string(),
        ));
    }
    let owner = owner_of(&state, &principal)?;
    // The body is read only after the caller is known, and never past the
    // limit: a longer one is refused with `400` without being buffered
    // (the server's default extractor limit is far larger).
    let body =
        axum::body::to_bytes(body, MAX_BADGE_OBSERVATIONS_BODY_BYTES)
            .await
            .map_err(|_| {
                ServerError::BadRequest(format!(
                    "a badge observations body is at most {MAX_BADGE_OBSERVATIONS_BODY_BYTES} bytes"
                ))
            })?;
    let merges = validated_observations(&body, unix_now())?;
    let changed = ah_local_db::BadgeLedgerStore::new(state.badge_store_pool())
        .record_session_less_merges(&owner.user_id, &merges)
        .await?;
    tracing::info!(
        observations = merges.len(),
        changed,
        "badge observations applied"
    );
    Ok(StatusCode::NO_CONTENT)
}

/// The observations of a `POST /api/v1/user/badge-observations` body,
/// checked (§ "HTTP Endpoints & Caching Contract", item 4) and reduced to
/// what the ledger keys on, each timestamp no later than `received_at`.
fn validated_observations(
    body: &[u8],
    received_at: u64,
) -> ServerResult<Vec<ah_domain_types::telemetry_badge::BadgeSessionLessMerge>> {
    if body.len() > MAX_BADGE_OBSERVATIONS_BODY_BYTES {
        return Err(ServerError::BadRequest(format!(
            "a badge observations body is at most {MAX_BADGE_OBSERVATIONS_BODY_BYTES} bytes"
        )));
    }
    let request: BadgeObservationsRequest = serde_json::from_slice(body).map_err(|_| {
        ServerError::BadRequest(
            "the body must be {\"observations\": [...]} with exactly repo_fingerprint, \
             forge_kind, pr_number, head_sha, evidence and timestamp in each"
                .to_string(),
        )
    })?;
    if request.observations.len() > MAX_BADGE_OBSERVATIONS {
        return Err(ServerError::BadRequest(format!(
            "at most {MAX_BADGE_OBSERVATIONS} badge observations per request"
        )));
    }
    request
        .observations
        .iter()
        .map(|observation| {
            if let Some(reason) = observation.malformed() {
                return Err(ServerError::BadRequest(reason.to_string()));
            }
            Ok(ah_domain_types::telemetry_badge::BadgeSessionLessMerge {
                repo_fingerprint: observation.repo_fingerprint.clone(),
                forge_kind: observation.forge_kind.as_str().to_string(),
                pr_number: observation.pr_number,
                head_sha: observation.head_sha.clone(),
                observed_at: observation.timestamp.min(received_at),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_badge_paths_are_one_segment_routes() {
        for public in [
            "/badges/users/zah/telemetry.svg",
            "/api/v1/users/zah/telemetry-badge.json",
            "/badges/users/anything-at-all/telemetry.svg",
        ] {
            assert!(is_public_badge_path(public), "{public}");
        }
        for private in [
            "/badges/users//telemetry.svg",
            "/badges/users/a/b/telemetry.svg",
            "/badges/users/zah/telemetry.svgx",
            "/api/v1/users/zah/telemetry-badge.json/x",
            "/api/v1/user/telemetry-badge-config",
            "/api/v1/users/zah",
            "/badges/users/zah",
        ] {
            assert!(!is_public_badge_path(private), "{private}");
        }
    }

    #[test]
    fn if_none_match_takes_lists_weak_tags_and_the_wildcard() {
        let etag = "\"ah-badge-v1-0011223344556677\"";
        let hits = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::IF_NONE_MATCH,
                HeaderValue::from_str(value).expect("header"),
            );
            if_none_match_hits(&headers, etag)
        };
        assert!(hits(etag));
        assert!(hits(&format!("W/{etag}")));
        assert!(hits(&format!("\"other\", {etag}")));
        assert!(hits("*"));
        assert!(!hits("\"ah-badge-v1-0011223344556678\""));
        assert!(!if_none_match_hits(&HeaderMap::new(), etag));
    }

    #[test]
    fn query_values_are_checked() {
        let query = |window: Option<&str>, theme: Option<&str>, compact: Option<&str>| SvgQuery {
            window: window.map(str::to_string),
            theme: theme.map(str::to_string),
            compact: compact.map(str::to_string),
        };
        let parsed = query(Some("90d"), Some("light"), Some("true")).parse().expect("valid");
        assert_eq!(parsed.window, Some(BadgeWindow::Days90));
        assert_eq!(parsed.theme, Some(BadgeTheme::Light));
        assert!(parsed.compact);
        assert!(!query(None, None, None).parse().expect("defaults").compact);
        assert_eq!(query(Some("1d"), None, None).parse().err(), Some("window"));
        assert_eq!(query(None, Some("blue"), None).parse().err(), Some("theme"));
        assert_eq!(query(None, None, Some("1")).parse().err(), Some("compact"));
    }

    #[test]
    fn config_validation_normalizes_and_bounds() {
        let config = |handle: Option<&str>, enabled: bool| TelemetryBadgeConfig {
            enabled,
            handle: handle.map(str::to_string),
            hidden_org_ids: vec![" b ".into(), "a".into(), "b".into()],
            ..TelemetryBadgeConfig::default()
        };
        let valid = validated_config(config(Some("Zah"), true)).expect("valid");
        assert_eq!(valid.handle.as_deref(), Some("zah"));
        assert_eq!(valid.hidden_org_ids, ["a", "b"]);
        assert_eq!(
            validated_config(config(Some(""), false)).expect("blank").handle,
            None
        );
        assert!(validated_config(config(None, true)).is_err());
        assert!(validated_config(config(Some("a/b"), false)).is_err());
        let mut many = config(None, false);
        many.hidden_org_ids = (0..=MAX_HIDDEN_ORGS).map(|index| index.to_string()).collect();
        assert!(validated_config(many).is_err());
    }

    fn observation_json(fingerprint: &str, head: &str, timestamp: u64) -> serde_json::Value {
        serde_json::json!({
            "repo_fingerprint": fingerprint,
            "forge_kind": "github",
            "pr_number": 7,
            "head_sha": head,
            "evidence": "ancestor",
            "timestamp": timestamp,
        })
    }

    #[test]
    fn badge_observations_are_bounded_validated_and_clamped() {
        let (fingerprint, head) = ("a".repeat(64), "b".repeat(40));
        let body = |observations: Vec<serde_json::Value>| {
            serde_json::to_vec(&serde_json::json!({ "observations": observations })).expect("json")
        };
        let merges = validated_observations(
            &body(vec![observation_json(&fingerprint, &head, 5_000)]),
            100,
        )
        .expect("valid");
        assert_eq!(merges.len(), 1);
        assert_eq!(
            merges[0].observed_at, 100,
            "a future timestamp is the receipt"
        );
        assert_eq!(merges[0].forge_kind, "github");
        let past =
            validated_observations(&body(vec![observation_json(&fingerprint, &head, 50)]), 100)
                .expect("valid");
        assert_eq!(past[0].observed_at, 50);
        assert!(validated_observations(&body(Vec::new()), 100).expect("empty").is_empty());

        let too_many = body(vec![
            observation_json(&fingerprint, &head, 1);
            MAX_BADGE_OBSERVATIONS + 1
        ]);
        assert!(
            too_many.len() <= MAX_BADGE_OBSERVATIONS_BODY_BYTES,
            "the count decides"
        );
        assert!(validated_observations(&too_many, 100).is_err());
        let mut oversized = body(vec![observation_json(&fingerprint, &head, 1)]);
        oversized.splice(
            1..1,
            std::iter::repeat_n(b' ', MAX_BADGE_OBSERVATIONS_BODY_BYTES),
        );
        assert!(
            serde_json::from_slice::<serde_json::Value>(&oversized).is_ok(),
            "a valid body, refused for its size alone"
        );
        assert!(validated_observations(&oversized, 100).is_err());
        for bad in [
            body(vec![observation_json("A", &head, 1)]),
            body(vec![observation_json(&fingerprint, "HEAD", 1)]),
            {
                let mut extra = observation_json(&fingerprint, &head, 1);
                extra["branch"] = "main".into();
                body(vec![extra])
            },
            b"{\"observations\": [], \"remote\": \"origin\"}".to_vec(),
            b"not json".to_vec(),
        ] {
            assert!(
                validated_observations(&bad, 100).is_err(),
                "{}",
                String::from_utf8_lossy(&bad)
            );
        }
    }
}
