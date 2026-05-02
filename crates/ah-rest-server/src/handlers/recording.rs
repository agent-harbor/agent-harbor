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
use crate::error::ServerError;
use crate::state::AppState;
use ah_recorder::format::Record;
use ah_rest_api_contract::{
    RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest,
    RecordingFinalizeResponse,
};
use axum::{
    Json,
    extract::{Path, State},
};
use std::io::Write;
use tracing::{debug, warn};

/// Append a batch of length-prefixed AHR record frames to the session's
/// `events.ahr` file.
pub async fn append_recording(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(body): Json<RecordingAppendRequest>,
) -> ServerResult<Json<RecordingAppendResponse>> {
    let registry = state.ahr_event_writers.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("AHR event writer not configured on this server".into())
    })?;

    let frames = decode_length_prefixed_frames(&body.frames)
        .map_err(|e| ServerError::BadRequest(format!("invalid frame buffer: {e}")))?;

    for record in frames {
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
        last_event_seq = body.last_event_seq,
        "recording append: persisted batch"
    );

    Ok(Json(RecordingAppendResponse {
        acknowledged_seq: body.last_event_seq,
    }))
}

/// Mark the session's recording as finalized by writing a sidecar
/// `events.finalized` file containing the RFC-3339 timestamp.
pub async fn finalize_recording(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(_body): Json<RecordingFinalizeRequest>,
) -> ServerResult<Json<RecordingFinalizeResponse>> {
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

/// Decode a `length || record_bytes` concatenation produced by the M10
/// uploader. The length prefix is u32 little-endian.
pub(crate) fn decode_length_prefixed_frames(buf: &[u8]) -> Result<Vec<Record>, std::io::Error> {
    let mut out = Vec::new();
    let mut i = 0usize;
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
        out.push(record);
    }
    Ok(out)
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
        let decoded = decode_length_prefixed_frames(&buf).unwrap();
        assert_eq!(decoded.len(), 1);
        match (&rec, &decoded[0]) {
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
        let decoded = decode_length_prefixed_frames(&buf).unwrap();
        assert_eq!(decoded.len(), 5);
    }

    #[test]
    fn decode_rejects_truncated_prefix() {
        let buf = vec![0u8, 0, 0];
        assert!(decode_length_prefixed_frames(&buf).is_err());
    }

    #[test]
    fn decode_rejects_short_body() {
        let buf = vec![10, 0, 0, 0, 1, 2, 3];
        assert!(decode_length_prefixed_frames(&buf).is_err());
    }
}
