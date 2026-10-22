// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Local credentials REST API (Credential-Automation M12).
//!
//! Vault-holding-daemon endpoints that expose per-executor credential
//! **health/metadata** and drive Refresh-now / Verify / 2FA / browser-session /
//! reset actions. Every response is metadata-only: the handlers serialize the
//! [`crate::credentials_provider`] view types, which have no field for a token,
//! cookie value, seed, or sealed byte — so no endpoint can return credential
//! plaintext on any path.
//!
//! Authorization reuses the existing tenant/team middleware (M2): the caller's
//! [`AuthenticatedTenantPrincipal`] must carry a resolved `user_id` (an
//! unauthenticated request is refused with `401`), and every operation is scoped
//! to that `(tenant, user)` owner so a principal never observes or mutates
//! another principal's credentials.
//!
//! The reads (`GET`, `HEAD`) are also SDS5 data endpoints of the
//! `account-limits` source (`crate::data_auth::data_endpoint_sources`): since
//! Account-Limits-Dashboard AL7 a daemon serves its real credential registry
//! here, the same accounts `/api/v1/account-limits` serves, so on a single-user
//! daemon they need a data credential (a UI credential, a REST credential, or a
//! session token granted `account-limits`) and never take the unauthenticated
//! tenant-zero path. The data gate carries the cooperative `X-User-Id` as the
//! principal's `user_id`, so the owner scoping below is unchanged.

use ah_local_db::TeamContext;
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;

use crate::credentials_provider::{
    BrowserSessionView, CredentialHealthView, CredentialOwner, CredentialsProvider, FactorView,
    ProviderError, RefreshOutcome, ResetOutcome, VerifyOutcome,
};
use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// Resolve the owner scope from the request's tenant/team + authenticated
/// principal. Refuses an unauthenticated request (no resolved `user_id`) so the
/// credential surface is never reachable without an identified principal.
fn resolve_owner(
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
) -> ServerResult<CredentialOwner> {
    let user_id = principal.user_id.clone().ok_or_else(|| {
        ServerError::Auth("credential management requires an authenticated principal".to_string())
    })?;
    Ok(CredentialOwner {
        tenant: team_ctx.org_id().as_str().to_string(),
        user_id,
    })
}

/// Map a provider error onto the REST error taxonomy. A `NotFound` never leaks
/// whether the id exists for a different owner — it is the same answer as a
/// genuinely-absent id.
fn map_provider_error(err: ProviderError) -> ServerError {
    match err {
        ProviderError::NotFound(id) => ServerError::NotFound(format!("credential {id}")),
        ProviderError::Unsupported(msg) => ServerError::BadRequest(msg),
        ProviderError::Failed(msg) => ServerError::Internal(msg),
    }
}

/// Borrow the local credentials provider, or refuse when this server holds no
/// vault (the mutating/by-id endpoints; `list` answers with an empty set).
fn provider(state: &AppState) -> ServerResult<&std::sync::Arc<dyn CredentialsProvider>> {
    state.credentials.as_ref().ok_or_else(|| {
        ServerError::ServiceUnavailable("this server holds no local credential vault".to_string())
    })
}

/// `GET /api/v1/credentials` — per-executor health/expiry/urgency for every
/// credential owned by the caller. NEVER returns plaintext.
pub async fn list_credentials(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> ServerResult<Json<Vec<CredentialHealthView>>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let views = match state.credentials.as_ref() {
        Some(p) => p.list(&owner).await,
        None => Vec::new(),
    };
    Ok(Json(views))
}

/// `GET /api/v1/credentials/:id` — one credential's health/metadata.
pub async fn get_credential(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<CredentialHealthView>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let view = provider(&state)?
        .get(&owner, &id)
        .await
        .ok_or_else(|| ServerError::NotFound(format!("credential {id}")))?;
    Ok(Json(view))
}

/// `POST /api/v1/credentials/:id/verify` — probe one credential's health.
pub async fn verify_credential(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<VerifyOutcome>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let outcome = provider(&state)?.verify(&owner, &id).await.map_err(map_provider_error)?;
    Ok(Json(outcome))
}

/// Query parameters for the refresh endpoint.
#[derive(Debug, Default, Deserialize)]
pub struct RefreshQuery {
    /// Optional executor id whose lineage to refresh. Omitted for a shared
    /// credential (the single fleet-wide object).
    #[serde(default)]
    pub executor: Option<String>,
}

/// `POST /api/v1/credentials/:id/refresh` — re-run the login flow (M2) via the
/// M5 orchestrator and return the updated telemetry/urgency.
pub async fn refresh_credential(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<RefreshQuery>,
) -> ServerResult<Json<RefreshOutcome>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let outcome = provider(&state)?
        .refresh(&owner, &id, query.executor)
        .await
        .map_err(map_provider_error)?;
    Ok(Json(outcome))
}

/// `DELETE /api/v1/credentials/:id` — remove one credential.
pub async fn delete_credential(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<axum::http::StatusCode> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    provider(&state)?.delete(&owner, &id).await.map_err(map_provider_error)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `GET /api/v1/credentials/:id/2fa` — enrolled factors (metadata only).
pub async fn list_factors(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<Vec<FactorView>>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let factors = provider(&state)?.list_factors(&owner, &id).await.map_err(map_provider_error)?;
    Ok(Json(factors))
}

/// Body for enrolling a 2FA factor. A seed/code is NEVER accepted here — the
/// server mints/holds the factor material; the client only names the kind and
/// autonomy level.
#[derive(Debug, Deserialize)]
pub struct AddFactorRequest {
    /// The factor kind (`totp` / `passkey`).
    pub kind: String,
    /// The autonomy level to enroll at (`stored-factors`, `human-always`, ...).
    #[serde(default = "default_autonomy")]
    pub autonomy: String,
}

fn default_autonomy() -> String {
    "stored-factors".to_string()
}

/// `POST /api/v1/credentials/:id/2fa` — enroll a factor.
pub async fn add_factor(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<AddFactorRequest>,
) -> ServerResult<Json<FactorView>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let factor = provider(&state)?
        .add_factor(&owner, &id, &req.kind, &req.autonomy)
        .await
        .map_err(map_provider_error)?;
    Ok(Json(factor))
}

/// `DELETE /api/v1/credentials/:id/2fa/:factor_id` — remove a factor.
pub async fn delete_factor(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path((id, factor_id)): Path<(String, String)>,
) -> ServerResult<axum::http::StatusCode> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    provider(&state)?
        .delete_factor(&owner, &id, &factor_id)
        .await
        .map_err(map_provider_error)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// `GET /api/v1/credentials/:id/browser-session` — the captured session's
/// metadata (origins/migratability/counts). NEVER cookie values.
pub async fn get_browser_session(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<Option<BrowserSessionView>>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let session = provider(&state)?
        .get_browser_session(&owner, &id)
        .await
        .map_err(map_provider_error)?;
    Ok(Json(session))
}

/// Body for capturing/replacing a browser session.
#[derive(Debug, Deserialize)]
pub struct SetBrowserSessionRequest {
    /// The scheme+host origins the session covers.
    #[serde(default)]
    pub origins: Vec<String>,
}

/// `POST /api/v1/credentials/:id/browser-session` — capture/replace the session.
pub async fn set_browser_session(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<SetBrowserSessionRequest>,
) -> ServerResult<Json<BrowserSessionView>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let session = provider(&state)?
        .set_browser_session(&owner, &id, req.origins)
        .await
        .map_err(map_provider_error)?;
    Ok(Json(session))
}

/// `POST /api/v1/credentials/:id/reset` — clear a provider-side usage meter.
/// Provider-gated: refused with `400` when the provider has no reset.
pub async fn reset_credential(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ResetOutcome>> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let outcome = provider(&state)?.reset(&owner, &id).await.map_err(map_provider_error)?;
    Ok(Json(outcome))
}
