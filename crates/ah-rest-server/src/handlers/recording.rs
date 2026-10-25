// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dev-VM-Sessions M3 — AHR upstream-streaming endpoints.
//!
//! `POST /api/v1/sessions/{id}/recording/append` accepts a batch of
//! length-prefixed AHR record frames produced by a daemon-side uploader
//! and persists them verbatim to the per-session `events.ahr` via the
//! existing [`AhrEventWriterRegistry`].
//!
//! `POST /api/v1/sessions/{id}/recording/finalize` marks the recording
//! complete in the `recordings_index` SQLite table (the row replaces
//! the legacy `events.finalized` sidecar marker file).
//!
//! Both endpoints share the same gate:
//!   1. The `sessions` row must exist (404 in both `SingleUser` and
//!      `MultiTenant` modes — see [`require_recording_session`]).
//!   2. The `recordings_index` row carries the server-side
//!      high-water-mark used for idempotent diff-recovery on retransmits.
//!
//! Diff-recovery semantics (per Auto-Daemonization.md "AHR streaming
//! upstream"): the server tracks `acknowledged_seq` per session; on
//! `append` we drop any incoming record whose `event_idx <=
//! acknowledged_seq` before persisting it, then bump the high-water-mark
//! to the max `event_idx` actually written.  Re-posting an overlapping
//! batch is therefore a no-op (200 OK + unchanged `acknowledged_seq`).

use crate::ServerResult;
use crate::ahr_events::events_ahr_path;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::recording_upload_auth::{RecordingUploadAuthorization, authorize_recording_upload};
use crate::state::AppState;
use ah_local_db::{RecordingsIndexStore, TenantContext};
use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendResponse, RecordingFinalizeRequest, RecordingFinalizeResponse, SessionEvent,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use serde_json::json;
use std::path::PathBuf;
use tracing::{debug, warn};

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const JSON_CONTENT_TYPE: &str = "application/json";
const HEADER_LAST_EVENT_SEQ: &str = "x-ah-last-event-seq";
const HEADER_FRAME_COUNT: &str = "x-ah-frame-count";

/// Enforce that the session exists before touching the recording
/// state. The check runs in **both** `SingleUser` and `MultiTenant`
/// deployment modes — per the Dev-VM-Sessions M3 spec, the recording
/// endpoints must 404 on an unknown session id regardless of auth
/// mode. Tenant scoping is applied on top in `MultiTenant`.
async fn require_recording_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    let exists = match state.config.deployment_mode {
        DeploymentMode::SingleUser => state
            .session_store
            .get_session(session_id)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to look up session: {e}")))?
            .is_some(),
        DeploymentMode::MultiTenant => state
            .session_store
            .get_session_for_tenant(session_id, tenant_ctx.org_id().as_ref(), false)
            .await
            .map_err(|e| ServerError::Internal(format!("failed to look up session: {e}")))?
            .is_some(),
    };
    if !exists {
        return Err(ServerError::SessionNotFound(session_id.to_string()));
    }
    Ok(())
}

/// Look up the session's recordings_index row (or create a fresh one
/// at the canonical `events.ahr` path) and return the canonical state.
async fn ensure_recordings_index_row(
    state: &AppState,
    session_id: &str,
) -> ServerResult<(PathBuf, ah_local_db::RecordingsIndexRecord)> {
    let recordings_dir = state.config.recordings_dir.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("recordings_dir not configured on this server".into())
    })?;
    let events_path = events_ahr_path(recordings_dir, session_id);
    let store = RecordingsIndexStore::new(state.db.pool());
    let row = store
        .ensure_row(session_id, &events_path.to_string_lossy())
        .await
        .map_err(|e| ServerError::Internal(format!("recordings_index ensure_row: {e}")))?;
    Ok((events_path, row))
}

/// Append a batch of length-prefixed AHR record frames to the session's
/// `events.ahr` file.
///
/// Implements the server-side HWM diff-recovery contract: incoming
/// records whose `event_idx <= acknowledged_seq` are silently dropped
/// (idempotent re-post); the HWM is bumped to the max `event_idx`
/// actually written.  Returns 409 if the recording is already
/// finalized.
pub async fn append_recording(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    upload_auth: Option<Extension<RecordingUploadAuthorization>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RecordingAppendResponse>, Response> {
    authorize_recording_upload(
        &state.db,
        &tenant_ctx,
        upload_auth.as_ref().map(|Extension(auth)| auth),
        &session_id,
    )
    .await
    .map_err(IntoResponse::into_response)?;
    require_recording_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;

    let registry = state.ahr_event_writers.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("AHR event writer not configured on this server".into())
            .into_response()
    })?;

    // Parse + validate the wire body first.  We want 400-class errors
    // (bad framing, header mismatches) to take precedence over
    // index-row state — and we don't want to materialize a
    // recordings_index row on garbage input.
    let request = parse_append_request(&headers, &body).map_err(IntoResponse::into_response)?;
    let batch = validate_length_prefixed_frames(
        &request.frames,
        request.expected_frame_count,
        request.expected_last_event_seq,
    )
    .map_err(|e| ServerError::BadRequest(format!("invalid frame buffer: {e}")).into_response())?;

    // Resolve the recordings_index row (creating it on the very first
    // valid append for a session).  The HWM lives in this row.
    let (_events_path, row) = ensure_recordings_index_row(&state, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;

    // Gap 4 — reject post-finalize appends with a structured 409 body
    // carrying the current `acknowledged_seq` so the daemon can stop
    // resending.  We deliberately bypass the generic ProblemDetails
    // shape here because the daemon contract specifies a small JSON
    // object with `error` + `acknowledged_seq`.
    if row.finalized {
        let body = json!({
            "error": "session finalized",
            "acknowledged_seq": row.acknowledged_seq as u64,
        });
        return Err((StatusCode::CONFLICT, Json(body)).into_response());
    }

    // Gap 1 — server-side HWM filter.  Drop any record whose
    // `event_idx <= acknowledged_seq`; persist the survivors; bump the
    // HWM.  Non-AgentEvent records (e.g. PTY data, manifests) carry no
    // event_idx so they always go through — but the daemon should not
    // be re-streaming those, the diff-recovery suffix is the AgentEvent
    // stream.
    let hwm: u64 = row.acknowledged_seq.max(0) as u64;
    let inferred_first_seq =
        inferred_first_frame_seq(request.expected_last_event_seq, batch.frame_count)
            .map_err(IntoResponse::into_response)?;
    let mut written_count: usize = 0;
    let mut max_written_seq: u64 = hwm;
    let frame_count = batch.frame_count;
    for (index, record) in batch.records.into_iter().enumerate() {
        let fallback_seq = if let Record::AgentEvent(ref ev) = record {
            Some(ev.event_idx as u64)
        } else {
            None
        };
        let frame_seq =
            inferred_first_seq.map(|first_seq| first_seq + index as u64).or(fallback_seq);
        if let Some(seq) = frame_seq {
            if seq <= hwm {
                trace_skip(&session_id, seq, hwm);
                continue;
            }
            max_written_seq = max_written_seq.max(seq);
        }
        let decoded_session_event = session_event_from_record(&record);
        registry.write_raw_record(&session_id, record).map_err(|e| {
            warn!(
                session_id = %session_id,
                error = %e,
                "recording append: failed to persist frame"
            );
            ServerError::Internal(format!("persisting AHR frame failed: {e}")).into_response()
        })?;
        if let Some(event) = decoded_session_event {
            if let Err(err) = state.session_store.publish_session_event(&session_id, event).await {
                warn!(
                    session_id = %session_id,
                    error = %err,
                    "recording append: failed to publish uploaded event to live subscribers"
                );
            }
        }
        written_count += 1;
    }

    // Bump the HWM if we made forward progress.  `bump_acknowledged_seq`
    // is idempotent — it skips writes that would lower the watermark.
    if max_written_seq > hwm {
        let store = RecordingsIndexStore::new(state.db.pool());
        store
            .bump_acknowledged_seq(&session_id, max_written_seq as i64)
            .await
            .map_err(|e| {
                ServerError::Internal(format!("recordings_index bump_acknowledged_seq: {e}"))
                    .into_response()
            })?;
    }

    debug!(
        session_id = %session_id,
        acknowledged_seq = max_written_seq,
        written = written_count,
        frame_count,
        previous_hwm = hwm,
        "recording append: persisted batch"
    );

    Ok(Json(RecordingAppendResponse {
        acknowledged_seq: max_written_seq,
    }))
}

#[inline]
fn trace_skip(session_id: &str, frame_seq: u64, hwm: u64) {
    debug!(
        session_id = %session_id,
        frame_seq,
        acknowledged_seq = hwm,
        "recording append: dropping retransmit (frame_seq <= HWM)"
    );
}

fn session_event_from_record(record: &Record) -> Option<SessionEvent> {
    let Record::AgentEvent(agent_event) = record else {
        return None;
    };
    serde_json::from_slice::<SessionEvent>(&agent_event.payload).ok()
}

fn inferred_first_frame_seq(
    expected_last_event_seq: Option<u64>,
    frame_count: usize,
) -> ServerResult<Option<u64>> {
    let Some(last_seq) = expected_last_event_seq else {
        return Ok(None);
    };
    if frame_count == 0 {
        return Ok(Some(last_seq));
    }
    let next_seq = last_seq.checked_add(1).ok_or_else(|| {
        ServerError::BadRequest(format!(
            "{HEADER_LAST_EVENT_SEQ} is too large to infer the first frame sequence"
        ))
    })?;
    let count = frame_count as u64;
    if count > next_seq {
        return Err(ServerError::BadRequest(format!(
            "{HEADER_LAST_EVENT_SEQ} ({last_seq}) is smaller than the decoded frame count ({frame_count})"
        )));
    }
    Ok(Some(next_seq - count))
}

/// Mark the session's recording as finalized by updating the
/// `recordings_index` row.
///
/// The legacy `events.finalized` sidecar marker is **no longer
/// written**; consumers should query the SQLite table (existing
/// sidecars on disk remain readable for backward compatibility).
///
/// Returns 409 if the daemon's reported `final_event_seq` does not
/// match the server-side HWM (`acknowledged_seq`) — meaning records
/// were lost in transit and finalization is premature.
pub async fn finalize_recording(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    upload_auth: Option<Extension<RecordingUploadAuthorization>>,
    Json(body): Json<RecordingFinalizeRequest>,
) -> Result<Json<RecordingFinalizeResponse>, Response> {
    authorize_recording_upload(
        &state.db,
        &tenant_ctx,
        upload_auth.as_ref().map(|Extension(auth)| auth),
        &session_id,
    )
    .await
    .map_err(IntoResponse::into_response)?;
    require_recording_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;

    let (_events_path, row) = ensure_recordings_index_row(&state, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;

    // Already finalized — return the existing finalized_at idempotently
    // when the daemon repeats the request with the same final_event_seq;
    // otherwise reject.
    if row.finalized {
        let existing_final = row.final_event_seq.unwrap_or(0) as u64;
        if existing_final == body.final_event_seq {
            return Ok(Json(RecordingFinalizeResponse {
                finalized_at: row.finalized_at.clone().unwrap_or_default(),
            }));
        }
        let problem = json!({
            "error": "session already finalized",
            "acknowledged_seq": row.acknowledged_seq as u64,
            "existing_final_event_seq": existing_final,
            "received_final_event_seq": body.final_event_seq,
        });
        return Err((StatusCode::CONFLICT, Json(problem)).into_response());
    }

    let hwm = row.acknowledged_seq.max(0) as u64;
    if body.final_event_seq != hwm {
        let problem = json!({
            "error": "final_event_seq does not match server acknowledged_seq",
            "acknowledged_seq": hwm,
            "received_final_event_seq": body.final_event_seq,
        });
        return Err((StatusCode::CONFLICT, Json(problem)).into_response());
    }

    // Flush any buffered events to disk before recording the
    // finalization timestamp; readers that hit the index row should
    // see a fully-flushed file.
    if let Some(registry) = state.ahr_event_writers.as_ref() {
        registry.flush_session(&session_id);
    }

    let now = chrono::Utc::now().to_rfc3339();
    let store = RecordingsIndexStore::new(state.db.pool());
    store
        .mark_finalized(&session_id, body.final_event_seq as i64, &now)
        .await
        .map_err(|e| {
            ServerError::Internal(format!("recordings_index mark_finalized: {e}")).into_response()
        })?;

    Ok(Json(RecordingFinalizeResponse { finalized_at: now }))
}

struct AppendRequest {
    frames: Vec<u8>,
    expected_last_event_seq: Option<u64>,
    expected_frame_count: Option<usize>,
}

pub(crate) struct ValidatedFrameBatch {
    records: Vec<Record>,
    frame_count: usize,
    #[allow(dead_code)] // parsed for completeness; downstream consumer pending
    last_event_seq: Option<u64>,
}

#[derive(serde::Deserialize)]
struct LegacyRecordingAppendRequest {
    frames: serde_json::Value,
    #[allow(dead_code)] // accepted on the wire for legacy clients; ignored
    #[serde(default, alias = "lastEventSeq")]
    last_event_seq: Option<u64>,
}

fn parse_append_request(headers: &HeaderMap, body: &[u8]) -> ServerResult<AppendRequest> {
    let expected_last_event_seq = parse_optional_u64_header(headers, HEADER_LAST_EVENT_SEQ)?;
    let expected_frame_count = parse_optional_usize_header(headers, HEADER_FRAME_COUNT)?;

    if content_type_matches(headers, AHR_FRAMES_CONTENT_TYPE) {
        return Ok(AppendRequest {
            frames: body.to_vec(),
            expected_last_event_seq,
            expected_frame_count,
        });
    }

    if content_type_matches(headers, JSON_CONTENT_TYPE) {
        let legacy: LegacyRecordingAppendRequest = serde_json::from_slice(body)
            .map_err(|e| ServerError::BadRequest(format!("invalid legacy JSON body: {e}")))?;
        let body_last_event_seq = legacy.last_event_seq;
        if let (Some(header_seq), Some(json_seq)) = (expected_last_event_seq, body_last_event_seq) {
            if header_seq != json_seq {
                return Err(ServerError::BadRequest(format!(
                    "{HEADER_LAST_EVENT_SEQ} header ({header_seq}) does not match JSON lastEventSeq ({json_seq})"
                )));
            }
        }
        let frames = parse_legacy_frames(legacy.frames)?;
        return Ok(AppendRequest {
            frames,
            expected_last_event_seq: expected_last_event_seq.or(body_last_event_seq),
            expected_frame_count,
        });
    }

    Err(ServerError::UnsupportedMediaType(format!(
        "unsupported recording append content type: expected {AHR_FRAMES_CONTENT_TYPE} or {JSON_CONTENT_TYPE}"
    )))
}

fn parse_optional_u64_header(headers: &HeaderMap, name: &'static str) -> ServerResult<Option<u64>> {
    let Some(value) = headers.get(name) else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| ServerError::BadRequest(format!("{name} must be an ASCII decimal integer")))?;
    let parsed = raw
        .parse::<u64>()
        .map_err(|_| ServerError::BadRequest(format!("{name} must be a decimal integer")))?;
    Ok(Some(parsed))
}

fn parse_optional_usize_header(
    headers: &HeaderMap,
    name: &'static str,
) -> ServerResult<Option<usize>> {
    let Some(value) = headers.get(name) else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| ServerError::BadRequest(format!("{name} must be an ASCII decimal integer")))?;
    let parsed = raw
        .parse::<usize>()
        .map_err(|_| ServerError::BadRequest(format!("{name} must be a decimal integer")))?;
    Ok(Some(parsed))
}

fn content_type_matches(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|media_type| media_type.trim().eq_ignore_ascii_case(expected))
        .unwrap_or(false)
}

fn parse_legacy_frames(value: serde_json::Value) -> ServerResult<Vec<u8>> {
    match value {
        serde_json::Value::String(encoded) => B64
            .decode(encoded)
            .map_err(|e| ServerError::BadRequest(format!("invalid base64 frames field: {e}"))),
        serde_json::Value::Array(values) => values
            .into_iter()
            .map(|value| match value.as_u64() {
                Some(byte) if byte <= u8::MAX as u64 => Ok(byte as u8),
                _ => Err(ServerError::BadRequest(
                    "legacy frames array must contain byte values 0..=255".to_string(),
                )),
            })
            .collect(),
        _ => Err(ServerError::BadRequest(
            "legacy frames field must be base64 string or byte array".to_string(),
        )),
    }
}

/// Decode and validate a `length || record_bytes` concatenation produced by the
/// upstream uploader. The length prefix is u32 little-endian.
pub(crate) fn validate_length_prefixed_frames(
    buf: &[u8],
    expected_frame_count: Option<usize>,
    expected_last_event_seq: Option<u64>,
) -> Result<ValidatedFrameBatch, std::io::Error> {
    let mut records = Vec::new();
    let mut i = 0usize;
    let mut last_event_seq = None;
    while i < buf.len() {
        if i + 4 > buf.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "truncated length prefix",
            ));
        }
        let len = u32::from_le_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as usize;
        i += 4;
        if i + len > buf.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "frame body shorter than declared length",
            ));
        }
        let frame = &buf[i..i + len];
        i += len;
        let (record, consumed) = Record::parse_from_bytes(frame)?;
        if consumed != len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("frame length mismatch: declared {len}, consumed {consumed}"),
            ));
        }
        if let Record::AgentEvent(agent_event) = &record {
            last_event_seq = Some(last_event_seq.unwrap_or(0).max(agent_event.event_idx as u64));
        }
        records.push(record);
    }

    if let Some(expected) = expected_frame_count {
        if expected != records.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "frame-count mismatch: header {expected}, decoded {}",
                    records.len()
                ),
            ));
        }
    }

    if let Some(expected_last_seq) = expected_last_event_seq {
        let frame_count = expected_frame_count.unwrap_or(records.len());
        let first_seq = inferred_first_frame_seq(Some(expected_last_seq), frame_count)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
        if let Some(first_seq) = first_seq {
            for (index, record) in records.iter().enumerate() {
                if let Record::AgentEvent(agent_event) = record {
                    let expected_event_idx = first_seq + index as u64;
                    if agent_event.event_idx as u64 != expected_event_idx {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "agent-event sequence mismatch at frame {index}: expected {expected_event_idx}, decoded {}",
                                agent_event.event_idx
                            ),
                        ));
                    }
                }
            }
        }
    }

    Ok(ValidatedFrameBatch {
        frame_count: records.len(),
        records,
        last_event_seq,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, RecData, Record};

    fn encode_frame(record: &Record) -> Vec<u8> {
        let mut body = Vec::new();
        record.write_to(&mut body).unwrap();
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_round_trips_one_record() {
        let rec = Record::AgentEvent(RecAgentEvent::new(
            42,
            7,
            EVENT_TAG_AGENT_MESSAGE,
            b"hello".to_vec(),
        ));
        let buf = encode_frame(&rec);
        let decoded = validate_length_prefixed_frames(&buf, None, None).unwrap();
        assert_eq!(decoded.records.len(), 1);
        match (&rec, &decoded.records[0]) {
            (Record::AgentEvent(a), Record::AgentEvent(b)) => {
                assert_eq!(a.event_idx, b.event_idx);
            }
            _ => panic!("variant mismatch"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_round_trips_many_records() {
        let mut buf = Vec::new();
        for i in 0..5u32 {
            let rec = Record::AgentEvent(RecAgentEvent::new(
                100 + i as u64,
                i,
                EVENT_TAG_AGENT_MESSAGE,
                vec![i as u8; 3],
            ));
            buf.extend_from_slice(&encode_frame(&rec));
        }
        let decoded = validate_length_prefixed_frames(&buf, Some(5), Some(4)).unwrap();
        assert_eq!(decoded.records.len(), 5);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_accepts_agent_event_before_pty_frames_in_same_transport_batch() {
        let mut buf = Vec::new();
        let agent_event = Record::AgentEvent(RecAgentEvent::new(
            100,
            10,
            EVENT_TAG_AGENT_MESSAGE,
            b"native transcript event".to_vec(),
        ));
        let pty_data = Record::Data(RecData::new(101, 0, b"terminal output".to_vec()));
        buf.extend_from_slice(&encode_frame(&agent_event));
        buf.extend_from_slice(&encode_frame(&pty_data));

        let decoded = validate_length_prefixed_frames(&buf, Some(2), Some(11)).unwrap();

        assert_eq!(decoded.records.len(), 2);
        assert_eq!(
            decoded.last_event_seq,
            Some(10),
            "embedded agent-event high-water mark can be lower than the mixed batch transport seq"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_rejects_agent_event_not_aligned_to_inferred_transport_frame() {
        let mut buf = Vec::new();
        let pty_data = Record::Data(RecData::new(100, 0, b"terminal output".to_vec()));
        let agent_event = Record::AgentEvent(RecAgentEvent::new(
            101,
            10,
            EVENT_TAG_AGENT_MESSAGE,
            b"native transcript event".to_vec(),
        ));
        buf.extend_from_slice(&encode_frame(&pty_data));
        buf.extend_from_slice(&encode_frame(&agent_event));

        let err = match validate_length_prefixed_frames(&buf, Some(2), Some(11)) {
            Ok(_) => panic!("misaligned agent-event frame should be rejected"),
            Err(err) => err,
        };

        assert!(
            err.to_string().contains("agent-event sequence mismatch at frame 1"),
            "unexpected error: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_rejects_agent_event_misalignment_without_frame_count_header() {
        let rec = Record::AgentEvent(RecAgentEvent::new(
            100,
            10,
            EVENT_TAG_AGENT_MESSAGE,
            b"native transcript event".to_vec(),
        ));
        let buf = encode_frame(&rec);

        let err = match validate_length_prefixed_frames(&buf, None, Some(11)) {
            Ok(_) => panic!("misaligned legacy agent-event frame should be rejected"),
            Err(err) => err,
        };

        assert!(
            err.to_string().contains("agent-event sequence mismatch at frame 0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_rejects_truncated_prefix() {
        let buf = vec![0u8, 0, 0];
        assert!(validate_length_prefixed_frames(&buf, None, None).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_rejects_short_body() {
        let buf = vec![10, 0, 0, 0, 1, 2, 3];
        assert!(validate_length_prefixed_frames(&buf, None, None).is_err());
    }
}
