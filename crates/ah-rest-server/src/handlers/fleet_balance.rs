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
//! **The rate of `balance` events** (Balance-Model.md, Interfaces): an event
//! on every state change, and at most once per sample interval otherwise.
//! Each stream sends the current snapshot on connect; after that a published
//! snapshot that is a state change ([`is_state_change`]) against the last
//! one this stream sent goes out at once, and any other goes out once it is
//! a sample interval (`sample_interval_seconds`) newer than the last one
//! sent, by the snapshots' own `at` ([`is_next_sample`]), or once that
//! interval has passed since this stream's last event. The first keeps the
//! aggregator's phase: a client that connects mid-interval gets each
//! periodic sample when it is published, not up to an interval later, so
//! the popup's age indicator (Fleet-Popup.md, Data feed) fires only when the
//! samples really stop. Two events that are not state changes are never
//! less than 95% of an interval apart, the connect event aside (verifier
//! round 2, R2-1). A snapshot held back is not lost: the newest one held
//! back is sent (the trailing edge) once the interval and the jitter
//! allowance have passed since the stream's last event, so an on-time
//! periodic sample replaces it rather than following it, and a client
//! converges on the current snapshot within about one interval
//! ([`BalanceThrottle`]). The aggregator may publish far more often than
//! that: after every relevant change, debounced
//! ([`crate::fleet_balance::DEFAULT_CHANGE_DEBOUNCE`]).

use std::collections::HashSet;
use std::convert::Infallible;
use std::sync::Arc;

use ah_rest_api_contract::ProblemDetails;
use ah_rest_api_contract::fleet_balance::{
    BALANCE_EVENT, BalanceDetail, BalanceState, FleetBalanceSnapshot,
};
use ah_rest_api_contract::fleet_remedies::{OfferedRemedy, REMEDY_EVENT};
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
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_stream::StreamExt as _;

use crate::fleet_balance::{LatestSnapshot, balance_org};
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
pub(crate) fn problem(status: StatusCode, problem_type: &str, detail: String) -> Response {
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
/// The remedies routes (`handlers::fleet_remedies`) share it: a remedy
/// names the fleet's pools and actions.
#[allow(clippy::result_large_err)]
pub(crate) fn visible_org(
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

/// The problem type of a malformed history query.
const INVALID_HISTORY_QUERY_TYPE: &str =
    "https://docs.agent-harbor.com/errors/fleet-balance/invalid-history-query";

/// `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=`: the caller's
/// organization's balance history (Balance-Model.md, Balance history;
/// [`crate::fleet_balance::history::read_history`]), with the snapshot's
/// visibility and `501` on a server that does not compute the balance.
pub async fn get_balance_history(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    use crate::fleet_balance::history::{HistoryError, read_history};
    let query = match ah_rest_api_contract::fleet_balance_history::HistoryQuery::parse(
        raw_query.as_deref(),
        chrono::Utc::now(),
    ) {
        Ok(query) => query,
        Err(error) => {
            return problem(
                StatusCode::BAD_REQUEST,
                INVALID_HISTORY_QUERY_TYPE,
                error.to_string(),
            );
        }
    };
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    // A scripted source has no settings; its history, if any, was sampled
    // at the default interval.
    let interval = source
        .settings()
        .map(|settings| settings.config.sample_interval)
        .unwrap_or_else(|| ah_fleet_balance::BalanceConfig::default().sample_interval);
    match read_history(&state.db, &org_id, &query, interval).await {
        Ok(history) => Json(history).into_response(),
        Err(error @ HistoryError::TooManySteps(_)) => problem(
            StatusCode::BAD_REQUEST,
            INVALID_HISTORY_QUERY_TYPE,
            error.to_string(),
        ),
        Err(error) => {
            tracing::error!(%error, "fleet balance history");
            problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "https://docs.agent-harbor.com/errors/fleet-balance/history-unavailable",
                "the balance history could not be read".to_string(),
            )
        }
    }
}

/// `GET /api/v1/fleet/events`: a `balance` event with the caller's
/// organization's current snapshot on connect (when there is one), then the
/// published snapshots of that organization at the rate the module docs
/// give, and a `remedy` event for every stored change of one of its
/// remedies (Remedies.md § REST; FBAL-M4), carrying the record after it. A
/// stream tagged as the tray's receives the popup's projection of the record
/// instead, with no options, prices or evidence (the choice of 2026-12-10 in
/// Remedies.md § REST): the tray never shows prices.
///
/// A reader slower than the publisher sees the newest snapshot, not every
/// intermediate one (the source is a `watch` channel). The breakdown arrays
/// are always stripped: the balance event never carries them.
pub async fn fleet_events(
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(source) = state.fleet_balance.as_ref() else {
        return not_computed("the fleet balance is not computed on this server");
    };
    let org_id = match visible_org(&state, &team_ctx, &principal) {
        Ok(org_id) => org_id,
        Err(refusal) => return refusal,
    };
    // Subscribed before the balance stream starts, so a remedy change stored
    // from now on is not missed.
    let projection = crate::request_activity::is_tray_tagged(&headers);
    let remedies = remedy_events(
        state.fleet_remedy_events.subscribe(),
        org_id.clone(),
        projection,
    );
    let stream = balance_events(source.subscribe(&org_id)).merge(remedies);
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive"))
        .into_response()
}

/// The `remedy` events of `org_id` from `receiver`: the whole record, or
/// with `projection` the popup's projection of it. A subscriber that fell
/// behind skips what it missed (the records stay readable); the stream ends
/// when the server drops the sender.
fn remedy_events(
    receiver: tokio::sync::broadcast::Receiver<crate::fleet_remedies::RemedyChange>,
    org_id: String,
    projection: bool,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    use tokio::sync::broadcast::error::RecvError;
    futures::stream::unfold(receiver, move |mut receiver| {
        let org_id = org_id.clone();
        async move {
            loop {
                match receiver.recv().await {
                    Ok(change) if change.org_id == org_id => {
                        let event = Event::default().event(REMEDY_EVENT);
                        let event = if projection {
                            event.json_data(OfferedRemedy::from(&change.remedy))
                        } else {
                            event.json_data(&change.remedy)
                        };
                        match event {
                            Ok(event) => return Some((Ok(event), receiver)),
                            Err(error) => {
                                tracing::error!(%error, "a remedy did not serialize");
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "a fleet event stream missed remedy changes");
                    }
                    Err(RecvError::Closed) => return None,
                }
            }
        }
    })
}

fn balance_events(
    receiver: watch::Receiver<LatestSnapshot>,
) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    futures::stream::unfold(BalanceThrottle::new(receiver), |mut throttle| async move {
        let snapshot = throttle.next().await?;
        Some((snapshot, throttle))
    })
    .filter_map(|snapshot| {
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

/// Whether `next` is a **state change** from `prev`, which the `balance`
/// event sends at once instead of at most once per sample interval
/// (Balance-Model.md, Interfaces).
///
/// The definition, decided by agent-upgrades on 2026-12-07 (the spec
/// records it as a design choice the operator may overrule): the set of
/// `(pool, state)` pairs differs, so a pool appearing or disappearing is a
/// change, and so is any pool's state. Changes in `deficit_sessions`, in the
/// supplies or in anything else of the snapshot alone are not. The order of
/// the pools does not matter. This function is the whole definition: the
/// throttle ([`BalanceThrottle`]) asks nothing else, so changing the rule is
/// a change here only.
pub(crate) fn is_state_change(prev: &FleetBalanceSnapshot, next: &FleetBalanceSnapshot) -> bool {
    fn pairs(snapshot: &FleetBalanceSnapshot) -> HashSet<(&str, BalanceState)> {
        snapshot.pools.iter().map(|pool| (pool.pool.as_str(), pool.state)).collect()
    }
    pairs(prev) != pairs(next)
}

/// The sample interval a snapshot declares, the shortest gap between two
/// `balance` events of one stream that are not state changes.
fn sample_interval(snapshot: &FleetBalanceSnapshot) -> Duration {
    Duration::from_secs(u64::from(snapshot.sample_interval_seconds))
}

/// How early, as a share of the sample interval, a periodic sample may be by
/// its own `at` and still count as the next sample ([`is_next_sample`]).
///
/// The aggregator's interval timer fires on a fixed schedule, but each
/// snapshot's `at` is read when its gathering starts, after the timer's
/// wake-up and after any other organization sampled before it, so two
/// consecutive periodic samples can be slightly less than one interval
/// apart by their `at`. A twentieth of the interval absorbs that
/// (milliseconds to seconds, against 15 s of a 5-minute default), at the
/// cost that two events of one stream that are not state changes may be as
/// little as 95% of an interval apart, and never less
/// ([`BalanceThrottle::offer`]). The trailing edge waits the same allowance
/// past the interval ([`BalanceThrottle::held_until`]).
const SAMPLE_JITTER_DIVISOR: u32 = 20;

/// The jitter allowance of `interval` ([`SAMPLE_JITTER_DIVISOR`]).
fn jitter_allowance(interval: Duration) -> Duration {
    interval / SAMPLE_JITTER_DIVISOR
}

/// Whether `next` is the sample after `last` by the snapshots' own clock:
/// computed at least one sample interval later, less the jitter allowance
/// ([`SAMPLE_JITTER_DIVISOR`]). Verifier finding F1, 2026-12-09: measured
/// only from a stream's last send, the interval put a client that connected
/// mid-interval out of phase with the aggregator, up to two intervals
/// behind.
fn is_next_sample(last: &FleetBalanceSnapshot, next: &FleetBalanceSnapshot) -> bool {
    let interval = sample_interval(next);
    let min_gap = interval - jitter_allowance(interval);
    // A snapshot computed before the last one sent is never the next sample.
    (next.at - last.at).to_std().is_ok_and(|gap| gap >= min_gap)
}

/// What woke a [`BalanceThrottle`] waiting for its next event.
enum Wake {
    /// A snapshot was published.
    Published,
    /// The publisher is gone; no snapshot will follow.
    PublisherGone,
    /// The interval that held a snapshot back has ended.
    IntervalEnded,
}

/// One stream's `balance` events: the published snapshots of one
/// organization, throttled to the rate of the module docs.
///
/// Every decision is made against the last snapshot this stream *sent*,
/// which is what its client shows, not against the last one published.
struct BalanceThrottle {
    receiver: watch::Receiver<LatestSnapshot>,
    /// Whether the current value, sent on connect, is still to be read.
    connecting: bool,
    /// The last snapshot sent, and when.
    last_sent: Option<(Arc<FleetBalanceSnapshot>, Instant)>,
    /// When this stream last sent an event other than the connect event:
    /// the spacing of events that are not state changes is measured from
    /// it. `None` while only the connect event was sent, so the first
    /// periodic sample after a mid-interval connect is not held (F1).
    spaced_from: Option<Instant>,
    /// The newest published snapshot held back by the interval, sent when
    /// the interval ends unless a newer one replaces it first.
    held: Option<Arc<FleetBalanceSnapshot>>,
    /// The publisher is gone: no snapshot will follow the held one.
    closed: bool,
}

impl BalanceThrottle {
    fn new(receiver: watch::Receiver<LatestSnapshot>) -> Self {
        Self {
            receiver,
            connecting: true,
            last_sent: None,
            spaced_from: None,
            held: None,
            closed: false,
        }
    }

    /// Records `snapshot` as sent now, and returns it. `connect` marks the
    /// event sent on connect, which starts no spacing (`spaced_from`).
    fn send(
        &mut self,
        snapshot: Arc<FleetBalanceSnapshot>,
        connect: bool,
    ) -> Arc<FleetBalanceSnapshot> {
        let now = Instant::now();
        self.held = None;
        self.last_sent = Some((Arc::clone(&snapshot), now));
        if !connect {
            self.spaced_from = Some(now);
        }
        snapshot
    }

    /// When the held snapshot may be sent; `None` with nothing held: one
    /// interval and the jitter allowance after this stream's last event.
    /// The allowance lets an on-time periodic sample, which
    /// [`is_next_sample`] admits up to that much early or late, replace the
    /// held snapshot rather than follow it within milliseconds (R2-1).
    fn held_until(&self) -> Option<Instant> {
        let held = self.held.as_ref()?;
        // A snapshot is held only after one was sent (`offer`).
        let (_, sent_at) = self.last_sent.as_ref()?;
        let interval = sample_interval(held);
        Some(*sent_at + interval + jitter_allowance(interval))
    }

    /// Sends `snapshot` now if the rule allows it, or holds it back (module
    /// docs). A state change always goes out. Any other snapshot goes out
    /// when it is the next sample by its own clock ([`is_next_sample`]) or
    /// an interval has passed since this stream's last event, and in either
    /// case only once 95% of an interval has passed since its last event
    /// other than the connect event: the floor that keeps two events that
    /// are not state changes from coming closer, whatever the samples' `at`
    /// says (R2-1).
    fn offer(&mut self, snapshot: Arc<FleetBalanceSnapshot>) -> Option<Arc<FleetBalanceSnapshot>> {
        let due = match &self.last_sent {
            None => true,
            Some((last, sent_at)) => {
                let interval = sample_interval(&snapshot);
                let spaced = self
                    .spaced_from
                    .is_none_or(|from| from.elapsed() >= interval - jitter_allowance(interval));
                is_state_change(last, &snapshot)
                    || (spaced
                        && (is_next_sample(last, &snapshot) || sent_at.elapsed() >= interval))
            }
        };
        if due {
            Some(self.send(snapshot, false))
        } else {
            self.held = Some(snapshot);
            None
        }
    }

    /// The next snapshot to send; `None` ends the stream, once the
    /// publisher is gone and nothing is held.
    async fn next(&mut self) -> Option<Arc<FleetBalanceSnapshot>> {
        if std::mem::take(&mut self.connecting) {
            // The current value, marked seen so `changed` waits for the next.
            let current = self.receiver.borrow_and_update().clone();
            if let Some(snapshot) = current {
                return Some(self.send(snapshot, true));
            }
        }
        loop {
            let held_until = self.held_until();
            if self.closed {
                let until = held_until?;
                tokio::time::sleep_until(until).await;
                let held = self.held.take()?;
                return Some(self.send(held, false));
            }
            let interval_ends = async {
                match held_until {
                    Some(until) => tokio::time::sleep_until(until).await,
                    None => std::future::pending().await,
                }
            };
            // Resolved to a plain value first: the arms' futures borrow
            // `self` until the `select!` ends.
            let wake = tokio::select! {
                changed = self.receiver.changed() => match changed {
                    Ok(()) => Wake::Published,
                    Err(_) => Wake::PublisherGone,
                },
                () = interval_ends => Wake::IntervalEnded,
            };
            match wake {
                Wake::Published => {
                    let latest = self.receiver.borrow_and_update().clone();
                    if let Some(sent) = latest.and_then(|snapshot| self.offer(snapshot)) {
                        return Some(sent);
                    }
                }
                Wake::PublisherGone => self.closed = true,
                Wake::IntervalEnded => {
                    if let Some(held) = self.held.take() {
                        return Some(self.send(held, false));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! The rate rule of the `balance` event on its own: [`is_state_change`]
    //! and [`BalanceThrottle`] over a real `watch` channel, the channel the
    //! source hands each stream. The throttle runs on a paused tokio clock,
    //! which makes its interval exact; nothing here does I/O, so the clock
    //! advances only when every task waits on it. The HTTP stream is tested
    //! in `tests/fleet_balance_skeleton.rs` and, with the aggregator, in
    //! `tests/fleet_balance_live.rs`.

    use super::*;
    use ah_rest_api_contract::fleet_balance::PoolBalance;

    /// The interval the throttle tests give their snapshots.
    const INTERVAL: Duration = Duration::from_secs(10);

    /// A shared snapshot fixture (`fixtures/fleet-balance/snapshots/`).
    fn fixture(name: &str) -> FleetBalanceSnapshot {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/fleet-balance/snapshots")
            .join(name);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
    }

    /// `fixture`, declaring [`INTERVAL`], computed `seconds` after the
    /// fixture's own `at`, so republished snapshots differ.
    fn at(name: &str, seconds: i64) -> Arc<FleetBalanceSnapshot> {
        let mut snapshot = fixture(name);
        snapshot.sample_interval_seconds = u32::try_from(INTERVAL.as_secs()).expect("fits");
        snapshot.at += chrono::Duration::seconds(seconds);
        Arc::new(snapshot)
    }

    fn pool_mut<'a>(snapshot: &'a mut FleetBalanceSnapshot, id: &str) -> &'a mut PoolBalance {
        snapshot
            .pools
            .iter_mut()
            .find(|pool| pool.pool == id)
            .unwrap_or_else(|| panic!("the fixture has the pool {id}"))
    }

    #[test]
    fn a_state_change_is_a_change_of_the_pool_states() {
        let base = fixture("backlog-binding.json");
        assert!(base.pools.len() >= 2, "the fixture has several pools");
        assert!(!is_state_change(&base, &base.clone()), "the same snapshot");

        // Not changes: a later sample with other numbers, a deficit, the
        // order of the pools.
        let mut later = base.clone();
        later.at += chrono::Duration::seconds(30);
        later.horizon_hours += 1.0;
        for pool in &mut later.pools {
            pool.compute += 3.0;
            pool.throughput += 1.0;
            pool.deficit_sessions = pool.deficit_sessions.map(|d| d + 2.0);
        }
        assert!(!is_state_change(&base, &later), "numbers alone");
        let mut reordered = base.clone();
        reordered.pools.reverse();
        assert!(
            !is_state_change(&base, &reordered),
            "the order of the pools"
        );

        // Changes: one pool's state, a pool appearing, a pool disappearing.
        let first = base.pools[0].pool.clone();
        let mut restated = base.clone();
        let pool = pool_mut(&mut restated, &first);
        pool.state = if pool.state == BalanceState::Balanced {
            BalanceState::Compute
        } else {
            BalanceState::Balanced
        };
        assert!(is_state_change(&base, &restated), "a pool's state");
        let mut grown = base.clone();
        let mut added = base.pools[0].clone();
        added.pool = "~added00".to_string();
        grown.pools.push(added);
        assert!(is_state_change(&base, &grown), "a pool appears");
        assert!(is_state_change(&grown, &base), "a pool disappears");
        let mut renamed = base.clone();
        pool_mut(&mut renamed, &first).pool = "~renamed".to_string();
        assert!(
            is_state_change(&base, &renamed),
            "one pool replaces another"
        );
    }

    /// Reads the throttle's next snapshot if it comes within `within`.
    async fn next_within(
        throttle: &mut BalanceThrottle,
        within: Duration,
    ) -> Option<Arc<FleetBalanceSnapshot>> {
        tokio::time::timeout(within, throttle.next()).await.ok().flatten()
    }

    #[tokio::test(start_paused = true)]
    async fn the_current_snapshot_is_sent_on_connect_and_nothing_until_a_publish() {
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at("balanced.json", 0)));
        let mut throttle = BalanceThrottle::new(rx);
        let first = next_within(&mut throttle, Duration::ZERO).await;
        assert_eq!(first.map(|s| s.at), Some(at("balanced.json", 0).at));
        assert!(next_within(&mut throttle, INTERVAL * 3).await.is_none());
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_before_the_first_snapshot() {
        let (tx, rx) = watch::channel::<LatestSnapshot>(None);
        let mut throttle = BalanceThrottle::new(rx);
        assert!(next_within(&mut throttle, INTERVAL).await.is_none());
        tx.send_replace(Some(at("balanced.json", 0)));
        let sent = next_within(&mut throttle, Duration::ZERO).await;
        assert!(sent.is_some(), "the first snapshot goes out at once");
    }

    /// Unchanged state republished many times within one interval: one
    /// event at the interval's end, and it carries the newest snapshot.
    #[tokio::test(start_paused = true)]
    async fn an_unchanged_state_is_sent_once_per_interval_and_the_newest_wins() {
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at("compute-binding.json", 0)));
        let mut throttle = BalanceThrottle::new(rx);
        let start = Instant::now();
        assert!(next_within(&mut throttle, Duration::ZERO).await.is_some());

        for n in 1..=9 {
            tx.send_replace(Some(at("compute-binding.json", n)));
            // Each republish, one second apart, is held back.
            assert!(
                next_within(&mut throttle, Duration::from_secs(1)).await.is_none(),
                "republish {n} was sent within the interval"
            );
        }
        let trailing = next_within(&mut throttle, INTERVAL).await.expect("the trailing event");
        assert_eq!(
            start.elapsed(),
            INTERVAL + INTERVAL / 20,
            "sent when the interval and the jitter allowance end"
        );
        assert_eq!(trailing.at, at("compute-binding.json", 9).at, "the newest");
        assert!(
            next_within(&mut throttle, INTERVAL * 3).await.is_none(),
            "nothing is sent twice"
        );

        // Past the interval, an unchanged publish goes out at once.
        tx.send_replace(Some(at("compute-binding.json", 50)));
        let sent = next_within(&mut throttle, Duration::ZERO).await;
        assert_eq!(sent.map(|s| s.at), Some(at("compute-binding.json", 50).at));
    }

    /// A state change goes out at once, even right after another event, and
    /// drops the snapshot it supersedes.
    #[tokio::test(start_paused = true)]
    async fn a_state_change_is_sent_at_once() {
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at("compute-binding.json", 0)));
        let mut throttle = BalanceThrottle::new(rx);
        assert!(next_within(&mut throttle, Duration::ZERO).await.is_some());

        tx.send_replace(Some(at("compute-binding.json", 1)));
        assert!(next_within(&mut throttle, Duration::from_secs(1)).await.is_none());
        tx.send_replace(Some(at("backlog-binding.json", 2)));
        let changed = next_within(&mut throttle, Duration::ZERO).await.expect("sent at once");
        assert_eq!(changed.at, at("backlog-binding.json", 2).at);
        tx.send_replace(Some(at("compute-binding.json", 3)));
        let back = next_within(&mut throttle, Duration::ZERO).await.expect("sent at once");
        assert_eq!(back.at, at("compute-binding.json", 3).at);
        assert!(
            next_within(&mut throttle, INTERVAL * 3).await.is_none(),
            "the held republish was superseded, not sent later"
        );
    }

    /// A client that connects mid-interval keeps the aggregator's phase
    /// (verifier finding F1, 2026-12-09; Fleet-Popup.md, Data feed: the
    /// header shows the snapshot's age once it is older than one interval).
    /// The publisher samples every [`INTERVAL`] on its own clock; the client
    /// connects half an interval after a sample. Each later periodic sample
    /// reaches it as soon as it is published, though less than an interval
    /// has passed since this stream's last event, and so does one a little
    /// early by the sample's own clock (gathering jitter). A republish
    /// between two samples is still held back.
    #[tokio::test(start_paused = true)]
    async fn a_client_connecting_mid_interval_gets_every_periodic_sample_at_once() {
        let half = INTERVAL / 2;
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at("compute-binding.json", 0)));
        tokio::time::advance(half).await;
        let mut throttle = BalanceThrottle::new(rx);
        let first = next_within(&mut throttle, Duration::ZERO).await;
        assert_eq!(first.map(|s| s.at), Some(at("compute-binding.json", 0).at));

        // The next periodic sample, half an interval after the connect.
        tokio::time::advance(half).await;
        tx.send_replace(Some(at("compute-binding.json", 10)));
        let sent = next_within(&mut throttle, Duration::ZERO).await;
        assert_eq!(
            sent.map(|s| s.at),
            Some(at("compute-binding.json", 10).at),
            "the periodic sample is sent when it is published, not held"
        );

        // A change-driven republish two seconds later is held back...
        tokio::time::advance(Duration::from_secs(2)).await;
        tx.send_replace(Some(at("compute-binding.json", 12)));
        assert!(
            next_within(&mut throttle, Duration::ZERO).await.is_none(),
            "a republish within the interval is held"
        );
        // ...and the next periodic sample, sampled a quarter second early by
        // its own clock (within the jitter allowance) and published then,
        // replaces it and goes out at once.
        tokio::time::advance(Duration::from_millis(7_750)).await;
        let mut early = (*at("compute-binding.json", 20)).clone();
        early.at -= chrono::Duration::milliseconds(250);
        let early = Arc::new(early);
        tx.send_replace(Some(Arc::clone(&early)));
        let sent = next_within(&mut throttle, Duration::ZERO).await;
        assert_eq!(
            sent.map(|s| s.at),
            Some(early.at),
            "a periodic sample a little early by its own clock is sent at once"
        );
        assert!(
            next_within(&mut throttle, INTERVAL * 3).await.is_none(),
            "the held republish was superseded, not sent later"
        );
    }

    /// `fixture`, declaring [`INTERVAL`], computed `millis` milliseconds
    /// after the fixture's own `at`.
    fn at_ms(name: &str, millis: i64) -> Arc<FleetBalanceSnapshot> {
        let mut snapshot = (*at(name, 0)).clone();
        snapshot.at += chrono::Duration::milliseconds(millis);
        Arc::new(snapshot)
    }

    /// Two events that are not state changes are never less than 95% of an
    /// interval apart (verifier round 2, R2-1, 2026-12-09). The probe: a
    /// republish held early in an interval must not go out at the trailing
    /// edge just before the next periodic sample, which would then follow it
    /// by milliseconds. An on-time sample (100 ms late) replaces the held
    /// snapshot instead; a sample later than the jitter allowance (700 ms)
    /// waits until the spacing allows, and the next on-time sample replaces
    /// it.
    #[tokio::test(start_paused = true)]
    async fn events_that_are_not_state_changes_are_never_closer_than_the_allowance() {
        const NAME: &str = "compute-binding.json";
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at_ms(NAME, 0)));
        let mut throttle = BalanceThrottle::new(rx);
        let start = Instant::now();
        assert!(
            next_within(&mut throttle, Duration::ZERO).await.is_some(),
            "on connect"
        );
        let min_gap = INTERVAL - INTERVAL / 20;
        let mut last_sent_at = None::<Instant>;
        let mut sent = |when: Instant, what: &str| {
            if let Some(previous) = last_sent_at.replace(when) {
                assert!(
                    when - previous >= min_gap,
                    "{what} went out {:?} after the previous event",
                    when - previous
                );
            }
        };

        // The periodic sample at +10 s.
        tokio::time::advance(INTERVAL).await;
        tx.send_replace(Some(at_ms(NAME, 10_000)));
        let event = next_within(&mut throttle, Duration::ZERO).await.expect("+10 s sample");
        assert_eq!(event.at, at_ms(NAME, 10_000).at);
        sent(Instant::now(), "the +10 s sample");

        // A republish 250 ms later is held.
        tokio::time::advance(Duration::from_millis(250)).await;
        tx.send_replace(Some(at_ms(NAME, 10_250)));
        assert!(next_within(&mut throttle, Duration::ZERO).await.is_none());

        // Nothing goes out before the next sample, 100 ms late at +20.1 s...
        assert!(
            next_within(&mut throttle, Duration::from_millis(9_850)).await.is_none(),
            "the held republish went out just before the next periodic sample"
        );
        tx.send_replace(Some(at_ms(NAME, 20_100)));
        let event = next_within(&mut throttle, Duration::ZERO).await.expect("+20.1 s sample");
        assert_eq!(
            event.at,
            at_ms(NAME, 20_100).at,
            "the sample replaced the held one"
        );
        sent(Instant::now(), "the +20.1 s sample");

        // A republish at +20.3 s is held and goes out at the trailing edge.
        tokio::time::advance(Duration::from_millis(200)).await;
        tx.send_replace(Some(at_ms(NAME, 20_300)));
        assert!(next_within(&mut throttle, Duration::ZERO).await.is_none());
        let event = next_within(&mut throttle, INTERVAL * 2).await.expect("the trailing edge");
        assert_eq!(event.at, at_ms(NAME, 20_300).at);
        sent(Instant::now(), "the trailing edge");

        // The next sample, published late at +30.7 s, is not sent right after
        // the trailing edge...
        let late_at = start + Duration::from_millis(30_700);
        if Instant::now() < late_at {
            tokio::time::advance(late_at - Instant::now()).await;
        }
        tx.send_replace(Some(at_ms(NAME, 30_700)));
        let event = next_within(&mut throttle, Duration::ZERO).await;
        if event.is_some() {
            sent(Instant::now(), "the late +30.7 s sample");
        }
        // ...and the on-time sample at +40.2 s goes out when published.
        let on_time = start + Duration::from_millis(40_200);
        assert!(
            next_within(&mut throttle, on_time - Instant::now()).await.is_none(),
            "nothing goes out before the +40.2 s sample"
        );
        tx.send_replace(Some(at_ms(NAME, 40_200)));
        let event = next_within(&mut throttle, Duration::ZERO).await.expect("+40.2 s sample");
        assert_eq!(event.at, at_ms(NAME, 40_200).at);
        sent(Instant::now(), "the +40.2 s sample");
    }

    /// A snapshot held back when the publisher goes away is still sent when
    /// its interval ends, and then the stream ends.
    #[tokio::test(start_paused = true)]
    async fn a_held_snapshot_outlives_the_publisher() {
        let (tx, rx) = watch::channel::<LatestSnapshot>(Some(at("compute-binding.json", 0)));
        let mut throttle = BalanceThrottle::new(rx);
        let start = Instant::now();
        assert!(next_within(&mut throttle, Duration::ZERO).await.is_some());
        tx.send_replace(Some(at("compute-binding.json", 1)));
        drop(tx);
        let held = throttle.next().await.expect("the held snapshot");
        assert_eq!(held.at, at("compute-binding.json", 1).at);
        assert_eq!(start.elapsed(), INTERVAL + INTERVAL / 20);
        assert!(throttle.next().await.is_none(), "then the stream ends");
    }
}
