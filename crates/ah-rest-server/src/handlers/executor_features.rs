// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor capability advertisement REST surface (Milestone M8.f).
//!
//! M8.f ships a single endpoint that exercises the
//! [`ExecutorPlacementMatcher`] end-to-end through HTTP:
//!
//! ```text
//! POST /api/v1/executor-features/placement-dryrun
//!   Body:     { "required_features": [...] }
//!   200 OK:   { "candidates": [ { "executor_id", "score" }, ... ] }
//!   404 NOT FOUND:
//!             { "error": "no_matching_executor",
//!               "unmet": [ { "name", "reason" }, ... ] }
//! ```
//!
//! This proves the matcher's algorithm works through the REST layer
//! so the M8.g manager-agent tools (`executor_placement_dryrun`,
//! `executor_inventory`, …) can adopt the same response shape.
//!
//! Tenant scoping: the endpoint runs under the regular tenant
//! middleware (same as every other `/api/v1/*` handler), so the
//! tenant context is available via `Extension<TenantContext>`. Since
//! the `executor_features` table is not tenant-scoped at the schema
//! level (executor IDs are globally unique), the matcher does not
//! currently filter by tenant — that filtering will land alongside
//! the M8.g inventory endpoints once executors carry a tenant column.

use ah_domain_types::executor_features::RequiredFeature;
use ah_local_db::TenantContext;
use ah_local_db::placement::{
    ExecutorPlacementMatcher, PlacementCandidate, PlacementError, UnmetFeatureReason,
};
use axum::{
    Json,
    extract::{Extension, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::state::AppState;

/// Request body for `POST /api/v1/executor-features/placement-dryrun`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PlacementDryRunRequest {
    /// The capability requirements to match against connected executors.
    ///
    /// An empty list returns every executor that has at least one
    /// advertised feature row (the identity filter).
    #[serde(default)]
    pub required_features: Vec<RequiredFeature>,
}

/// Successful response body — the ordered candidate list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacementDryRunResponseBody {
    /// Candidate executors, sorted by score descending then
    /// `executor_id` ascending. Empty when `required_features` is
    /// empty and no executor has any advertised inventory.
    pub candidates: Vec<PlacementCandidateView>,
}

/// One executor that satisfies the request (mirror of
/// [`PlacementCandidate`] with public field types).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacementCandidateView {
    /// Identifier of the matching executor.
    pub executor_id: String,
    /// Higher is better; ties broken by `executor_id` ascending.
    pub score: f64,
}

impl From<PlacementCandidate> for PlacementCandidateView {
    fn from(c: PlacementCandidate) -> Self {
        Self {
            executor_id: c.executor_id,
            score: c.score,
        }
    }
}

/// Error response body for the "no matching executor" path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlacementDryRunErrorBody {
    /// Stable error code for machine-readable consumers. Currently
    /// only `"no_matching_executor"`.
    pub error: &'static str,
    /// Deduplicated union of failure reasons across every
    /// considered executor (sorted by feature name asc, then reason
    /// asc, for stable diffing).
    pub unmet: Vec<UnmetFeatureReason>,
}

/// `POST /api/v1/executor-features/placement-dryrun`
///
/// Run the placement matcher against the current `executor_features`
/// table without launching a session. Returns 200 with the candidate
/// list when at least one executor matches; returns 404 with a
/// structured `unmet` list when no executor matches; returns 500 on
/// store errors.
pub async fn placement_dryrun(
    Extension(_tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<PlacementDryRunRequest>,
) -> impl IntoResponse {
    debug!(
        required_count = request.required_features.len(),
        "placement-dryrun"
    );
    let matcher = ExecutorPlacementMatcher::new(state.db.pool());
    match matcher.find_candidates(&request.required_features).await {
        Ok(candidates) => {
            let body = PlacementDryRunResponseBody {
                candidates: candidates.into_iter().map(PlacementCandidateView::from).collect(),
            };
            (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
        }
        Err(PlacementError::NoMatchingExecutor { unmet }) => {
            let body = PlacementDryRunErrorBody {
                error: "no_matching_executor",
                unmet,
            };
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::to_value(body).unwrap()),
            )
                .into_response()
        }
        Err(PlacementError::StoreError(msg)) => {
            tracing::warn!(error = %msg, "placement-dryrun store error");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "store_error",
                    "detail": msg,
                })),
            )
                .into_response()
        }
    }
}
