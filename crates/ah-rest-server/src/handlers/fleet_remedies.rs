// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remedies routes (`specs/Fleet-Balance/Remedies.md` § REST; FBAL-M4;
//! contract in [`ah_rest_api_contract::fleet_remedies`]):
//!
//! - `GET /api/v1/fleet/remedies?status=&kind=`: the caller's
//!   organization's remedies in rank order, `{"items": [...]}`. With
//!   `status=offered` the items are the popup's projection
//!   ([`OfferedRemedy`]: no options, so never a price); otherwise the full
//!   records;
//! - `GET /api/v1/fleet/remedies/{id}`: one record with its options,
//!   prices and evidence;
//! - `POST /api/v1/fleet/remedies/{id}/dismiss`: dismisses (or declines)
//!   it and snoozes its action for its pool, or records a standing rule.
//!
//! Accepting a remedy is FBAL-M5's and is not served here.
//!
//! **Visibility** is the fleet balance's (`handlers::fleet_balance`): a
//! caller who may not enumerate the organization's executors gets the same
//! `403` problem document, and an entitled caller reaches its own
//! organization's remedies only; another organization's id reads as absent
//! (`404`), on a hosted PostgreSQL by the forced tenant floor as well as by
//! the query. **Authentication:** the tree is a data endpoint of the
//! `account-limits` source, as the balance is (`data_auth`).

use ah_rest_api_contract::fleet_remedies::RemedyId;
use ah_rest_api_contract::fleet_remedies::{
    DismissRemedyRequest, OfferedRemedy, Remedy, RemedyItems, RemedyQuery, parse_snooze,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use crate::fleet_remedies::{self, Dismissal, RemedyError};
use crate::handlers::fleet_balance::{problem, visible_org};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_fleet_balance::remedies::RemedyConfig;
use ah_local_db::TeamContext;

/// The problem type of a malformed query or body.
const INVALID_REQUEST_TYPE: &str =
    "https://docs.agent-harbor.com/errors/fleet-remedies/invalid-request";

/// The problem type of an unknown remedy id.
const NOT_FOUND_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-remedies/not-found";

/// The problem type of a step the remedy's lifecycle refuses, or of a
/// record that changed meanwhile.
const CONFLICT_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-remedies/conflict";

/// The problem type of a store failure.
const INTERNAL_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-remedies/internal";

/// The response of a failed operation, as a problem document. Store
/// failures are logged and answered without their detail.
fn failure(error: RemedyError) -> Response {
    match error {
        RemedyError::NotFound(id) => problem(
            StatusCode::NOT_FOUND,
            NOT_FOUND_TYPE,
            format!("no remedy {id}"),
        ),
        RemedyError::Refused(refusal) => {
            problem(StatusCode::CONFLICT, CONFLICT_TYPE, refusal.to_string())
        }
        RemedyError::Stale(id) => problem(
            StatusCode::CONFLICT,
            CONFLICT_TYPE,
            format!("remedy {id} changed meanwhile; read it again"),
        ),
        error @ (RemedyError::Database(_)
        | RemedyError::Corrupt { .. }
        | RemedyError::Exists(_)) => {
            tracing::error!(%error, "fleet remedies");
            problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                INTERNAL_TYPE,
                "the remedies could not be read or written".to_string(),
            )
        }
    }
}

/// The remedy id of a path, or the `404` of an unknown remedy: a path id
/// that is not `rem_<ulid>` names no stored remedy, and is answered as an
/// unknown well-formed id is, so a probe learns nothing more.
fn known_id(id: &str) -> Option<RemedyId> {
    RemedyId::parse(id).ok()
}

/// The `404` of the remedy `id`.
fn not_found(id: &str) -> Response {
    failure(RemedyError::NotFound(id.to_string()))
}

/// `GET /api/v1/fleet/remedies?status=&kind=`.
pub async fn list_remedies(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let query = match RemedyQuery::parse(raw_query.as_deref()) {
        Ok(query) => query,
        Err(error) => {
            return problem(
                StatusCode::BAD_REQUEST,
                INVALID_REQUEST_TYPE,
                error.to_string(),
            );
        }
    };
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    let remedies = match fleet_remedies::list(&state.db, &org_id, &query).await {
        Ok(remedies) => remedies,
        Err(error) => return failure(error),
    };
    if query.wants_offered_projection() {
        Json(RemedyItems {
            items: remedies.iter().map(OfferedRemedy::from).collect::<Vec<_>>(),
        })
        .into_response()
    } else {
        Json(RemedyItems { items: remedies }).into_response()
    }
}

/// `GET /api/v1/fleet/remedies/{id}`.
pub async fn get_remedy(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    let Some(id) = known_id(&id) else {
        return not_found(&id);
    };
    match fleet_remedies::get(&state.db, &org_id, id.as_str()).await {
        Ok(Some(remedy)) => Json::<Remedy>(remedy).into_response(),
        Ok(None) => failure(RemedyError::NotFound(id.to_string())),
        Err(error) => failure(error),
    }
}

/// `POST /api/v1/fleet/remedies/{id}/dismiss` with `{"snooze": "24h"}`,
/// `{"rule": true}` or `{}`: the dismissed record.
pub async fn dismiss_remedy(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    // An empty body is `{}`; anything else must be the request object. The
    // object is required explicitly: serde would otherwise read a struct
    // from a JSON array too, so `[]` would pass as `{}`.
    let request: DismissRemedyRequest = if body.is_empty() {
        DismissRemedyRequest::default()
    } else {
        let parsed = serde_json::from_slice::<serde_json::Value>(&body).and_then(|value| {
            if value.is_object() {
                serde_json::from_value(value)
            } else {
                Err(serde::de::Error::custom("the body must be a JSON object"))
            }
        });
        match parsed {
            Ok(request) => request,
            Err(error) => {
                return problem(
                    StatusCode::BAD_REQUEST,
                    INVALID_REQUEST_TYPE,
                    format!(
                        "the dismissal is {{\"snooze\": \"24h\"}} or {{\"rule\": true}}: {error}"
                    ),
                );
            }
        }
    };
    let snooze = match request.snooze.as_deref().map(parse_snooze) {
        None => RemedyConfig::default().snooze,
        Some(Ok(snooze)) => snooze,
        Some(Err(error)) => {
            return problem(
                StatusCode::BAD_REQUEST,
                INVALID_REQUEST_TYPE,
                error.to_string(),
            );
        }
    };
    let Some(id) = known_id(&id) else {
        return not_found(&id);
    };
    let dismissal = Dismissal {
        snooze,
        rule: request.rule,
        by: principal
            .user_id
            .clone()
            .filter(|user| !user.is_empty())
            .unwrap_or_else(|| "operator".to_string()),
    };
    match fleet_remedies::dismiss(
        &state.db,
        &state.fleet_remedy_events,
        &org_id,
        id.as_str(),
        &dismissal,
        chrono::Utc::now(),
    )
    .await
    {
        Ok(remedy) => Json::<Remedy>(remedy).into_response(),
        Err(error) => failure(error),
    }
}
