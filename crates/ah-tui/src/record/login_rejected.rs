// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A provider login refusal the proxy passed on to the agent (NI-AREQ3,
//! `specs/Session-Activity-States.md` § An expired login), as the recorders
//! record it and apply it to the session's activity. Split out of the
//! recorder, which reaches it through `super`.

use ah_rest_api_contract::SessionEvent;

/// The observation a recorder writes for a provider login refusal the proxy
/// passed on (NI-AREQ3, `specs/Session-Activity-States.md` § An expired
/// login): evidence in the recording, and the recorder's own cue to apply
/// `Signal::LoginRejected` ([`login_rejected_at`]).
pub(crate) const LOGIN_REJECTED_EVENT: &str = "proxy.login.rejected";

/// The session event of a [`ExpectedEventRequest::LoginRejected`] notice:
/// a `session.activity` observation [`LOGIN_REJECTED_EVENT`] whose payload
/// names when (`at_ms`, the proxy's clock), the provider host and the
/// request.
///
/// [`ExpectedEventRequest::LoginRejected`]: ah_core::expected_events_client::ExpectedEventRequest::LoginRejected
pub(super) fn session_event_from_login_rejected(
    data: &ah_core::expected_events_client::LoginRejectedData,
) -> SessionEvent {
    let at_ms = data.received_at_ns / 1_000_000;
    let payload = serde_json::json!({
        "at_ms": at_ms,
        "provider_host": String::from_utf8_lossy(&data.provider_host),
        "request_id": String::from_utf8_lossy(&data.upstream_request_id),
    });
    SessionEvent::session_activity_observation(LOGIN_REJECTED_EVENT, payload.to_string(), at_ms)
}

/// When `event` is a login refusal ([`session_event_from_login_rejected`]),
/// the time it was passed on.
pub(super) fn login_rejected_at(event: &SessionEvent) -> Option<u64> {
    let SessionEvent::SessionActivityObservation(observation) = event else {
        return None;
    };
    if observation.name != LOGIN_REJECTED_EVENT.as_bytes() {
        return None;
    }
    serde_json::from_slice::<serde_json::Value>(&observation.payload)
        .ok()?
        .get("at_ms")?
        .as_u64()
}

/// Every provider login refusal `event` carries, as the times they were
/// passed on (epoch ms): the local proxy's notice
/// ([`session_event_from_login_rejected`]), or the records of a remote
/// proxy's request batch that the proxy marked `login_rejected`
/// (`specs/LLM-Traffic-Sources.md` § "Proxy capture records"). Empty for any
/// other event.
pub(super) fn login_rejections_of(event: &SessionEvent) -> Vec<u64> {
    use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
    if let Some(at_ms) = login_rejected_at(event) {
        return vec![at_ms];
    }
    let Some(TrafficSourceEvent::ProxyRequests(batch)) = TrafficSourceEvent::from_event(event)
    else {
        return Vec::new();
    };
    batch
        .records
        .iter()
        .filter(|record| record.login_rejected)
        .filter_map(|record| chrono::DateTime::parse_from_rfc3339(&record.at).ok())
        .filter_map(|at| u64::try_from(at.timestamp_millis()).ok())
        .collect()
}
