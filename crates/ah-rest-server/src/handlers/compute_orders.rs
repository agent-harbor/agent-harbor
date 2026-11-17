// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Prepared compute orders (`specs/Fleet-Balance/Compute-Remedies.md` § 7,
//! FBAL-AREQ9; milestone AQ8). The routes turn an acquisition review's
//! recommendation into an approval request, reusing the AQ2/AQ4 machinery
//! (`handlers/approvals.rs`, `session_capabilities.rs`, `approval_surfaces.rs`):
//!
//! - `POST /api/v1/compute-orders`: prepare the order from the recommendation
//!   and the organization's compute acquisition document
//!   ([`crate::compute_orders`]) and raise it as an approval request of
//!   category `spend.approve` (also `legal.approve` for a contract or a lease).
//!   The request is a payment step for the order's total: a person holding
//!   every required category decides it, unless the operator granted the
//!   session a capability for every one of them, each within its limits
//!   (`specs/Fleet-Balance/Fleet-Economics.md`): `pay`, within its caps and
//!   payees, for `spend.approve`, and for a contract or a lease `sign` too, for
//!   `legal.approve`. Such an order completes on the grants after their cancel
//!   window, audited on the request and on each grant; with `pay` alone a lease
//!   still waits for a person.
//! - `GET /api/v1/compute-orders/{id}`: the order, its request and whether the
//!   machines it bought have enrolled.
//!
//! Verification is not a route: the executor gateway reports each executor it
//! admits, with the instant its organization first issued it an SVID, to
//! [`crate::compute_orders::verify_orders_on_enrollment`], so no caller can
//! claim a machine enrolled.

use ah_local_db::TenantContext;
use ah_rest_api_contract::org::RequestCategory;
use ah_rest_api_contract::{ComputeOrder, CreateApprovalRequest, CreateComputeOrder};
use axum::{
    Extension, Json,
    extract::{Path, State},
};

use crate::compute_orders::{
    AcquisitionDocument, MAX_DOCUMENT_BYTES, build_order, order_evidence, order_step,
    order_surface, required_categories,
};
use crate::error::{ServerError, ServerResult};
use crate::handlers::approvals::{
    ApprovalExtras, approval_document, load_request, parse_expiry, raise_approval_with,
    request_response, resolve_caller,
};
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::sdk_auth::SdkAuthContext;
use crate::state::AppState;

/// Read the organization's compute acquisition document, or say why an order
/// cannot be prepared without one.
async fn load_acquisition_document(state: &AppState) -> ServerResult<AcquisitionDocument> {
    let Some(path) = state.config.compute_acquisition_guide.clone() else {
        return Err(ServerError::Conflict(
            "no compute acquisition document is configured (fleet.compute-acquisition.guide-path); \
             write one, see ah-lib/guides/Acquiring-Compute.md, then ask for the order again"
                .to_string(),
        ));
    };
    let unreadable = |why: String| {
        ServerError::Conflict(format!(
            "the compute acquisition document cannot be read: {why}"
        ))
    };
    let size = tokio::fs::metadata(&path)
        .await
        .map_err(|error| unreadable(error.kind().to_string()))?
        .len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(unreadable(format!(
            "it is larger than {MAX_DOCUMENT_BYTES} bytes"
        )));
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .map_err(|error| unreadable(error.kind().to_string()))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "acquisition document".to_string());
    AcquisitionDocument::parse(&name, &text).map_err(ServerError::Conflict)
}

/// POST /api/v1/compute-orders
#[utoipa::path(
    post,
    path = "/api/v1/compute-orders",
    request_body = CreateComputeOrder,
    responses(
        (status = 200, description = "The prepared order and the approval request that carries it: `Pending` for a person holding every required category, or completed on the session's grants when they cover every one (`pay`, and `sign` for a contract or lease)", body = ComputeOrder),
        (status = 400, description = "The recommendation cannot be prepared (lines, prices, dates, currency, surface)", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 403, description = "The caller may not raise a request for the named session or task", body = ah_rest_api_contract::ProblemDetails),
        (status = 409, description = "No readable compute acquisition document, or one without the delivery or hosting details the order needs", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "compute-orders"
)]
pub async fn create_compute_order(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Json(body): Json<CreateComputeOrder>,
) -> ServerResult<Json<ComputeOrder>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let expires_at = parse_expiry(&body.expires_at)?;
    let document = load_acquisition_document(&state).await?;
    let order = build_order(
        &body.recommendation,
        &document,
        &expires_at,
        chrono::Utc::now().date_naive(),
    )
    .map_err(ServerError::BadRequest)?;

    // The order is a payment step: the category a person needs is spend.approve
    // whatever the agent says, and a contract or a lease adds legal.approve
    // (which a session's `sign` grant covers, together with `pay`).
    let mut required = required_categories(&body.recommendation).into_iter();
    let category = required.next().unwrap_or(RequestCategory::SpendApprove);
    let request = CreateApprovalRequest {
        category: category.as_str().to_string(),
        step: order_step(&order),
        evidence: order_evidence(&order),
        task_id: body.task_id.clone(),
        session_id: body.session_id.clone(),
        surface: order_surface(&body.recommendation).map_err(ServerError::BadRequest)?,
        expires_at: expires_at.clone(),
    };
    // Boxed like `raise_approval`: the raising state machine is large.
    let record = Box::pin(raise_approval_with(
        &state,
        &tenant,
        &caller,
        sdk.as_ref().map(|s| &s.0),
        request,
        ApprovalExtras {
            also_requires: required.collect(),
            order: Some(order),
        },
    ))
    .await?;
    order_response(&record).map(Json)
}

/// GET /api/v1/compute-orders/{id}
#[utoipa::path(
    get,
    path = "/api/v1/compute-orders/{id}",
    params(("id" = String, Path, description = "The id of the approval request that carries the order")),
    responses(
        (status = 200, description = "The order, its request and whether its machines have enrolled", body = ComputeOrder),
        (status = 400, description = "Malformed id", body = ah_rest_api_contract::ProblemDetails),
        (status = 401, description = "No valid credential (multi-tenant mode)", body = ah_rest_api_contract::ProblemDetails),
        (status = 404, description = "No such request, one of another agent's task, or one that carries no compute order", body = ah_rest_api_contract::ProblemDetails)
    ),
    tag = "compute-orders"
)]
pub async fn get_compute_order(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<RequestPrincipal>,
    Extension(tenant_principal): Extension<AuthenticatedTenantPrincipal>,
    sdk: Option<Extension<SdkAuthContext>>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<ComputeOrder>> {
    let caller = resolve_caller(&principal, &tenant_principal, sdk.as_ref().map(|s| &s.0));
    let record = load_request(&state, &tenant, &caller, &id).await?;
    order_response(&record).map(Json)
}

/// The order and request of a stored approval request, or `404` when it
/// carries no order (it is some other kind of approval request).
fn order_response(record: &ah_local_db::LoginRequestRecord) -> ServerResult<ComputeOrder> {
    let document = approval_document(record)?;
    let order = document.order.clone().map(|order| *order).ok_or_else(|| {
        ServerError::NotFound(format!("Request {} carries no compute order", record.id))
    })?;
    Ok(ComputeOrder {
        request: request_response(record)?,
        order,
    })
}
