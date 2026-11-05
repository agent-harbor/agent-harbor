// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor capability advertisement REST surface (Milestones M8.f + M8.g).
//!
//! # Endpoints
//!
//! M8.f shipped the placement-dryrun endpoint that proves the
//! [`ExecutorPlacementMatcher`] works through the REST layer:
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
//! M8.g adds the inventory surface:
//!
//! ```text
//! GET    /api/v1/executors?features=<name>&healthy=true
//!         200 OK { "executors": ["..."] }
//! GET    /api/v1/executors/{id}
//!         200 OK { "executor_id", "features": [...] }
//!         404 if no rows
//! GET    /api/v1/executors/{id}/features
//!         200 OK { "features": [...] }   (empty array allowed)
//! GET    /api/v1/executor-features/catalog
//!         200 OK { "features": [{ "name": "..." }, ...] }
//! GET    /api/v1/executor-features/by-name/{name}
//!         200 OK { "executors": ["..."] }
//!         404 if name fails validation
//! POST   /api/v1/executors/{id}/features/reannounce
//!         202 ACCEPTED (see "Reannounce gap" below)
//! ```
//!
//! # Tenant scoping
//!
//! These endpoints run under the regular tenant middleware (the
//! `Extension<TenantContext>` extractor names the caller's org). Every
//! `executor_features` row carries `org_id`, the organization its
//! executor's issued SVID authorizes (stamped by the executor gateway,
//! migration `20260926000002_executor_features_org`), and on hosted
//! PostgreSQL the relation is under forced tenant row-level security keyed
//! on it.
//!
//! Every endpoint here, the placement dry run and each inventory read, runs
//! inside the caller's signed org transaction
//! ([`ah_local_db::Database::begin_tenant_tx`]), exactly like real
//! placement, and reads through the store's `_on` forms. It answers for the
//! caller's executors only: another organization's executor is absent (an
//! empty list, `known: false`, or 404 from `GET /executors/{id}`), even under
//! the same executor id (an attested executor id is the cloud instance id,
//! which is not unique across organizations). No handler adds an organization
//! predicate of its own; row security is the boundary, so a read on the bare
//! request pool would see no row at all rather than another org's.
//!
//! Locally (SQLite) the transaction carries no org context and nothing
//! filters by tenant: a single-user deployment has one org, and these
//! endpoints return every advertising executor.
//!
//! # Catalog shape
//!
//! `GET /api/v1/executor-features/catalog` returns the 28 canonical
//! names from
//! [`ah_domain_types::executor_features::canonical::all`]. We
//! deliberately ship just the `{ "name": "..." }` shape rather than
//! also publishing a per-feature attribute JSON-Schema: the schema
//! documents in `Executor-Enrollment.md §6.8` are prose, and
//! synthesizing them automatically would be a separate (and
//! invasive) effort. Consumers that need the attribute schema for a
//! given feature should fetch it from the spec; the manager-agent
//! tool surface that consumes this endpoint only needs the name list
//! for autocomplete / dry-run input validation.
//!
//! # Reannounce gap
//!
//! `POST /api/v1/executors/{id}/features/reannounce` is an admin
//! trigger that, end-to-end, should cause the access-point's
//! [`ExecutorRegistry`](../../../ah-cli/src/agent/access_point.rs) to
//! issue a `FeaturesReannounceRequest` over the QUIC control channel
//! to the named executor. The REST server and the access point
//! currently live in **different processes**, so the REST handler
//! has no in-process handle to the connected executor's send stream.
//!
//! For M8.g, the endpoint accepts the request and returns 202 with a
//! note that the trigger has been recorded but the actual dispatch
//! requires the AP's RPC channel. Wiring the cross-process trigger
//! (REST → AP IPC → executor RPC) is tracked as a follow-up for the
//! next milestone; the manager-agent tool surface can already call
//! the endpoint and get a structured acknowledgement.
//!
//! # Manager-agent tool surface
//!
//! M8.g originally planned three read-only manager-agent tools
//! (`executor_inventory`, `executor_feature_lookup`,
//! `executor_placement_dryrun`). On investigation, the manager-agent
//! crate (`ah-bot-manager`) does not yet expose a tool-registration
//! framework comparable to the channel-adapter surface, so wiring
//! these as first-class tools would require designing that surface
//! from scratch.
//!
//! Rather than invent a tool framework, M8.g ships the REST endpoints
//! only. The manager agent can call these HTTP endpoints directly
//! (it already has an HTTP client and credential plumbing). Once
//! `ah-bot-manager` defines a `Tool` trait, the three tools can be
//! shimmed onto these endpoints in a one-file follow-up.

use std::collections::BTreeSet;

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureName, RequiredFeature, canonical,
};
use ah_local_db::ExecutorFeaturesStore;
use ah_local_db::TenantContext;
use ah_local_db::placement::{
    ExecutorPlacementMatcher, PlacementCandidate, PlacementError, UnmetFeatureReason,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::state::AppState;

// =========================================================================
// M8.f: placement-dryrun
// =========================================================================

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
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(request): Json<PlacementDryRunRequest>,
) -> impl IntoResponse {
    debug!(
        required_count = request.required_features.len(),
        "placement-dryrun"
    );
    let store_error = |msg: String| {
        tracing::warn!(error = %msg, "placement-dryrun store error");
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "store_error",
                "detail": msg,
            })),
        )
            .into_response()
    };
    // The same signed-org read as real placement
    // (`crate::placement::choose_executor`): on hosted PostgreSQL the
    // inventory is forced-RLS by the org of each executor's SVID, so the dry
    // run answers for this org's executors and never shows another org's.
    let matcher = ExecutorPlacementMatcher::new(state.db.pool());
    let mut tx = match state.db.begin_tenant_tx(tenant_ctx.org_id().as_ref()).await {
        Ok(tx) => tx,
        Err(error) => return store_error(error.to_string()),
    };
    let matched = matcher.find_candidates_on(&mut tx, &request.required_features).await;
    if let Err(error) = tx.commit().await {
        return store_error(error.to_string());
    }
    match matched {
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
        Err(PlacementError::StoreError(msg)) => store_error(msg),
    }
}

// =========================================================================
// M8.g: inventory endpoints
// =========================================================================

/// The `500 store_error` response every inventory endpoint returns when the
/// store or its transaction fails. Boxed, because it travels as the error
/// variant of the read helpers' results.
fn inventory_store_error(operation: &str, detail: String) -> Box<Response> {
    tracing::warn!(error = %detail, operation, "executor inventory store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({
            "error": "store_error",
            "detail": detail,
        })),
    )
        .into_response()
        .into()
}

/// Open the caller's signed org transaction for one inventory read.
///
/// On hosted PostgreSQL the inventory is forced row-level security keyed on
/// the org of each executor's SVID, so a read answers for the caller's
/// executors inside this transaction and for none on the bare request pool.
/// Locally (SQLite) it is a plain transaction. The transaction only reads;
/// [`end_inventory_read`] commits it before the response is built.
async fn begin_inventory_read<'s>(
    state: &'s AppState,
    tenant_ctx: &TenantContext,
    operation: &str,
) -> Result<sqlx::Transaction<'s, sqlx::Any>, Box<Response>> {
    state
        .db
        .begin_tenant_tx(tenant_ctx.org_id().as_ref())
        .await
        .map_err(|error| inventory_store_error(operation, error.to_string()))
}

/// End the read [`begin_inventory_read`] opened and hand back its result.
async fn end_inventory_read<T>(
    tx: sqlx::Transaction<'_, sqlx::Any>,
    read: ah_local_db::Result<T>,
    operation: &str,
) -> Result<T, Box<Response>> {
    tx.commit()
        .await
        .map_err(|error| inventory_store_error(operation, error.to_string()))?;
    read.map_err(|error| inventory_store_error(operation, error.to_string()))
}

/// Query parameters for `GET /api/v1/executors`.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ListExecutorsQuery {
    /// Comma-separated list of feature names; intersection
    /// semantics when more than one is supplied. When absent /
    /// empty, the endpoint returns every executor that has at least
    /// one advertised feature row.
    #[serde(default)]
    pub features: Option<String>,
    /// When `true`, restrict to executors where the named features
    /// are `Available` (i.e. the M8.f scheduler's hot path).
    /// Defaults to `false`.
    #[serde(default)]
    pub healthy: Option<bool>,
}

/// Response shape for endpoints that return a flat list of executor IDs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutorListBody {
    /// Sorted lexicographically (the underlying store query
    /// guarantees lex order; for the multi-feature intersection
    /// path we re-sort).
    pub executors: Vec<String>,
}

/// The executors of the caller's org that advertise every feature in
/// `feature_names` (all of them when it is empty), read on `conn`.
async fn executors_advertising_all(
    conn: &mut sqlx::AnyConnection,
    feature_names: &[FeatureName],
    healthy_only: bool,
) -> ah_local_db::Result<Vec<String>> {
    if feature_names.is_empty() {
        // No filter — every executor known to the store.
        return ExecutorFeaturesStore::list_known_executors_on(conn).await;
    }
    // Intersect across features. Each lookup returns lex-sorted
    // executor IDs, so we keep a BTreeSet for O(N log N) intersection.
    let mut intersection: Option<BTreeSet<String>> = None;
    for name in feature_names {
        let ids =
            ExecutorFeaturesStore::find_executors_by_feature_on(conn, name, healthy_only).await?;
        let set: BTreeSet<String> = ids.into_iter().collect();
        intersection = Some(match intersection {
            None => set,
            Some(prior) => prior.intersection(&set).cloned().collect(),
        });
    }
    Ok(intersection.unwrap_or_default().into_iter().collect())
}

/// `GET /api/v1/executors?features=<name>&healthy=true`
///
/// List executor IDs filtered by advertised features. With no
/// `features` filter, returns every executor that has at least one
/// row in `executor_features` — this is the "show me everyone you
/// know about" view used by the manager-agent inventory tool.
///
/// Tenant scoping: read in the caller's signed org transaction (see the
/// module docs), so the list names the caller's executors only.
pub async fn list_executors_by_features(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListExecutorsQuery>,
) -> impl IntoResponse {
    const OPERATION: &str = "list-executors";
    let healthy_only = query.healthy.unwrap_or(false);

    let names: Vec<String> = query
        .features
        .as_deref()
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // Validate every name; bail with 400 on any failure so the caller
    // sees the offending one rather than an empty intersection.
    let mut feature_names: Vec<FeatureName> = Vec::with_capacity(names.len());
    for raw in &names {
        match FeatureName::new(raw.clone()) {
            Ok(n) => feature_names.push(n),
            Err(e) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": "invalid_feature_name",
                        "name": raw,
                        "detail": e.to_string(),
                    })),
                )
                    .into_response();
            }
        }
    }

    let mut tx = match begin_inventory_read(&state, &tenant_ctx, OPERATION).await {
        Ok(tx) => tx,
        Err(response) => return *response,
    };
    let read = executors_advertising_all(&mut tx, &feature_names, healthy_only).await;
    match end_inventory_read(tx, read, OPERATION).await {
        Ok(executors) => (
            StatusCode::OK,
            Json(serde_json::to_value(ExecutorListBody { executors }).unwrap()),
        )
            .into_response(),
        Err(response) => *response,
    }
}

/// Response body for `GET /api/v1/executors/{id}`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutorDetailBody {
    pub executor_id: String,
    pub features: Vec<FeatureDescriptor>,
}

/// `executor_id`'s advertised features in the caller's org, read in its
/// signed org transaction.
async fn caller_org_executor_features(
    state: &AppState,
    tenant_ctx: &TenantContext,
    executor_id: &str,
    operation: &str,
) -> Result<Vec<FeatureDescriptor>, Box<Response>> {
    let mut tx = begin_inventory_read(state, tenant_ctx, operation).await?;
    let read = ExecutorFeaturesStore::list_for_executor_on(&mut tx, executor_id).await;
    end_inventory_read(tx, read, operation).await
}

/// `GET /api/v1/executors/{id}`
///
/// Returns the executor's full feature list. 404 if no features are
/// advertised for the given ID (the executor is either unknown, another
/// org's, or has been cleared on disconnect). Use the `/features` sibling
/// endpoint for "exists with zero features" semantics.
///
/// Tenant scoping: read in the caller's signed org transaction (see the
/// module docs), so the features are the caller's executor's even when
/// another org holds an executor under the same id.
pub async fn get_executor_detail(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
) -> impl IntoResponse {
    match caller_org_executor_features(&state, &tenant_ctx, &executor_id, "executor-detail").await {
        Ok(features) if features.is_empty() => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": "executor_not_found",
                "executor_id": executor_id,
            })),
        )
            .into_response(),
        Ok(features) => {
            let body = ExecutorDetailBody {
                executor_id,
                features,
            };
            (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
        }
        Err(response) => *response,
    }
}

/// Response body for `GET /api/v1/executors/{id}/features`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutorFeaturesBody {
    pub features: Vec<FeatureDescriptor>,
}

/// `GET /api/v1/executors/{id}/features`
///
/// Returns the executor's feature list. Unlike `/{id}` (which 404s
/// on zero rows), this endpoint always returns 200 with an array
/// (possibly empty). Callers polling for changes on a connected
/// executor want to distinguish "still alive, zero advertised" from
/// "gone".
///
/// Tenant scoping: read in the caller's signed org transaction (see the
/// module docs); another org's executor reads as an empty list.
pub async fn get_executor_features(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
) -> impl IntoResponse {
    match caller_org_executor_features(&state, &tenant_ctx, &executor_id, "executor-features").await
    {
        Ok(features) => {
            let body = ExecutorFeaturesBody { features };
            (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
        }
        Err(response) => *response,
    }
}

/// One entry in the catalog response.
///
/// We deliberately ship only the canonical name (no attribute
/// schema) — see the module docs "Catalog shape" section for the
/// rationale.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub name: String,
}

/// Response body for `GET /api/v1/executor-features/catalog`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogBody {
    pub features: Vec<CatalogEntry>,
}

/// `GET /api/v1/executor-features/catalog`
///
/// Returns the canonical feature catalog from
/// [`canonical::all`]. Always 200; the response is a static
/// enumeration of the 28 canonical names (the 25 of M8.a,
/// `operations.program`, `sessions.resume` and `sessions.prompt_snapshot`).
pub async fn get_catalog(
    Extension(_tenant_ctx): Extension<TenantContext>,
    State(_state): State<AppState>,
) -> impl IntoResponse {
    let features: Vec<CatalogEntry> = canonical::all()
        .iter()
        .map(|name| CatalogEntry {
            name: name.as_str().to_string(),
        })
        .collect();
    let body = CatalogBody { features };
    (StatusCode::OK, Json(serde_json::to_value(body).unwrap())).into_response()
}

/// `GET /api/v1/executor-features/by-name/{name}`
///
/// Returns the executor IDs advertising a given feature. The name
/// must validate as a [`FeatureName`] (group-dot-name shape). 404
/// is returned for unparseable names; an empty list is returned for
/// validly-shaped names that simply have no advertisers in the caller's
/// org (the lookup is read in its signed org transaction, see the module
/// docs).
pub async fn list_executors_by_feature_name(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    const OPERATION: &str = "executors-by-feature";
    let feature_name = match FeatureName::new(name.clone()) {
        Ok(n) => n,
        Err(e) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "invalid_feature_name",
                    "name": name,
                    "detail": e.to_string(),
                })),
            )
                .into_response();
        }
    };

    let mut tx = match begin_inventory_read(&state, &tenant_ctx, OPERATION).await {
        Ok(tx) => tx,
        Err(response) => return *response,
    };
    let read =
        ExecutorFeaturesStore::find_executors_by_feature_on(&mut tx, &feature_name, false).await;
    match end_inventory_read(tx, read, OPERATION).await {
        Ok(executors) => (
            StatusCode::OK,
            Json(serde_json::to_value(ExecutorListBody { executors }).unwrap()),
        )
            .into_response(),
        Err(response) => *response,
    }
}

/// Response body for `POST /api/v1/executors/{id}/features/reannounce`.
///
/// See the module docs "Reannounce gap" section: this endpoint
/// currently returns 202 with `dispatched: false` because the
/// REST server has no in-process handle to the access point's
/// `ExecutorRegistry`. Future work will close this gap.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReannounceResponseBody {
    pub executor_id: String,
    /// Whether the RPC was actually queued for dispatch to the
    /// executor. Currently always `false` (see module docs).
    pub dispatched: bool,
    /// Whether the caller's org has an advertised inventory for this
    /// executor id, read in its signed org transaction. `false` for an
    /// executor that has not sent its `Hello` yet and for another org's
    /// executor: the trigger is still accepted (an admin may re-announce
    /// ahead of a `Hello`), but it never confirms another org's executor.
    #[serde(default)]
    pub known: bool,
    /// Human-readable note describing the trigger's disposition.
    pub note: &'static str,
}

/// `POST /api/v1/executors/{id}/features/reannounce`
///
/// Admin trigger that should cause the access-point to issue a
/// `FeaturesReannounceRequest` over the QUIC control channel to the
/// named executor. The REST server and the access point run in
/// separate processes today, so the trigger is acknowledged but
/// **not dispatched** in this milestone.
///
/// Returns 202 with `dispatched: false` so callers can wire the
/// endpoint into automation today and start receiving real
/// dispatches once the cross-process trigger lands (planned for
/// the next milestone).
pub async fn trigger_features_reannounce(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(executor_id): Path<String>,
) -> impl IntoResponse {
    // Best-effort: confirm the executor is at least known to the caller's
    // org. We do not 404 unknown executors — the admin may be triggering a
    // re-announce ahead of a Hello.
    let known = matches!(
        caller_org_executor_features(&state, &tenant_ctx, &executor_id, "reannounce").await,
        Ok(features) if !features.is_empty()
    );

    debug!(
        executor_id = %executor_id,
        known,
        "features/reannounce trigger recorded (gap: dispatch requires AP RPC channel)"
    );

    let body = ReannounceResponseBody {
        executor_id,
        dispatched: false,
        known,
        note: "trigger recorded; dispatch requires the access point's RPC channel, which is not yet wired into the REST server (planned follow-up to M8.g)",
    };
    (
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(body).unwrap()),
    )
        .into_response()
}
