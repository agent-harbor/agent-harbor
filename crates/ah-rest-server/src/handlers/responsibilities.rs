// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Responsibility bindings over REST (`specs/Session-Handles.md` SH-AREQ9,
//! SH-AREQ10), what `ah session responsibility bind|unbind|list` call:
//!
//! * `GET /api/v1/responsibilities`: every binding, with its handle's live
//!   holder or, with none, what the hub knows of the last one. An ended
//!   session is never shown as the holder.
//! * `PUT /api/v1/responsibilities/{label}` with `{"handle":
//!   "<qualifier>:<name>"}`: bind the label to that handle.
//! * `DELETE /api/v1/responsibilities/{label}`: remove the binding.
//!
//! A bind or an unbind changes who holds the responsibility, so its standing
//! digest entry is restated (`crate::responsibility_feed`): the new holder is
//! sent the count, a former holder's entry is retracted.
//!
//! Bindings are kept per tenant by the stores that claim handles: a
//! single-user hub, whose caller is its operator. A multi-tenant server
//! (whose store claims no handles until Session-Handles milestone M7)
//! answers `501` on every route.

use ah_domain_types::session_handle::{ResponsibilityLabel, SessionRef};
use ah_local_db::TenantContext;
use ah_local_db::session_responsibilities::{
    HandleHolder, ResponsibilityBinding, SessionResponsibilities,
};
use ah_rest_api_contract::{
    BindResponsibilityRequest, ResponsibilityBindingList, ResponsibilityBindingView,
    ResponsibilityHolder, ResponsibilityLastHolder, SessionHandleView,
};
use axum::{
    Json,
    extract::{Extension, Path, State},
    http::StatusCode,
};

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::session_handles::{ResponsibilityContext, serves_handles};
use crate::state::AppState;

/// Refuse a server that keeps no bindings.
fn require_bindings_served(state: &AppState) -> ServerResult<()> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
        || !serves_handles(&state.db)
    {
        return Err(ServerError::NotImplemented(
            "responsibility bindings are kept only by single-user hubs (SQLite stores) until \
             Session-Handles milestone M7"
                .to_string(),
        ));
    }
    Ok(())
}

fn parse_label(label: &str) -> ServerResult<ResponsibilityLabel> {
    ResponsibilityLabel::parse(label).map_err(|error| ServerError::BadRequest(error.to_string()))
}

/// A binding as the listing shows it, with who holds its handle.
fn binding_view(
    binding: &ResponsibilityBinding,
    configured: bool,
    holder: HandleHolder,
) -> ResponsibilityBindingView {
    let (holder, last_holder) = match holder {
        HandleHolder::Live(live) => (
            Some(ResponsibilityHolder {
                id: live.session_id,
                handle: SessionHandleView::of(&live.handle),
            }),
            None,
        ),
        HandleHolder::None { last } => (
            None,
            last.map(|(binding, ended_at)| ResponsibilityLastHolder {
                id: binding.session_id,
                handle: SessionHandleView::of(&binding.handle).superseded(true),
                ended_at,
            }),
        ),
    };
    ResponsibilityBindingView {
        label: binding.label.as_str().to_string(),
        handle: binding.handle_display(),
        source: if configured { "configuration" } else { "hub" }.to_string(),
        bound_at: binding.bound_at.clone(),
        holder,
        last_holder,
    }
}

/// `GET /api/v1/responsibilities` (SH-AREQ10).
pub async fn list_responsibilities(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> ServerResult<Json<ResponsibilityBindingList>> {
    require_bindings_served(&state)?;
    let context = ResponsibilityContext::of(&state, &tenant_ctx);
    let org_id = tenant_ctx.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(ServerError::Database)?;
    let mut bindings = Vec::new();
    for (binding, configured) in
        context.bindings_on(tx.as_mut(), org_id).await.map_err(ServerError::Database)?
    {
        let holder = SessionResponsibilities::holder_on(tx.as_mut(), org_id, &binding)
            .await
            .map_err(ServerError::Database)?;
        bindings.push(binding_view(&binding, configured, holder));
    }
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    Ok(Json(ResponsibilityBindingList { bindings }))
}

/// `PUT /api/v1/responsibilities/{label}` (SH-AREQ9): bind `label` to a full
/// handle. One handle per label: an earlier binding of the label is
/// replaced. A label declared in configuration is refused (`409`): the
/// configuration is where it changes.
pub async fn bind_responsibility(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(label): Path<String>,
    Json(request): Json<BindResponsibilityRequest>,
) -> ServerResult<Json<ResponsibilityBindingView>> {
    require_bindings_served(&state)?;
    let label = parse_label(&label)?;
    let SessionRef::Full { qualifier, name } = SessionRef::parse(&request.handle) else {
        return Err(ServerError::BadRequest(format!(
            "`{}` is not a full handle: a responsibility is bound to a handle \
             `<qualifier>:<name>`",
            request.handle
        )));
    };
    let context = ResponsibilityContext::of(&state, &tenant_ctx);
    if context.configured.contains_key(label.as_str()) {
        return Err(ServerError::Conflict(format!(
            "responsibility `{label}` is declared in the hub's configuration \
             ([session-directory.responsibilities]); change it there"
        )));
    }
    let org_id = tenant_ctx.org_id().as_str();
    let binding = ResponsibilityBinding::new(label, &qualifier, name);
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(ServerError::Database)?;
    SessionResponsibilities::bind_on(tx.as_mut(), org_id, &binding)
        .await
        .map_err(ServerError::Database)?;
    let stored = SessionResponsibilities::get_on(tx.as_mut(), org_id, &binding.label)
        .await
        .map_err(ServerError::Database)?
        .unwrap_or(binding);
    let holder = SessionResponsibilities::holder_on(tx.as_mut(), org_id, &stored)
        .await
        .map_err(ServerError::Database)?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    crate::responsibility_feed::restate_soon(
        &state,
        org_id,
        &format!("responsibility:{}", stored.label.as_str()),
    );
    Ok(Json(binding_view(&stored, false, holder)))
}

/// `DELETE /api/v1/responsibilities/{label}` (SH-AREQ9): `204`, or `404`
/// when the hub keeps no binding of the label. A label declared only in
/// configuration is refused (`409`).
pub async fn unbind_responsibility(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(label): Path<String>,
) -> ServerResult<StatusCode> {
    require_bindings_served(&state)?;
    let label = parse_label(&label)?;
    let context = ResponsibilityContext::of(&state, &tenant_ctx);
    let org_id = tenant_ctx.org_id().as_str();
    let mut tx = state.db.begin_tenant_tx(org_id).await.map_err(ServerError::Database)?;
    let removed = SessionResponsibilities::unbind_on(tx.as_mut(), org_id, &label)
        .await
        .map_err(ServerError::Database)?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    if removed.is_some() {
        crate::responsibility_feed::restate_soon(
            &state,
            org_id,
            &format!("responsibility:{}", label.as_str()),
        );
    }
    match removed {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None if context.configured.contains_key(label.as_str()) => {
            Err(ServerError::Conflict(format!(
                "responsibility `{label}` is declared in the hub's configuration \
                 ([session-directory.responsibilities]); remove it there"
            )))
        }
        None => Err(ServerError::NotFound(format!(
            "responsibility `{label}` is not bound"
        ))),
    }
}
