// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The voice endpoint routes (`specs/REST-Service/API.md` "Voice endpoints";
//! `specs/Voice-Apps.md` § "Pairing and signed requests"; milestone VA-I1).
//!
//! Two of them carry no user session and are exempt from tenant resolution
//! ([`is_endpoint_request`]): an unpaired endpoint's `POST .../pairings`,
//! limited per source address, and an endpoint's `GET .../pairings/{id}`,
//! signed with the key it named. Every other route is the user's, on a
//! trusted device. Voice endpoints are a home hub's devices: a multi-tenant
//! server answers `404` on every route.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ah_local_db::{PinOutcome, TenantContext, VoiceEndpointRow, VoiceEndpointStore};
use ah_vault_crypto::sign::ProvenanceVerifier;
use ah_voice_endpoint::request::{
    HEADER_ENDPOINT, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, RequestRefusal,
    SignedHeaders,
};
use ah_voice_endpoint::wire::{
    ConfirmPairing, PairingStarted, PairingState, PairingStatus, StartPairing,
};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, OriginalUri, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::DeploymentMode;
use crate::state::AppState;
use crate::voice_endpoints::{
    PairingRefusal, PairingRequest, SignedRequest, checked_name, write_endpoint_entry,
};

/// Every endpoint id starts with this; a pairing id does not.
pub const ENDPOINT_ID_PREFIX: &str = "ep-";

/// The pairing routes, under `/api/v1`.
pub const PAIRINGS_ROUTE: &str = "/voice/endpoints/pairings";
pub const PAIRING_ROUTE: &str = "/voice/endpoints/pairings/:pairing_id";
pub const CONFIRM_ROUTE: &str = "/voice/endpoints/pairings/:pairing_id/confirm";
pub const ENDPOINTS_ROUTE: &str = "/voice/endpoints";
pub const ENDPOINT_ROUTE: &str = "/voice/endpoints/:endpoint_id";

/// Whether a request is one of the endpoint's own, which authenticate
/// themselves and bypass tenant resolution: `POST .../pairings` and
/// `GET .../pairings/{id}`. Method-aware: listing the pairings, confirming
/// and cancelling one are the user's routes.
pub fn is_endpoint_request(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix(ah_voice_endpoint::wire::PAIRINGS_PATH) else {
        return false;
    };
    match rest {
        "" => method == Method::POST,
        _ => {
            method == Method::GET
                && rest.strip_prefix('/').is_some_and(|id| !id.is_empty() && !id.contains('/'))
        }
    }
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn not_served() -> Response {
    error(StatusCode::NOT_FOUND, "voice endpoints are not served here")
}

fn hosted(state: &AppState) -> bool {
    state.config.deployment_mode == DeploymentMode::MultiTenant
}

fn refusal(r: PairingRefusal) -> Response {
    let status = match r {
        PairingRefusal::Invalid(_) | PairingRefusal::WrongCode { .. } => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        PairingRefusal::TooManyWaiting | PairingRefusal::HubFull => StatusCode::TOO_MANY_REQUESTS,
        PairingRefusal::Unknown => StatusCode::NOT_FOUND,
        PairingRefusal::Gone => StatusCode::GONE,
        PairingRefusal::AlreadyDecided => StatusCode::CONFLICT,
    };
    let body = match r {
        PairingRefusal::WrongCode { cancelled } => {
            json!({ "error": "wrong code", "cancelled": cancelled })
        }
        other => json!({ "error": other.to_string() }),
    };
    (status, Json(body)).into_response()
}

fn unauthorized(r: RequestRefusal) -> Response {
    error(StatusCode::UNAUTHORIZED, r.to_string())
}

fn db_error(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "voice endpoint registry");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the endpoint registry is unavailable",
    )
}

/// The four signature headers, if all are present.
fn signed_headers(headers: &HeaderMap) -> Option<SignedHeaders> {
    let get = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    Some(SignedHeaders {
        endpoint: get(HEADER_ENDPOINT)?,
        timestamp: get(HEADER_TIMESTAMP)?,
        nonce: get(HEADER_NONCE)?,
        signature: get(HEADER_SIGNATURE)?,
    })
}

fn path_and_query(uri: &Uri) -> &str {
    uri.path_and_query().map(|pq| pq.as_str()).unwrap_or_else(|| uri.path())
}

fn endpoint_json(row: &VoiceEndpointRow) -> Value {
    json!({
        "endpointId": row.endpoint_id,
        "deviceName": row.device_name,
        "room": row.room,
        "surface": serde_json::from_str::<Value>(&row.surface).unwrap_or(Value::Null),
        "pairedAt": row.paired_at,
        "lastSeenAt": row.last_seen_at,
    })
}

/// `POST /api/v1/voice/endpoints/pairings`: an unpaired endpoint starts
/// pairing (step 2).
pub async fn start_pairing(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let body: StartPairing = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid body: {e}"),
            );
        }
    };
    let request = match PairingRequest::parse(&body) {
        Ok(r) => r,
        Err(r) => return refusal(r),
    };
    match VoiceEndpointStore::for_database(&state.db)
        .by_key(&ah_voice_endpoint::b64(&request.public_key))
        .await
    {
        Ok(Some(_)) => return error(StatusCode::CONFLICT, "this key is already paired"),
        Ok(None) => {}
        Err(e) => return db_error(e),
    }
    // Without a peer address (an in-process router), every request counts
    // against one unspecified address.
    let source = peer
        .map(|ConnectInfo(addr)| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    match state.voice_endpoints.start(request, source, Utc::now()) {
        Ok((pairing, hub_nonce)) => (
            StatusCode::CREATED,
            Json(PairingStarted {
                pairing_id: pairing.id,
                hub_nonce: ah_voice_endpoint::b64(&hub_nonce),
                expires_at: pairing.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
        )
            .into_response(),
        Err(r) => refusal(r),
    }
}

/// `GET /api/v1/voice/endpoints/pairings/{pairingId}`: the endpoint asks
/// about its pairing, signed with the key it named (step 5). A pairing whose
/// endpoint was unpaired since is refused like an unknown key.
pub async fn pairing_status(
    State(state): State<AppState>,
    Path(pairing_id): Path<String>,
    method: Method,
    // The path as the endpoint sent and signed it: inside the `/api/v1` nest,
    // `Uri` has the prefix stripped, `OriginalUri` does not.
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let Some(signed) = signed_headers(&headers) else {
        return unauthorized(RequestRefusal::Malformed);
    };
    let now = Utc::now();
    // A paired endpoint signs as its endpoint id and is checked against the
    // registry, so it is answered after the hub forgot the pairing (a
    // restart, or `DECIDED_KEPT` later), and refused at once when unpaired.
    if signed.endpoint.starts_with(ENDPOINT_ID_PREFIX) {
        let store = VoiceEndpointStore::for_database(&state.db);
        let row = match store.by_id(&signed.endpoint).await {
            Ok(Some(row)) => row,
            Ok(None) => return unauthorized(RequestRefusal::Unpaired),
            Err(e) => return db_error(e),
        };
        let Some(key) = ah_voice_endpoint::b64_fixed::<32>(&row.public_key)
            .and_then(|k| ProvenanceVerifier::from_bytes(k).ok())
        else {
            return unauthorized(RequestRefusal::Unpaired);
        };
        let endpoint_id = row.endpoint_id.clone();
        if let Err(r) = state.voice_endpoints.verify_signed(
            &key,
            &endpoint_id,
            &SignedRequest {
                headers: &signed,
                method: method.as_str(),
                path_and_query: path_and_query(&uri),
                body: b"",
            },
            now,
        ) {
            return unauthorized(r);
        }
        if let Err(e) = store.touch(&endpoint_id).await {
            return db_error(e);
        }
        return Json(PairingStatus {
            state: PairingState::Paired,
            endpoint_id: Some(endpoint_id),
        })
        .into_response();
    }
    let Some(pairing) = state.voice_endpoints.get(&pairing_id) else {
        return unauthorized(RequestRefusal::Unpaired);
    };
    let Ok(key) = ProvenanceVerifier::from_bytes(pairing.public_key) else {
        return unauthorized(RequestRefusal::Unpaired);
    };
    if let Err(r) = state.voice_endpoints.verify_signed(
        &key,
        &pairing_id,
        &SignedRequest {
            headers: &signed,
            method: method.as_str(),
            path_and_query: path_and_query(&uri),
            body: b"",
        },
        now,
    ) {
        return unauthorized(r);
    }
    let state_now = pairing.state_at(now);
    if state_now == PairingState::Paired {
        match VoiceEndpointStore::for_database(&state.db)
            .by_key(&pairing.public_key_b64())
            .await
        {
            Ok(Some(row)) => {
                if let Err(e) =
                    VoiceEndpointStore::for_database(&state.db).touch(&row.endpoint_id).await
                {
                    return db_error(e);
                }
            }
            Ok(None) => return unauthorized(RequestRefusal::Unpaired),
            Err(e) => return db_error(e),
        }
    }
    Json(PairingStatus {
        state: state_now,
        endpoint_id: pairing.endpoint_id.filter(|_| state_now == PairingState::Paired),
    })
    .into_response()
}

/// `GET /api/v1/voice/endpoints/pairings`: the hub's waiting pairings, for a
/// user on a trusted device. The code is never returned.
pub async fn list_pairings(State(state): State<AppState>) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let pairings: Vec<Value> = state
        .voice_endpoints
        .waiting(Utc::now())
        .into_iter()
        .map(|p| {
            json!({
                "pairingId": p.id,
                "deviceName": p.device_name,
                "surface": p.surface,
                "expiresAt": p.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            })
        })
        .collect();
    Json(json!({ "pairings": pairings })).into_response()
}

/// `POST /api/v1/voice/endpoints/pairings/{pairingId}/confirm`: the user's
/// typed code and the room (step 4). A match pins the key in the caller's
/// organization and writes the endpoint's entry in `voice-endpoints.toml`.
pub async fn confirm_pairing(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(pairing_id): Path<String>,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let body: ConfirmPairing = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid body: {e}"),
            );
        }
    };
    let room = match checked_name("room", &body.room) {
        Ok(r) => r,
        Err(r) => return refusal(r),
    };
    let now = Utc::now();
    let pairing = match state.voice_endpoints.check_code(&pairing_id, &body.code, now) {
        Ok(p) => p,
        Err(r) => return refusal(r),
    };
    let row = VoiceEndpointRow {
        endpoint_id: format!("{ENDPOINT_ID_PREFIX}{}", uuid::Uuid::new_v4().simple()),
        org_id: tenant.org_id().to_string(),
        device_name: pairing.device_name.clone(),
        public_key: pairing.public_key_b64(),
        surface: serde_json::to_string(&pairing.surface).unwrap_or_else(|_| "{}".into()),
        room: room.clone(),
        paired_at: String::new(),
        last_seen_at: None,
    };
    let store = VoiceEndpointStore::for_database(&state.db);
    match store.pin(&row).await {
        Ok(PinOutcome::Pinned) => {}
        Ok(PinOutcome::KeyAlreadyPaired) => {
            // Paired meanwhile through another pairing of the same key.
            let _ = state.voice_endpoints.cancel(&pairing_id, now);
            return error(StatusCode::CONFLICT, "this key is already paired");
        }
        Err(e) => return db_error(e),
    }
    state.voice_endpoints.mark_paired(&pairing_id, &row.endpoint_id, now);
    if let Some(path) = state.voice_endpoints.config_path() {
        if let Err(e) = write_endpoint_entry(&path, &row.device_name, &room) {
            // The pairing stands: the key is pinned. The entry can be written
            // by hand; say so in the log.
            tracing::warn!(error = %e, path = %path.display(), "could not write the endpoint's entry");
        }
    }
    match store.by_id(&row.endpoint_id).await {
        Ok(Some(saved)) => (
            StatusCode::CREATED,
            Json(json!({ "endpoint": endpoint_json(&saved) })),
        )
            .into_response(),
        Ok(None) => error(StatusCode::CONFLICT, "the endpoint was unpaired at once"),
        Err(e) => db_error(e),
    }
}

/// `DELETE /api/v1/voice/endpoints/pairings/{pairingId}`: cancel a waiting
/// pairing.
pub async fn cancel_pairing(
    State(state): State<AppState>,
    Path(pairing_id): Path<String>,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    match state.voice_endpoints.cancel(&pairing_id, Utc::now()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(r) => refusal(r),
    }
}

/// `GET /api/v1/voice/endpoints`: the registry.
pub async fn list_endpoints(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    match VoiceEndpointStore::for_database(&state.db).list(tenant.org_id().as_str()).await {
        Ok(rows) => {
            Json(json!({ "endpoints": rows.iter().map(endpoint_json).collect::<Vec<_>>() }))
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndpointPatch {
    room: String,
}

/// `PATCH /api/v1/voice/endpoints/{endpointId}`: change the room.
pub async fn update_endpoint(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(endpoint_id): Path<String>,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let patch: EndpointPatch = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid body: {e}"),
            );
        }
    };
    let room = match checked_name("room", &patch.room) {
        Ok(r) => r,
        Err(r) => return refusal(r),
    };
    let store = VoiceEndpointStore::for_database(&state.db);
    match store.set_room(tenant.org_id().as_str(), &endpoint_id, &room).await {
        Ok(true) => {}
        Ok(false) => return error(StatusCode::NOT_FOUND, "no such endpoint"),
        Err(e) => return db_error(e),
    }
    match store.by_id(&endpoint_id).await {
        Ok(Some(row)) => {
            if let Some(path) = state.voice_endpoints.config_path() {
                if let Err(e) = write_endpoint_entry(&path, &row.device_name, &room) {
                    tracing::warn!(error = %e, path = %path.display(), "could not write the endpoint's room");
                }
            }
            Json(json!({ "endpoint": endpoint_json(&row) })).into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "no such endpoint"),
        Err(e) => db_error(e),
    }
}

/// `DELETE /api/v1/voice/endpoints/{endpointId}`: unpair. The pinned key is
/// deleted at once, so the endpoint's next request is refused; its entry in
/// `voice-endpoints.toml` stays.
pub async fn unpair_endpoint(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(endpoint_id): Path<String>,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    match VoiceEndpointStore::for_database(&state.db)
        .unpair(tenant.org_id().as_str(), &endpoint_id)
        .await
    {
        Ok(Some(_)) => {
            state.voice_endpoints.forget(&endpoint_id);
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => error(StatusCode::NOT_FOUND, "no such endpoint"),
        Err(e) => db_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_endpoints_own_requests_are_exempt() {
        let p = "/api/v1/voice/endpoints/pairings";
        assert!(is_endpoint_request(&Method::POST, p));
        assert!(!is_endpoint_request(&Method::GET, p));
        assert!(is_endpoint_request(&Method::GET, &format!("{p}/pair-1")));
        assert!(!is_endpoint_request(
            &Method::DELETE,
            &format!("{p}/pair-1")
        ));
        assert!(!is_endpoint_request(
            &Method::POST,
            &format!("{p}/pair-1/confirm")
        ));
        assert!(!is_endpoint_request(
            &Method::GET,
            &format!("{p}/pair-1/confirm")
        ));
        assert!(!is_endpoint_request(&Method::GET, &format!("{p}/")));
        assert!(!is_endpoint_request(
            &Method::GET,
            "/api/v1/voice/endpoints"
        ));
        assert!(!is_endpoint_request(
            &Method::POST,
            "/api/v1/voice/endpoints/pairingsx"
        ));
    }
}
