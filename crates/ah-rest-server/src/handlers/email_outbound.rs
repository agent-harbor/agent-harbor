// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST routes for the first message an agent sends from an agent mailbox to a
//! new address, and for the addresses a bounce or complaint suppressed
//! (`specs/Communication-Channels.md` EML-AREQ2). The behavior lives in
//! [`crate::email_first_message`]; these handlers tell a person from an agent
//! by the validated credential ([`resolve_caller`]) and scope everything to the
//! caller's organization.
//!
//! Routes:
//! - POST   /api/v1/email/outbound                    - start a first message
//! - GET    /api/v1/email/outbound/{id}               - where it is (sends nothing)
//! - POST   /api/v1/email/outbound/{id}/deliver       - send it once it is approved
//! - GET    /api/v1/email/suppressions                - suppressed addresses (a person's)
//! - DELETE /api/v1/email/suppressions/{address}      - lift one (a person's)

use crate::email_first_message;
use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{caller_holds, require_person, resolve_caller};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;
use ah_local_db::{EmailSuppressions, TenantContext};
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{
    EmailSuppressionList, EmailSuppressionView, FirstEmailStatus, SendFirstEmailRequest,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};

/// POST /api/v1/email/outbound
///
/// An agent starts a first message from an agent mailbox to an address it has
/// no thread with. The message waits on an approval request unless a capability
/// grant of the session covers it; call `deliver` (or poll `GET`) for the
/// outcome. A recipient suppressed after a bounce or complaint is refused
/// outright (`409`) with no request raised.
pub async fn send_first_email(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Json(body): Json<SendFirstEmailRequest>,
) -> ServerResult<Json<FirstEmailStatus>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_first_message::start(&state, &tenant, &caller, sdk.as_ref().map(|s| &s.0), body)
        .await
        .map(Json)
}

/// GET /api/v1/email/outbound/{id}
///
/// Where the first message is: waiting on its approval, approved, sent (with
/// its `Message-ID` and thread), or not sent and why. Sends nothing.
pub async fn get_first_email(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<FirstEmailStatus>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_first_message::status(&state, &tenant, &caller, &id).await.map(Json)
}

/// POST /api/v1/email/outbound/{id}/deliver
///
/// Send the message once its request is approved, exactly once: the text is
/// the approved one and the recipient the stored one, whatever the caller
/// sends. Idempotent: asking again returns the sent message's ids.
pub async fn deliver_first_email(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<FirstEmailStatus>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    email_first_message::deliver(&state, &tenant, &caller, &id).await.map(Json)
}

/// GET /api/v1/email/suppressions
///
/// The addresses the caller's organization no longer writes to. A person's: an
/// agent learns of a suppression from the refusal of a send.
pub async fn list_email_suppressions(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
) -> ServerResult<Json<EmailSuppressionList>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(
        &caller,
        "an agent cannot read the organization's email suppressions",
    )?;
    let org_id = tenant.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    let rows = EmailSuppressions::list(tx.as_mut(), &org_id).await?;
    tx.commit().await.map_err(internal)?;
    let items: Vec<EmailSuppressionView> = rows
        .into_iter()
        .map(|row| EmailSuppressionView {
            address: row.address,
            reason: row.reason.as_str().to_string(),
            code: row.code,
            channel_id: row.channel_id,
            suppressed_at: row.suppressed_at,
        })
        .collect();
    let total = i64::try_from(items.len()).unwrap_or(i64::MAX);
    Ok(Json(EmailSuppressionList { items, total }))
}

/// DELETE /api/v1/email/suppressions/{address}
///
/// Lift a suppression (the person knows the address is reachable again). A
/// person holding `publication.approve`, the category that decides a message
/// to a counterparty, may; an agent's credential is refused.
pub async fn lift_email_suppression(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(address): Path<String>,
) -> ServerResult<StatusCode> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    require_person(&caller, "an agent cannot lift an email suppression")?;
    if !caller_holds(
        &state,
        &tenant,
        &principal,
        RequestCategory::PublicationApprove,
    )
    .await
    {
        return Err(ServerError::Forbidden(
            "lifting a suppression needs the publication.approve grant".to_string(),
        ));
    }
    let org_id = tenant.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await.map_err(internal)?;
    let lifted = EmailSuppressions::lift(tx.as_mut(), &org_id, &address).await?;
    tx.commit().await.map_err(internal)?;
    if !lifted {
        return Err(ServerError::NotFound(format!(
            "'{address}' is not suppressed"
        )));
    }
    tracing::info!(
        target: "ah_audit",
        event = "email_suppression_lifted",
        actor = %caller.id,
        address = %address,
        "an email suppression was lifted"
    );
    Ok(StatusCode::NO_CONTENT)
}

fn internal(error: impl std::fmt::Display) -> ServerError {
    ServerError::Internal(error.to_string())
}
