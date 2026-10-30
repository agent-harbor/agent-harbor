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

/// The status an onboarding refusal answers with. No message carries a key:
/// the library's messages name fields and dashboards only.
fn map_add_account_error(err: crate::credentials_provider::AddAccountError) -> ServerError {
    use crate::credentials_provider::AddAccountError;
    use ah_credentials::onboarding::OnboardError;
    match err {
        AddAccountError::Unsupported(msg) => ServerError::ServiceUnavailable(msg),
        AddAccountError::Forbidden(msg) => ServerError::Forbidden(msg),
        AddAccountError::Onboard(error) => {
            let message = error.to_string();
            match error {
                OnboardError::MissingField { .. } => ServerError::BadRequest(message),
                OnboardError::KeyRefused { .. } => ServerError::UnprocessableEntity(message),
                OnboardError::ProbeUnavailable { .. } => ServerError::ServiceUnavailable(message),
                OnboardError::LabelTaken { .. } | OnboardError::AliasTaken { .. } => {
                    ServerError::Conflict(message)
                }
                // The endpoint passes no pre-seal step; one failing is a server fault.
                OnboardError::BeforeSeal(_) => ServerError::Internal(message),
                // Storage errors can name paths; the detail goes to the log only.
                OnboardError::Credentials(_) => {
                    tracing::warn!("POST /api/v1/accounts: storing the account failed");
                    ServerError::Internal("storing the account failed".to_string())
                }
            }
        }
    }
}

/// The contract view of an onboarding outcome.
fn account_response(
    outcome: ah_credentials::onboarding::OnboardOutcome,
) -> ah_rest_api_contract::CreateAccountResponse {
    use ah_credentials::onboarding::ProbeStatus;
    use ah_rest_api_contract::AccountProbeView;
    ah_rest_api_contract::CreateAccountResponse {
        label: outcome.label,
        provider: outcome.provider.to_string(),
        account_id: outcome.account_id,
        method: outcome.method.to_string(),
        credential_kind: outcome.credential_kind.to_string(),
        probe: match outcome.probe {
            ProbeStatus::Verified {
                windows,
                limits_known,
            } => AccountProbeView::Verified {
                windows,
                limits_known,
            },
            ProbeStatus::Unverified => AccountProbeView::Unverified,
            ProbeStatus::Unchanged => AccountProbeView::Unchanged,
        },
        changed: outcome.changed,
    }
}

/// `POST /api/v1/accounts` — add an account with a key-shaped onboarding
/// method (`specs/Account-Onboarding.md` OB5): the provider's descriptor
/// decides the fields, the key is checked with the provider, and it is stored
/// only if accepted. The response and every error carry no field value.
pub async fn create_account(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<ah_rest_api_contract::CreateAccountRequest>,
) -> ServerResult<(
    axum::http::StatusCode,
    Json<ah_rest_api_contract::CreateAccountResponse>,
)> {
    let owner = resolve_owner(&team_ctx, &principal)?;
    let caps = crate::handlers::login::login_capabilities_for(&request.provider);
    let submission = crate::handlers::login::key_submission(
        &caps,
        request.method.as_deref(),
        request.label.as_deref(),
        request.fields,
        request.probe,
        request.replace,
    )
    .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    let outcome = provider(&state)?
        .add_key_account(&owner, submission)
        .await
        .map_err(map_add_account_error)?;
    let status = if outcome.changed {
        axum::http::StatusCode::CREATED
    } else {
        axum::http::StatusCode::OK
    };
    Ok((status, Json(account_response(outcome))))
}

#[cfg(test)]
mod create_account_tests {
    use super::*;
    use crate::credentials_provider::AddAccountError;
    use ah_credentials::onboarding::OnboardError;

    /// One refusal and the check its mapped status must pass.
    type StatusCase = (AddAccountError, fn(&ServerError) -> bool);

    /// OB5: each refusal answers its status, and a storage failure's detail
    /// (which can name a path) stays out of the response.
    #[test]
    #[serial_test::parallel(env)]
    fn refusals_map_to_their_statuses() {
        let cases: Vec<StatusCase> = vec![
            (
                AddAccountError::Onboard(OnboardError::MissingField {
                    provider: "minimax",
                    field: "group_id".into(),
                    help_url: "https://platform.minimax.io",
                }),
                |e| matches!(e, ServerError::BadRequest(m) if m.contains("group_id")),
            ),
            (
                AddAccountError::Onboard(OnboardError::KeyRefused {
                    provider: "kimi",
                    help_url: "https://platform.moonshot.ai",
                }),
                |e| matches!(e, ServerError::UnprocessableEntity(_)),
            ),
            (
                AddAccountError::Onboard(OnboardError::LabelTaken {
                    provider: "zai",
                    label: "glm".into(),
                }),
                |e| matches!(e, ServerError::Conflict(_)),
            ),
            (
                AddAccountError::Onboard(OnboardError::ProbeUnavailable {
                    provider: "zai",
                    detail: "timeout".into(),
                }),
                |e| matches!(e, ServerError::ServiceUnavailable(_)),
            ),
            (
                AddAccountError::Onboard(OnboardError::Credentials(
                    ah_credentials::error::Error::Encryption("/secret/path".into()),
                )),
                |e| matches!(e, ServerError::Internal(m) if !m.contains("/secret/path")),
            ),
            (AddAccountError::Forbidden("no".into()), |e| {
                matches!(e, ServerError::Forbidden(_))
            }),
        ];
        for (error, expected) in cases {
            let label = format!("{error:?}");
            assert!(expected(&map_add_account_error(error)), "{label}");
        }
    }
}
