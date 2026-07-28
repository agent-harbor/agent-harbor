// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read-only usage and quota views for the caller's own org.
//!
//! Both handlers delegate to the same counters the admin dashboard uses
//! ([`crate::usage::compute_usage_stats`] and [`crate::quotas::read_quotas`]),
//! so a tenant and an operator looking at the same org always see the same
//! numbers. Quotas are read-only here on purpose: raising your own limit is an
//! operator action, and the portal router simply has no route for it.

use crate::portal::auth::PortalActor;
use crate::portal::models::{PortalQuotas, PortalUsageStats};
use crate::quotas::read_quotas;
use crate::tenants::{AdminApiError, AdminApiState};
use crate::usage::compute_usage_stats;
use axum::{Extension, Json, extract::State};
use std::sync::Arc;
use tracing::debug;

/// Get usage statistics for the caller's own org.
///
/// # Security
/// Requires portal authentication. Every underlying counter is scoped by the
/// authenticated org id, and the response omits `org_id`.
#[utoipa::path(
    get,
    path = "/portal/usage",
    responses(
        (status = 200, description = "The caller's usage statistics", body = PortalUsageStats),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn get_usage_stats(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
) -> Result<Json<PortalUsageStats>, AdminApiError> {
    debug!("Portal: computing own usage statistics");

    let stats = compute_usage_stats(&state, actor.org_id()).await?;
    Ok(Json(stats.into()))
}

/// Get the quota limits configured for the caller's own org.
///
/// # Security
/// Requires portal authentication. Read-only: there is no portal route that
/// writes quotas.
///
/// # Response
/// An absent field means the org has no limit configured for that resource.
#[utoipa::path(
    get,
    path = "/portal/quotas",
    responses(
        (status = 200, description = "The caller's quota limits", body = PortalQuotas),
        (status = 401, description = "Unauthorized", body = ErrorResponse),
        (status = 500, description = "Internal server error", body = ErrorResponse),
    ),
    tag = "portal"
)]
pub async fn get_quotas(
    State(state): State<Arc<AdminApiState>>,
    Extension(actor): Extension<PortalActor>,
) -> Result<Json<PortalQuotas>, AdminApiError> {
    debug!("Portal: reading own quotas");

    let quotas = read_quotas(&state, actor.org_id()).await?;
    Ok(Json(quotas.into()))
}
