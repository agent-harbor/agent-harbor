// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binding budgets and conversation dispatches (campaign milestone WA5).
//!
//! - `GET|PUT|DELETE /api/v1/binding-budgets/{binding}`: a binding's
//!   lifetime spend ceiling and its ledger ([`crate::binding_ledger`];
//!   `specs/Execution-Profiles.md` § "Binding budgets").
//! - `GET /api/v1/conversation-dispatches`,
//!   `POST /api/v1/conversation-dispatches/{id}/{approve,reject}`: inbound
//!   conversation messages dispatched onto tasks, and the decision on a
//!   draft reply ([`crate::conversation_dispatch`];
//!   `specs/External-Conversation-Routing.md` § "Conversation dispatch").
//!
//! Bindings and conversations are organization-level resources: every route
//! needs an organization owner or operator (on a local single-user server,
//! the local owner). Every statement runs in the organization's signed
//! tenant transaction.

use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use ah_local_db::{BindingBudgets, ConversationDispatches, TenantContext};
use ah_rest_api_contract::{
    BindingLedger, BudgetUnit, ConversationDispatch, ConversationDispatchList,
    ConversationDispatchState, PutBindingBudgetRequest,
};

use crate::error::{ServerError, ServerResult};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

fn require_org_authority(
    principal: &AuthenticatedTenantPrincipal,
    action: &str,
) -> ServerResult<()> {
    if principal.can_access_org_level_resources() {
        Ok(())
    } else {
        Err(ServerError::Forbidden(format!(
            "{action} needs an organization owner or operator"
        )))
    }
}

fn valid_binding(binding: &str) -> ServerResult<()> {
    if crate::binding_ledger::is_valid_binding(binding) {
        Ok(())
    } else {
        Err(ServerError::BadRequest(format!(
            "{binding:?} is not a binding: use schedule:<id> or conversation:<channel-id>"
        )))
    }
}

/// `GET /api/v1/binding-budgets/{binding}`: the binding's ceiling, what its
/// tasks spent (child sessions included) and its unfinished obligations.
#[utoipa::path(
    get,
    path = "/api/v1/binding-budgets/{binding}",
    params(("binding" = String, Path, description = "schedule:<id> or conversation:<channel-id>")),
    responses(
        (status = 200, description = "The binding's ledger", body = BindingLedger),
        (status = 400, description = "Not a binding"),
        (status = 403, description = "Not an organization owner or operator")
    ),
    tag = "binding-budgets"
)]
pub async fn get_binding_budget(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(binding): Path<String>,
) -> ServerResult<Json<BindingLedger>> {
    require_org_authority(&principal, "reading a binding budget")?;
    valid_binding(&binding)?;
    Ok(Json(
        crate::binding_ledger::ledger(&state, tenant_ctx.org_id().as_str(), &binding).await?,
    ))
}

/// `PUT /api/v1/binding-budgets/{binding}`: set the binding's lifetime
/// ceiling. Raising it is the top-up; lowering it below what was spent
/// exhausts the binding (running work continues).
#[utoipa::path(
    put,
    path = "/api/v1/binding-budgets/{binding}",
    params(("binding" = String, Path, description = "schedule:<id> or conversation:<channel-id>")),
    request_body = PutBindingBudgetRequest,
    responses(
        (status = 200, description = "The binding's ledger under the new ceiling", body = BindingLedger),
        (status = 400, description = "Not a binding, or a non-positive total"),
        (status = 403, description = "Not an organization owner or operator")
    ),
    tag = "binding-budgets"
)]
pub async fn put_binding_budget(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(binding): Path<String>,
    Json(request): Json<PutBindingBudgetRequest>,
) -> ServerResult<Json<BindingLedger>> {
    require_org_authority(&principal, "setting a binding budget")?;
    valid_binding(&binding)?;
    if !(request.total.is_finite() && request.total > 0.0) {
        return Err(ServerError::BadRequest(
            "a binding budget's total must be positive".to_string(),
        ));
    }
    let unit = match request.unit {
        BudgetUnit::Tokens => "tokens",
        BudgetUnit::Usd => "usd",
    };
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    BindingBudgets::put(
        tx.as_mut(),
        &org_id,
        &binding,
        unit,
        request.total,
        principal.user_id.as_deref(),
    )
    .await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    tracing::info!(
        target: "ah_audit",
        event = "binding_budget_set",
        org_id,
        binding,
        unit,
        total = request.total,
        user_id = ?principal.user_id,
        "binding budget set"
    );
    Ok(Json(
        crate::binding_ledger::ledger(&state, &org_id, &binding).await?,
    ))
}

/// `DELETE /api/v1/binding-budgets/{binding}`: remove the ceiling (the
/// binding launches uncapped again).
#[utoipa::path(
    delete,
    path = "/api/v1/binding-budgets/{binding}",
    params(("binding" = String, Path, description = "schedule:<id> or conversation:<channel-id>")),
    responses(
        (status = 204, description = "Removed"),
        (status = 403, description = "Not an organization owner or operator"),
        (status = 404, description = "The binding has no budget")
    ),
    tag = "binding-budgets"
)]
pub async fn delete_binding_budget(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(binding): Path<String>,
) -> ServerResult<StatusCode> {
    require_org_authority(&principal, "removing a binding budget")?;
    valid_binding(&binding)?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let removed = BindingBudgets::delete(tx.as_mut(), &org_id, &binding).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ServerError::NotFound(format!(
            "binding {binding} has no budget"
        )))
    }
}

/// `GET /api/v1/conversation-dispatches` query.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
pub struct ConversationDispatchQuery {
    /// Only dispatches in this state (`draft`, `running`, …).
    pub state: Option<String>,
    /// At most this many (default 100, at most 1000).
    pub limit: Option<i64>,
}

/// `GET /api/v1/conversation-dispatches`: the organization's conversation
/// dispatches, oldest first.
#[utoipa::path(
    get,
    path = "/api/v1/conversation-dispatches",
    params(ConversationDispatchQuery),
    responses(
        (status = 200, description = "The dispatches", body = ConversationDispatchList),
        (status = 400, description = "Unknown state"),
        (status = 403, description = "Not an organization owner or operator")
    ),
    tag = "conversation-dispatches"
)]
pub async fn list_conversation_dispatches(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Query(query): Query<ConversationDispatchQuery>,
) -> ServerResult<Json<ConversationDispatchList>> {
    require_org_authority(&principal, "listing conversation dispatches")?;
    if let Some(filter) = &query.state {
        if ConversationDispatchState::parse(filter).is_none() {
            return Err(ServerError::BadRequest(format!(
                "{filter} is not a conversation dispatch state"
            )));
        }
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 1000);
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let stored =
        ConversationDispatches::list(tx.as_mut(), &org_id, query.state.as_deref(), limit).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(ConversationDispatchList {
        items: stored.iter().map(crate::conversation_dispatch::wire).collect(),
    }))
}

async fn decide(
    state: &AppState,
    tenant_ctx: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    dispatch_id: &str,
    approve: bool,
) -> ServerResult<Json<ConversationDispatch>> {
    require_org_authority(
        principal,
        if approve {
            "approving a draft reply"
        } else {
            "rejecting a draft reply"
        },
    )?;
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let decided_by = principal.user_id.clone().unwrap_or_else(|| "local-owner".to_string());
    let mut tx = state.db.begin_tenant_tx(&org_id).await?;
    let Some(current) = ConversationDispatches::get(tx.as_mut(), &org_id, dispatch_id).await?
    else {
        return Err(ServerError::NotFound(format!(
            "no conversation dispatch {dispatch_id}"
        )));
    };
    let decided = ConversationDispatches::decide(
        tx.as_mut(),
        &org_id,
        dispatch_id,
        approve,
        Some(&decided_by),
    )
    .await?;
    if !decided {
        return Err(ServerError::Conflict(format!(
            "conversation dispatch {dispatch_id} is {}, not a draft",
            current.state
        )));
    }
    let after = ConversationDispatches::get(tx.as_mut(), &org_id, dispatch_id)
        .await?
        .ok_or_else(|| ServerError::Internal("a decided dispatch is not readable".to_string()))?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    tracing::info!(
        target: "ah_audit",
        event = if approve { "conversation_draft_approved" } else { "conversation_draft_rejected" },
        org_id,
        dispatch_id,
        decided_by,
        "conversation draft decided"
    );
    Ok(Json(crate::conversation_dispatch::wire(&after)))
}

/// `POST /api/v1/conversation-dispatches/{id}/approve`: approve a draft
/// reply. It is delivered once every earlier reply of its conversation is.
#[utoipa::path(
    post,
    path = "/api/v1/conversation-dispatches/{id}/approve",
    params(("id" = String, Path, description = "The dispatch (cdp_…)")),
    responses(
        (status = 200, description = "Approved", body = ConversationDispatch),
        (status = 403, description = "Not an organization owner or operator"),
        (status = 404, description = "No such dispatch"),
        (status = 409, description = "Not a draft")
    ),
    tag = "conversation-dispatches"
)]
pub async fn approve_conversation_dispatch(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(dispatch_id): Path<String>,
) -> ServerResult<Json<ConversationDispatch>> {
    decide(&state, &tenant_ctx, &principal, &dispatch_id, true).await
}

/// `POST /api/v1/conversation-dispatches/{id}/reject`: reject a draft reply.
/// Nothing is sent, and later replies of the conversation are no longer held
/// back by it.
#[utoipa::path(
    post,
    path = "/api/v1/conversation-dispatches/{id}/reject",
    params(("id" = String, Path, description = "The dispatch (cdp_…)")),
    responses(
        (status = 200, description = "Rejected", body = ConversationDispatch),
        (status = 403, description = "Not an organization owner or operator"),
        (status = 404, description = "No such dispatch"),
        (status = 409, description = "Not a draft")
    ),
    tag = "conversation-dispatches"
)]
pub async fn reject_conversation_dispatch(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(dispatch_id): Path<String>,
) -> ServerResult<Json<ConversationDispatch>> {
    decide(&state, &tenant_ctx, &principal, &dispatch_id, false).await
}
