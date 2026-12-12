// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/fleet/balance` and the `balance` events of
//! `GET /api/v1/fleet/events` (`specs/Fleet-Balance/Balance-Model.md`,
//! Interfaces and Snapshot additions; contract in
//! [`ah_rest_api_contract::fleet_balance`]).
//!
//! Both endpoints serve the snapshot of the caller's organization that the
//! [`FleetBalanceSource`](crate::fleet_balance::FleetBalanceSource) in
//! [`AppState::fleet_balance`] holds: computed by the server's aggregator
//! (FBAL-M2, [`crate::fleet_balance`]) or scripted by a test. A `GET` reads
//! the cached snapshot and never computes. Without a source, or before the
//! organization's first snapshot, `GET /fleet/balance` answers `501` with a
//! problem document whose type names the balance as not computed: the WebUI
//! (`fleet-pulse/live-services.ts`) and the tray treat `404`/`501` as their
//! designed gap, not as a fault.
//!
//! **Visibility** follows `ah executor list` (Fleet-Capacity.md, Surfaces):
//! a caller who may not enumerate the organization's executors
//! ([`fleet_entitlement`]) is refused with a `403` problem document of type
//! [`FORBIDDEN_TYPE`], which says nothing about the fleet's size; an
//! entitled caller sees its own organization's snapshot only (a single-user
//! server has one fleet, [`crate::fleet_balance::balance_org`]). **Team
//! scoping is out of scope:** the snapshot is the organization's whole
//! fleet, as an org-level executor listing is; narrowing it to the caller's
//! active team is not specified yet.
//!
//! **Authentication.** Both routes are read data endpoints of the
//! `account-limits` source (SDS-AREQ5, [`crate::data_auth::data_endpoint_sources`]):
//! the snapshot names the fleet's accounts and their verdicts. So a
//! single-user server with no REST credential serves them only to a UI
//! credential or a session token granted that source, as it serves
//! `/api/v1/account-limits`, and never on its unauthenticated path.
//!
//! Not here yet, and deliberately: the stream sends one `balance` event per
//! published snapshot. The spec's rule (an event on every state change, and
//! at most once per sample interval otherwise) and tray-traffic tagging of
//! the stream belong to FBAL-M3.

use std::convert::Infallible;

use ah_rest_api_contract::ProblemDetails;
use ah_rest_api_contract::fleet_balance::{BALANCE_EVENT, BalanceDetail};
use axum::{
    Extension, Json,
    extract::{RawQuery, State},
    http::{HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures::Stream;
use std::time::Duration;
use tokio_stream::StreamExt as _;
use tokio_stream::wrappers::WatchStream;

use crate::fleet_balance::balance_org;
use crate::handlers::executors::fleet_entitlement;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use ah_local_db::TeamContext;

/// The problem type of a balance that is not computed on this server.
const NOT_COMPUTED_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-balance/not-computed";

/// The problem type of a caller who may not see the organization's fleet.
pub const FORBIDDEN_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-balance/forbidden";

/// The problem type of a `detail` value that is not `accounts`/`executors`.
const INVALID_DETAIL_TYPE: &str =
    "https://docs.agent-harbor.com/errors/fleet-balance/invalid-detail";

/// The interval of the stream's keep-alive comment, as on the tray feed
/// (`handlers::metrics::tokens_stream`).
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Reads `?detail=accounts,executors` from the raw query string.
///
/// Parsed by hand rather than with axum's `Query` extractor: that extractor
/// rejects a repeated `detail` key or a malformed query with a plain-text
/// `400` of its own, and every refusal of this endpoint must be the
/// `invalid-detail` problem document. `application/x-www-form-urlencoded`
/// decoding (<https://url.spec.whatwg.org/#urlencoded-parsing>) never fails;
/// other keys are ignored, as the extractor ignored them.
fn parse_detail(raw_query: Option<&str>) -> Result<BalanceDetail, String> {
    let mut values = url::form_urlencoded::parse(raw_query.unwrap_or("").as_bytes())
        .filter(|(key, _)| key == "detail")
        .map(|(_, value)| value.into_owned());
    let Some(value) = values.next() else {
        return Ok(BalanceDetail::NONE);
    };
    if values.next().is_some() {
        return Err(
            "detail is given more than once; list both values in one, comma-separated".to_string(),
        );
    }
    BalanceDetail::parse(&value).map_err(|error| error.to_string())
}

/// An RFC 9457 problem document (<https://www.rfc-editor.org/rfc/rfc9457>)
/// served as `application/problem+json`.
fn problem(status: StatusCode, problem_type: &str, detail: String) -> Response {
    let body = ProblemDetails {
        problem_type: problem_type.to_string(),
        title: status.canonical_reason().unwrap_or("Error").to_string(),
        status: Some(status.as_u16()),
        detail,
        errors: Default::default(),
    };
    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

fn not_computed(detail: &str) -> Response {
    problem(
        StatusCode::NOT_IMPLEMENTED,
        NOT_COMPUTED_TYPE,
        detail.to_string(),
    )
}

/// The organization whose snapshot the caller may read, or the refusal of a
/// caller who may not enumerate its executors (module docs, Visibility).
#[allow(clippy::result_large_err)]
fn visible_org(
    state: &AppState,
    team_ctx: &TeamContext,
    principal: &AuthenticatedTenantPrincipal,
) -> Result<String, Response> {
    let mode = state.config.deployment_mode;
    if let ah_rest_api_contract::FleetEntitlement::NotEntitled {
        missing_entitlement,
        role,
    } = fleet_entitlement(mode, principal.role.as_deref())
    {
        let who = match role {
            Some(role) => format!("the role '{role}'"),
            None => "this credential, which carries no organization membership,".to_string(),
        };
        return Err(problem(
            StatusCode::FORBIDDEN,
            FORBIDDEN_TYPE,
            format!(
                "not entitled to see this organization's fleet balance: {who} grants no \
                 '{missing_entitlement}'. This says nothing about the fleet."
            ),
        ));
    }
    Ok(balance_org(mode, team_ctx.org_id().as_str()))
}

/// `GET /api/v1/fleet/balance`: the caller's organization's current
/// snapshot, with the breakdown arrays `detail` asks for and no others.
pub async fn get_balance(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    // The query is judged before the source, so a malformed request is told
    // so on every server, computed balance or not.
    let detail = match parse_detail(raw_query.as_deref()) {
        Ok(detail) => detail,
        Err(error) => return problem(StatusCode::BAD_REQUEST, INVALID_DETAIL_TYPE, error),
    };
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    let Some(snapshot) = source.current(&org_id) else {
        return not_computed("the fleet balance has not been computed yet");
    };
    Json(snapshot.as_ref().clone().with_detail(detail)).into_response()
}

/// `GET /api/v1/fleet/events`: a `balance` event with the caller's
/// organization's current snapshot on connect (when there is one), then one
/// per published snapshot of that organization.
///
/// A reader slower than the publisher sees the newest snapshot, not every
/// intermediate one (the source is a `watch` channel). The breakdown arrays
/// are always stripped: the balance event never carries them.
pub async fn fleet_events(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
) -> Response {
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    let stream = balance_events(source.subscribe(&org_id));
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive"))
        .into_response()
}

fn balance_events(
    receiver: tokio::sync::watch::Receiver<crate::fleet_balance::LatestSnapshot>,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    // `WatchStream::new` yields the current value first, then each change.
    WatchStream::new(receiver).filter_map(|latest| {
        let snapshot = latest?;
        let data = snapshot.as_ref().clone().with_detail(BalanceDetail::NONE);
        match Event::default().event(BALANCE_EVENT).json_data(&data) {
            Ok(event) => Some(Ok(event)),
            Err(error) => {
                // Unreachable for a well-formed snapshot; skip the frame
                // rather than end the stream.
                tracing::error!(%error, "fleet balance snapshot did not serialize");
                None
            }
        }
    })
}
