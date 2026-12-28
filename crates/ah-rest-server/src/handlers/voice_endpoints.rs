// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The voice endpoint routes (`specs/REST-Service/API.md` "Voice endpoints";
//! `specs/Voice-Apps.md` § "Pairing and signed requests"; milestone VA-I1).
//!
//! Two of them carry no user session and are exempt from tenant resolution
//! ([`is_endpoint_request`]): an unpaired endpoint's `POST .../pairings`,
//! limited per source address, and an endpoint's `GET .../pairings/{id}`,
//! signed with the key it named. Every other route is the user's, on a
//! trusted device. Voice endpoints are a home hub's devices: a server that is
//! not clearly configured for a single user answers `404` on every route.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use ah_local_db::{PinOutcome, TenantContext, VoiceEndpointRow, VoiceEndpointStore};
use ah_vault_crypto::sign::ProvenanceVerifier;
use ah_voice_endpoint::config::{EndpointEntry, Listening};
use ah_voice_endpoint::heartbeat::{Heartbeat, HeartbeatAck};
use ah_voice_endpoint::request::{
    HEADER_ENDPOINT, HEADER_NONCE, HEADER_SIGNATURE, HEADER_TIMESTAMP, RequestRefusal,
    SignedHeaders,
};
use ah_voice_endpoint::segment::{ChunkError, ChunkPlace, decode_pcm};
use ah_voice_endpoint::wire::{
    AlreadyPaired, ConfirmPairing, PairingStarted, PairingState, PairingStatus, StartPairing,
};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, OriginalUri, Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::DeploymentMode;
use crate::state::AppState;
use crate::voice_endpoints::{
    PairingRefusal, PairingRequest, SignedRequest, checked_name, read_endpoint_entry,
    write_endpoint_entry,
};

/// Every endpoint id starts with this; a pairing id does not.
pub const ENDPOINT_ID_PREFIX: &str = "ep-";

/// The pairing routes, under `/api/v1`.
pub const PAIRINGS_ROUTE: &str = "/voice/endpoints/pairings";
pub const PAIRING_ROUTE: &str = "/voice/endpoints/pairings/:pairing_id";
pub const CONFIRM_ROUTE: &str = "/voice/endpoints/pairings/:pairing_id/confirm";
pub const ENDPOINTS_ROUTE: &str = "/voice/endpoints";
pub const ENDPOINT_ROUTE: &str = "/voice/endpoints/:endpoint_id";
/// The paired endpoint's own routes (Voice-Apps.md § Health, § "Endpoints
/// too slow for a spotter", § Endpoint configuration).
pub const HEARTBEAT_ROUTE: &str = "/voice/endpoints/:endpoint_id/heartbeat";
pub const SEGMENTS_ROUTE: &str = "/voice/endpoints/:endpoint_id/segments";
pub const CONFIG_ROUTE: &str = "/voice/endpoints/:endpoint_id/config";

/// The full path prefix of an endpoint's own routes.
const ENDPOINTS_PREFIX: &str = "/api/v1/voice/endpoints/";

/// Whether a request is one of the endpoint's own, which authenticate
/// themselves and bypass tenant resolution: `POST .../pairings`,
/// `GET .../pairings/{id}`, and a paired endpoint's `POST .../{id}/heartbeat`,
/// `POST .../{id}/segments` and `GET .../{id}/config`. Method-aware: listing
/// the pairings, confirming and cancelling one are the user's routes.
pub fn is_endpoint_request(method: &Method, path: &str) -> bool {
    if let Some((id, leaf)) =
        path.strip_prefix(ENDPOINTS_PREFIX).and_then(|rest| rest.split_once('/'))
    {
        if id.len() > ENDPOINT_ID_PREFIX.len()
            && id.starts_with(ENDPOINT_ID_PREFIX)
            && !id.contains('/')
        {
            match leaf {
                "heartbeat" | "segments" => return method == Method::POST,
                "config" => return method == Method::GET,
                _ => {}
            }
        }
    }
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
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "voice endpoints are not served here: this server is not configured as a \
                      single-user hub (server.deployment_mode)",
            "code": "voice_endpoints_not_served",
        })),
    )
        .into_response()
}

/// Whether this server may have more than one user, as far as its
/// configuration tells. A configuration that leaves it open counts as yes.
fn hosted(state: &AppState) -> bool {
    state.config.deployment_mode != DeploymentMode::SingleUser
        || !state.config.deployment_mode_is_certain()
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
        PairingRefusal::Replayed => return unauthorized(RequestRefusal::Replayed),
    };
    let body = match r {
        PairingRefusal::WrongCode { cancelled } => {
            json!({ "error": "wrong code", "cancelled": cancelled })
        }
        other => json!({ "error": other.to_string() }),
    };
    (status, Json(body)).into_response()
}

/// A refused signed request: the reason as a code, and in words.
fn unauthorized(r: RequestRefusal) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": r.to_string(), "code": r.code() })),
    )
        .into_response()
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

/// The signature headers, as far as they can be checked without the signer's
/// key.
fn checked_headers(
    headers: &HeaderMap,
    now: DateTime<Utc>,
) -> Result<SignedHeaders, RequestRefusal> {
    let signed = signed_headers(headers).ok_or(RequestRefusal::Malformed)?;
    signed.check(now)?;
    Ok(signed)
}

/// The signature headers of a request that must be signed as `id`, the id in
/// its path. Refused here is refused before the hub looks anything up, so the
/// answer says nothing about what it holds.
fn headers_signed_as(
    headers: &HeaderMap,
    id: &str,
    now: DateTime<Utc>,
) -> Result<SignedHeaders, RequestRefusal> {
    let signed = checked_headers(headers, now)?;
    if signed.endpoint != id {
        return Err(RequestRefusal::BadSignature);
    }
    Ok(signed)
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

/// `POST /api/v1/voice/endpoints/pairings`: an endpoint starts pairing (step
/// 2), signed as the key it sends. A key that is already paired is answered
/// with its endpoint id, after its signature was checked: whoever only knows
/// the key learns nothing about it.
pub async fn start_pairing(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let now = Utc::now();
    let signed = match checked_headers(&headers, now) {
        Ok(s) => s,
        Err(r) => return unauthorized(r),
    };
    let start: StartPairing = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid body: {e}"),
            );
        }
    };
    let request = match PairingRequest::parse(&start) {
        Ok(r) => r,
        Err(r) => return refusal(r),
    };
    let public_key = ah_voice_endpoint::b64(&request.public_key);
    if signed.endpoint != public_key {
        return unauthorized(RequestRefusal::BadSignature);
    }
    let Ok(key) = ProvenanceVerifier::from_bytes(request.public_key) else {
        return unauthorized(RequestRefusal::BadSignature);
    };
    let at = match ah_voice_endpoint::request::verify(
        &key,
        &signed,
        method.as_str(),
        path_and_query(&uri),
        &body,
        now,
    ) {
        Ok(at) => at,
        Err(r) => return unauthorized(r),
    };
    let store = VoiceEndpointStore::for_database(&state.db);
    match store.by_key(&public_key).await {
        Ok(Some(row)) => {
            if let Err(r) =
                state.voice_endpoints.start_paired(&request.public_key, &signed.nonce, at, now)
            {
                return unauthorized(r);
            }
            if let Err(e) = store.touch(&row.endpoint_id).await {
                return db_error(e);
            }
            return Json(AlreadyPaired {
                endpoint_id: row.endpoint_id,
            })
            .into_response();
        }
        Ok(None) => {}
        Err(e) => return db_error(e),
    }
    // Behind the hub's own proxy every request has the proxy's address as its
    // peer, and all devices would share one limit; there the client is the one
    // that proxy names (WebUI-PRD.md WSIGN-AREQ5). Without a peer address (an
    // in-process router), every request counts against one unspecified address.
    let source = crate::webui_session::request_origin(
        peer.map(|ConnectInfo(addr)| addr.ip()),
        &headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    )
    .client
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    match state.voice_endpoints.start(request, &signed.nonce, source, now) {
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
/// about its pairing, signed as the pairing with the key it named (step 5),
/// before and after it is confirmed. A pairing whose endpoint was unpaired
/// since is refused like an unknown one.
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
    let now = Utc::now();
    let signed = match headers_signed_as(&headers, &pairing_id, now) {
        Ok(s) => s,
        Err(r) => return unauthorized(r),
    };
    let Some(pairing) = state.voice_endpoints.get(&pairing_id) else {
        return unauthorized(RequestRefusal::Unpaired);
    };
    let Ok(key) = ProvenanceVerifier::from_bytes(pairing.public_key) else {
        return db_error("a pairing's key cannot be read");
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

/// `GET /api/v1/voice/endpoints`: the registry, with each endpoint's latest
/// heartbeat, its notes and the size of its VAD-forward ring.
pub async fn list_endpoints(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    match VoiceEndpointStore::for_database(&state.db).list(tenant.org_id().as_str()).await {
        Ok(rows) => {
            let endpoints: Vec<Value> = rows
                .iter()
                .map(|row| {
                    let mut v = endpoint_json(row);
                    if let (Some(o), Value::Object(live)) = (
                        v.as_object_mut(),
                        state.voice_endpoints.live_json(&row.endpoint_id),
                    ) {
                        o.extend(live);
                    }
                    v
                })
                .collect();
            Json(json!({ "endpoints": endpoints })).into_response()
        }
        Err(e) => db_error(e),
    }
}

/// Verify a paired endpoint's own request: signed as the path's endpoint id,
/// under the key pinned for it. Returns its registry row.
async fn paired_endpoint(
    state: &AppState,
    endpoint_id: &str,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<VoiceEndpointRow, Response> {
    let now = Utc::now();
    let signed = headers_signed_as(headers, endpoint_id, now).map_err(unauthorized)?;
    let store = VoiceEndpointStore::for_database(&state.db);
    let row = match store.by_id(endpoint_id).await {
        Ok(Some(row)) => row,
        Ok(None) => return Err(unauthorized(RequestRefusal::Unpaired)),
        Err(e) => return Err(db_error(e)),
    };
    let Some(key) = ah_voice_endpoint::b64_fixed::<32>(&row.public_key)
        .and_then(|k| ProvenanceVerifier::from_bytes(k).ok())
    else {
        // The hub's fault, not the endpoint's: it must not pair again.
        return Err(db_error("an endpoint's pinned key cannot be read"));
    };
    state
        .voice_endpoints
        .verify_signed(
            &key,
            endpoint_id,
            &SignedRequest {
                headers: &signed,
                method: method.as_str(),
                path_and_query: path_and_query(uri),
                body,
            },
            now,
        )
        .map_err(unauthorized)?;
    store.touch(endpoint_id).await.map_err(db_error)?;
    Ok(row)
}

/// The code of the `422` an endpoint gets when the hub cannot read
/// `voice-endpoints.toml`. The reason, which quotes the file and names its
/// path, goes to the hub's log only.
pub const CONFIG_UNREADABLE: &str = "config_unreadable";

/// The endpoint's entry, or the `422` saying that the file is refused.
#[allow(clippy::result_large_err)] // The refusal is the response itself, as in `recording.rs`.
fn endpoint_entry(state: &AppState, device_name: &str) -> Result<EndpointEntry, Response> {
    entry_at(state.voice_endpoints.config_path(), device_name)
}

/// [`endpoint_entry`] from the file at `path`.
#[allow(clippy::result_large_err)] // As `endpoint_entry`.
fn entry_at(
    path: Option<std::path::PathBuf>,
    device_name: &str,
) -> Result<EndpointEntry, Response> {
    let Some(path) = path else {
        return Ok(EndpointEntry::default());
    };
    read_endpoint_entry(&path, device_name).map_err(|e| {
        tracing::warn!(error = %e, path = %path.display(), "voice-endpoints.toml is refused");
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "error": "the hub cannot read its voice endpoint configuration",
                "code": CONFIG_UNREADABLE,
            })),
        )
            .into_response()
    })
}

/// `POST /api/v1/voice/endpoints/{endpointId}/heartbeat`: the endpoint's 30 s
/// beat (Voice-Apps.md § Health, "The heartbeat request").
pub async fn endpoint_heartbeat(
    State(state): State<AppState>,
    Path(endpoint_id): Path<String>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let row = match paired_endpoint(&state, &endpoint_id, &method, &uri, &headers, &body).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    let beat: Heartbeat = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("invalid heartbeat: {e}"),
            );
        }
    };
    if let Err(e) = beat.check() {
        return error(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("invalid heartbeat: {e}"),
        );
    }
    if !state.voice_endpoints.record_heartbeat(&row.endpoint_id, beat, Utc::now()) {
        // Unpaired while the beat was on its way.
        return unauthorized(RequestRefusal::Unpaired);
    }
    // A file the hub cannot parse gets a version no entry has, so the
    // endpoint asks for its entry and gets the `422`.
    let config_version = match endpoint_entry(&state, &row.device_name) {
        Ok(entry) => state.voice_endpoints.answer(&row.device_name, entry).config_version,
        Err(_) => "unreadable".to_string(),
    };
    Json(HeartbeatAck { config_version }).into_response()
}

/// `POST /api/v1/voice/endpoints/{endpointId}/segments?segment=&chunk=&start=&final=`:
/// one chunk of a VAD-forward speech segment, into the endpoint's ring only
/// (Voice-Apps.md § "Endpoints too slow for a spotter").
pub async fn endpoint_segment(
    State(state): State<AppState>,
    Path(endpoint_id): Path<String>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let row = match paired_endpoint(&state, &endpoint_id, &method, &uri, &headers, &body).await {
        Ok(row) => row,
        Err(r) => return r,
    };
    let place = match ChunkPlace::parse_query(uri.query().unwrap_or("")) {
        Ok(p) => p,
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()),
    };
    let samples = match decode_pcm(&body) {
        Ok(s) => s,
        Err(e @ ChunkError::TooLong) => return error(StatusCode::PAYLOAD_TOO_LARGE, e.to_string()),
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()),
    };
    let answer = match endpoint_entry(&state, &row.device_name) {
        Ok(entry) if entry.listening() == Listening::VadForward => {
            state.voice_endpoints.answer(&row.device_name, entry)
        }
        Ok(_) => {
            state.voice_endpoints.clear_ring(&row.endpoint_id);
            return error(
                StatusCode::CONFLICT,
                "this endpoint's entry is not listening = \"vad-forward\"",
            );
        }
        Err(r) => return r,
    };
    match state.voice_endpoints.push_chunk(
        &row.endpoint_id,
        &place,
        samples,
        &answer.triggers,
        Utc::now(),
    ) {
        Ok(true) => StatusCode::ACCEPTED.into_response(),
        // Unpaired while the chunk was on its way: nothing is kept.
        Ok(false) => unauthorized(RequestRefusal::Unpaired),
        Err(e) => error(StatusCode::CONFLICT, e.to_string()),
    }
}

/// `GET /api/v1/voice/endpoints/{endpointId}/config`: the endpoint's own entry
/// in `voice-endpoints.toml` (Voice-Apps.md § Endpoint configuration, "How an
/// endpoint reads its entry").
pub async fn endpoint_config(
    State(state): State<AppState>,
    Path(endpoint_id): Path<String>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
) -> Response {
    if hosted(&state) {
        return not_served();
    }
    let row = match paired_endpoint(&state, &endpoint_id, &method, &uri, &headers, b"").await {
        Ok(row) => row,
        Err(r) => return r,
    };
    match endpoint_entry(&state, &row.device_name) {
        Ok(entry) => Json(state.voice_endpoints.answer(&row.device_name, entry)).into_response(),
        Err(r) => r,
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

    #[test]
    fn a_paired_endpoints_own_routes_are_exempt_and_nothing_else() {
        let e = "/api/v1/voice/endpoints/ep-1a2b";
        assert!(is_endpoint_request(
            &Method::POST,
            &format!("{e}/heartbeat")
        ));
        assert!(is_endpoint_request(&Method::POST, &format!("{e}/segments")));
        assert!(is_endpoint_request(&Method::GET, &format!("{e}/config")));
        // Wrong methods, other leaves, the user's routes, and ids that are
        // not endpoint ids stay authenticated.
        assert!(!is_endpoint_request(
            &Method::GET,
            &format!("{e}/heartbeat")
        ));
        assert!(!is_endpoint_request(&Method::GET, &format!("{e}/segments")));
        assert!(!is_endpoint_request(&Method::POST, &format!("{e}/config")));
        assert!(!is_endpoint_request(
            &Method::POST,
            &format!("{e}/heartbeat/x")
        ));
        assert!(!is_endpoint_request(&Method::POST, &format!("{e}/rooms")));
        assert!(!is_endpoint_request(&Method::PATCH, e));
        assert!(!is_endpoint_request(&Method::DELETE, e));
        assert!(!is_endpoint_request(
            &Method::POST,
            "/api/v1/voice/endpoints/ep-/heartbeat"
        ));
        assert!(!is_endpoint_request(
            &Method::POST,
            "/api/v1/voice/endpoints/pairings/heartbeat"
        ));
        assert!(!is_endpoint_request(
            &Method::GET,
            "/api/v1/voice/endpoints/x-1/config"
        ));
    }

    #[tokio::test]
    async fn an_unreadable_entry_file_is_a_plain_code_and_its_reason_stays_on_the_hub() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("voice-endpoints.toml");
        std::fs::write(&path, "[endpoints.board]\nlistening = \"secret-word\"\n").unwrap();
        let Err(response) = entry_at(Some(path.clone()), "board") else {
            panic!("the file is refused");
        };
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["code"], CONFIG_UNREADABLE);
        let text = String::from_utf8_lossy(&bytes);
        for leak in ["secret-word", "voice-endpoints.toml", "listening"] {
            assert!(!text.contains(leak), "the answer names {leak}: {text}");
        }
        assert!(!text.contains(&*dir.path().to_string_lossy()), "{text}");
        // Negative control: a file it can read gives the entry.
        std::fs::write(&path, "[endpoints.board]\nlistening = \"vad-forward\"\n").unwrap();
        let entry = entry_at(Some(path), "board").unwrap();
        assert_eq!(entry.listening(), Listening::VadForward);
    }
}
