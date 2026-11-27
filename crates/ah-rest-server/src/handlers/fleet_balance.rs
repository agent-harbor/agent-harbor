// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/fleet/balance` and the `balance` events of
//! `GET /api/v1/fleet/events` (`specs/Fleet-Balance/Balance-Model.md`,
//! Interfaces and Snapshot additions; contract in
//! [`ah_rest_api_contract::fleet_balance`]).
//!
//! **Skeleton, status proposed.** Both endpoints serve whatever snapshot the
//! [`FleetBalanceSource`](crate::fleet_balance::FleetBalanceSource) in
//! [`AppState::fleet_balance`] holds; nothing computes one yet (FBAL-M1/M2).
//! Without a source, or before its first snapshot, `GET /fleet/balance`
//! answers `501` with a problem document whose type names the balance as not
//! computed: the WebUI (`fleet-pulse/live-services.ts`) and the tray treat
//! `404`/`501` as their designed gap, not as a fault.
//!
//! Not here yet, and deliberately: the stream sends one `balance` event per
//! published snapshot. The spec's rule (an event on every state change, and
//! at most once per sample interval otherwise) and tray-traffic tagging of
//! the stream belong to FBAL-M3.

use std::convert::Infallible;

use ah_rest_api_contract::ProblemDetails;
use ah_rest_api_contract::fleet_balance::{BALANCE_EVENT, BalanceDetail};
use axum::{
    Json,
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

use crate::state::AppState;

/// The problem type of a balance that is not computed on this server.
const NOT_COMPUTED_TYPE: &str = "https://docs.agent-harbor.com/errors/fleet-balance/not-computed";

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

/// `GET /api/v1/fleet/balance`: the current snapshot, with the breakdown
/// arrays `detail` asks for and no others.
pub async fn get_balance(State(state): State<AppState>, RawQuery(raw_query): RawQuery) -> Response {
    // The query is judged before the source, so a malformed request is told
    // so on every server, computed balance or not.
    let detail = match parse_detail(raw_query.as_deref()) {
        Ok(detail) => detail,
        Err(error) => return problem(StatusCode::BAD_REQUEST, INVALID_DETAIL_TYPE, error),
    };
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let Some(snapshot) = source.current() else {
        return not_computed("the fleet balance has not been computed yet");
    };
    Json(snapshot.as_ref().clone().with_detail(detail)).into_response()
}

/// `GET /api/v1/fleet/events`: a `balance` event with the current snapshot on
/// connect (when there is one), then one per published snapshot.
///
/// A reader slower than the publisher sees the newest snapshot, not every
/// intermediate one (the source is a `watch` channel). The breakdown arrays
/// are always stripped: the balance event never carries them.
pub async fn fleet_events(State(state): State<AppState>) -> Response {
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let stream = balance_events(source.subscribe());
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
