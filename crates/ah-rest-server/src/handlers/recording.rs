// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M10 — AHR upstream-streaming endpoints.
//!
//! `POST /api/v1/sessions/{id}/recording/append` accepts a batch of
//! length-prefixed AHR record frames produced by a daemon-side uploader
//! and persists them verbatim to the per-session `events.ahr` via the
//! existing [`AhrEventWriterRegistry`].
//!
//! `POST /api/v1/sessions/{id}/recording/finalize` writes a sidecar
//! `events.finalized` marker containing an RFC-3339 timestamp.

use crate::ServerResult;
use crate::ahr_events::events_ahr_path;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendResponse, RecordingFinalizeRequest, RecordingFinalizeResponse,
};
use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, header::CONTENT_TYPE},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use std::io::Write;
use tracing::{debug, warn};

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const JSON_CONTENT_TYPE: &str = "application/json";
const HEADER_LAST_EVENT_SEQ: &str = "x-ah-last-event-seq";
const HEADER_FRAME_COUNT: &str = "x-ah-frame-count";

async fn require_tenant_recording_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<()> {
    if matches!(state.config.deployment_mode, DeploymentMode::SingleUser) {
        return Ok(());
    }

    state
        .session_store
        .get_session_for_tenant(session_id, tenant_ctx.tenant_id().as_ref(), false)
        .await
        .map_err(|e| ServerError::Internal(format!("failed to look up session: {e}")))?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    Ok(())
}

/// Append a batch of length-prefixed AHR record frames to the session's
/// `events.ahr` file.
pub async fn append_recording(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ServerResult<Json<RecordingAppendResponse>> {
    require_tenant_recording_session(&state, &tenant_ctx, &session_id).await?;

    let registry = state.ahr_event_writers.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("AHR event writer not configured on this server".into())
    })?;

    let request = parse_append_request(&headers, &body)?;
    let batch = validate_length_prefixed_frames(
        &request.frames,
        request.expected_frame_count,
        request.expected_last_event_seq,
    )
    .map_err(|e| ServerError::BadRequest(format!("invalid frame buffer: {e}")))?;
    let acknowledged_seq = request.expected_last_event_seq.or(batch.last_event_seq).unwrap_or(0);

    for record in batch.records {
        registry.write_raw_record(&session_id, record).map_err(|e| {
            warn!(
                session_id = %session_id,
                error = %e,
                "recording append: failed to persist frame"
            );
            ServerError::Internal(format!("persisting AHR frame failed: {e}"))
        })?;
    }

    debug!(
        session_id = %session_id,
        last_event_seq = acknowledged_seq,
        frame_count = batch.frame_count,
        "recording append: persisted batch"
    );

    Ok(Json(RecordingAppendResponse { acknowledged_seq }))
}

/// Mark the session's recording as finalized by writing a sidecar
/// `events.finalized` file containing the RFC-3339 timestamp.
pub async fn finalize_recording(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(_body): Json<RecordingFinalizeRequest>,
) -> ServerResult<Json<RecordingFinalizeResponse>> {
    require_tenant_recording_session(&state, &tenant_ctx, &session_id).await?;

    let recordings_dir = state.config.recordings_dir.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("recordings_dir not configured on this server".into())
    })?;

    let events_path = events_ahr_path(recordings_dir, &session_id);
    let marker_path = events_path.with_extension("finalized");
    if let Some(parent) = marker_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ServerError::Internal(format!("creating finalize parent dir: {e}")))?;
    }

    let now = chrono::Utc::now().to_rfc3339();
    write_atomic(&marker_path, now.as_bytes())
        .map_err(|e| ServerError::Internal(format!("writing finalize marker: {e}")))?;

    if let Some(registry) = state.ahr_event_writers.as_ref() {
        registry.flush_session(&session_id);
    }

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
    last_event_seq: Option<u64>,
}

#[derive(serde::Deserialize)]
struct LegacyRecordingAppendRequest {
    frames: serde_json::Value,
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

    if let (Some(expected), Some(actual)) = (expected_last_event_seq, last_event_seq) {
        if expected != actual {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("last-event sequence mismatch: header {expected}, decoded {actual}"),
            ));
        }
    }

    Ok(ValidatedFrameBatch {
        frame_count: records.len(),
        records,
        last_event_seq,
    })
}

fn write_atomic(path: &std::path::Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("finalized.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, RecAgentEvent, Record};

    fn encode_frame(record: &Record) -> Vec<u8> {
        let mut body = Vec::new();
        record.write_to(&mut body).unwrap();
        let mut frame = (body.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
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
    fn decode_rejects_truncated_prefix() {
        let buf = vec![0u8, 0, 0];
        assert!(validate_length_prefixed_frames(&buf, None, None).is_err());
    }

    #[test]
    fn decode_rejects_short_body() {
        let buf = vec![10, 0, 0, 0, 1, 2, 3];
        assert!(validate_length_prefixed_frames(&buf, None, None).is_err());
    }
}
