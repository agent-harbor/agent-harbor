// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `/api/v1/cloud-sessions`: the hub's copy of the cloud-session registry
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Registry (CLD-AREQ1)").
//!
//! - `GET /cloud-sessions` lists the records, filtered by `account`,
//!   `batch_id` and `state`;
//! - `GET /cloud-sessions/{id}` answers one record, `404` when absent;
//! - `POST /cloud-sessions` merges a batch of at most 500 records, all or
//!   nothing, by the record's one merge rule
//!   (`ah_domain_types::cloud_session::merge_cloud_session`, applied by
//!   `ah_local_db::CloudSessionStore` inside its transaction), and answers
//!   the merged record of each. An invalid record or a conflict (two
//!   different values of a launch fact) is a `400` naming the session and
//!   the field, and nothing of the batch is stored.
//!
//! The routes use the server's normal authentication: the tenant middleware
//! resolves the caller's [`TenantContext`], whose organization scopes every
//! row. They are mounted on the open server only, like the account
//! standings: `cloud_sessions` is one of the real-hosted posture's unserved
//! tenant tables. The hub keeps nothing in memory: every answer is a read of
//! the rows.

use ah_domain_types::cloud_session::{
    CLOUD_SESSIONS_MAX_RECORDS, CloudSessionFilter, CloudSessionRecord, CloudSessionsExchange,
    is_session_id,
};
use ah_local_db::{CloudSessionStore, TenantContext};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};

use crate::{ServerResult, error::ServerError, state::AppState};

/// A store error as the answer: a refusal is the caller's `400`, naming the
/// session and the field; anything else is the server's.
fn answer_of(error: ah_local_db::Error) -> ServerError {
    match error {
        ah_local_db::Error::CloudSessionConflict(conflict) => {
            ServerError::BadRequest(conflict.to_string())
        }
        ah_local_db::Error::CloudSessionInvalid(invalid) => {
            ServerError::BadRequest(invalid.to_string())
        }
        other => ServerError::Database(other),
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/cloud-sessions",
    params(ah_domain_types::cloud_session::CloudSessionFilter),
    responses(
        (status = 200, description = "The registry's records that pass the filters, ordered by session id", body = ah_domain_types::cloud_session::CloudSessionsExchange),
        (status = 401, description = "Not authenticated")
    ),
    tag = "cloud-sessions"
)]
/// List the registry's records (spec § Registry, "Hub store").
pub async fn list_cloud_sessions(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(filter): Query<CloudSessionFilter>,
) -> ServerResult<Json<CloudSessionsExchange>> {
    let records = CloudSessionStore::new(state.db.pool())
        .list(tenant.org_id().as_str(), &filter)
        .await?
        .into_iter()
        .map(|stored| stored.record)
        .collect();
    Ok(Json(CloudSessionsExchange { records }))
}

#[utoipa::path(
    get,
    path = "/api/v1/cloud-sessions/{id}",
    params(("id" = String, Path, description = "The cloud session id (`session_…` or `cse_…`)")),
    responses(
        (status = 200, description = "The session's record", body = ah_domain_types::cloud_session::CloudSessionRecord),
        (status = 400, description = "Not a cloud session id"),
        (status = 401, description = "Not authenticated"),
        (status = 404, description = "The registry holds no record of the session")
    ),
    tag = "cloud-sessions"
)]
/// One record of the registry.
pub async fn get_cloud_session(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ServerResult<Json<CloudSessionRecord>> {
    if !is_session_id(&id) {
        return Err(ServerError::BadRequest(
            "not a cloud session id (`session_…` or `cse_…`)".to_string(),
        ));
    }
    CloudSessionStore::new(state.db.pool())
        .get(tenant.org_id().as_str(), &id)
        .await?
        .map(|stored| Json(stored.record))
        .ok_or_else(|| ServerError::NotFound(format!("no cloud session {id} in the registry")))
}

#[utoipa::path(
    post,
    path = "/api/v1/cloud-sessions",
    request_body = ah_domain_types::cloud_session::CloudSessionsExchange,
    responses(
        (status = 200, description = "The merged record of each posted session, in the order posted", body = ah_domain_types::cloud_session::CloudSessionsExchange),
        (status = 400, description = "More than 500 records, an invalid record, or two different values of a launch fact; names the session and the field, and nothing is stored"),
        (status = 401, description = "Not authenticated")
    ),
    tag = "cloud-sessions"
)]
/// Merge a batch of records into the registry, all or nothing, and answer
/// the merged records (spec § Registry, "Merge").
pub async fn exchange_cloud_sessions(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(posted): Json<CloudSessionsExchange>,
) -> ServerResult<Json<CloudSessionsExchange>> {
    if posted.records.len() > CLOUD_SESSIONS_MAX_RECORDS {
        return Err(ServerError::BadRequest(format!(
            "at most {CLOUD_SESSIONS_MAX_RECORDS} cloud session records per request"
        )));
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let records = CloudSessionStore::new(state.db.pool())
        .exchange(tenant.org_id().as_str(), &posted.records, now_ms)
        .await
        .map_err(answer_of)?;
    Ok(Json(CloudSessionsExchange { records }))
}
