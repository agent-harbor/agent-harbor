// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15: server-side ingest path for the AHR upstream stream that rides
//! the enrollment QUIC connection.
//!
//! The HTTP `POST /api/v1/sessions/{id}/recording/append` endpoint owns
//! the canonical ingest logic (see
//! [`crate::handlers::recording::append_recording`]). This module
//! exposes the SAME logic as an async function that reads from any
//! `AsyncRead` — production wires it to a QUIC bidi stream accepted on
//! the enrollment connection, tests use `tokio::io::duplex`.
//!
//! ## Wire format
//!
//! The stream MUST carry the same length-prefixed AHR record frames as
//! the HTTP path: each frame is `u32_le length || record_bytes`. Records
//! are decoded via `ah_recorder::format::Record::read_from`. The ingest
//! function:
//!
//! 1. Drops any record whose `event_idx <= acknowledged_seq` (HWM). An
//!    agent event numbered past the highest before it plus one is a gap,
//!    logged and counted by the append route's helper
//!    (`handlers::recording::record_seq_gap`; FHA-M5).
//! 2. Persists survivors in batches via `AhrEventWriterRegistry::write_raw_records`
//!    on the blocking pool: one AHR block per batch, never a blocking write
//!    on the async worker (HHP-M5, audit row I12). A batch is written once
//!    it holds [`BATCH_MAX_BYTES`] or [`BATCH_MAX_RECORDS`], and at EOF;
//!    nothing is acknowledged before EOF, so a record still in a batch when
//!    the stream breaks is one its peer sends again.
//! 3. Bumps the `recordings_index.acknowledged_seq` row.
//!
//! Returns the post-ingest `acknowledged_seq` so the caller can reply
//! to its peer with the same value the HTTP path emits in
//! `RecordingAppendResponse`.
//!
//! ## Sessions under recording generations are refused
//!
//! The upload of a session whose recording only its origin node uploads,
//! under recording generations (`sessions.recording_generation` is set;
//! Fleet-Session-Archive.md §3 "Session properties" and "Recording
//! generation"; today an imported session), must name its generation and
//! run under the session's events lock, which only the HTTP routes
//! implement. A stream carries no generation, so before reading a frame the
//! ingest refuses a session of the caller's tenant that has one, and a frame
//! of a superseded upload cannot reach a truncated recording through this
//! path either.

use std::sync::Arc;

use ah_local_db::{Database, RecordingsIndexStore, TenantContext};
use ah_recorder::format::Record;
use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncReadExt};
use tracing::{debug, warn};

use crate::ahr_events::{AhrEventWriterRegistry, events_ahr_path};

/// The frame bytes a batch collects before it is written.
pub const BATCH_MAX_BYTES: usize = 256 * 1024;
/// The records a batch collects before it is written.
pub const BATCH_MAX_RECORDS: usize = 1024;

/// Write `batch` on the blocking pool; its records are gone from it after.
async fn write_batch(
    registry: &Arc<AhrEventWriterRegistry>,
    session_id: &str,
    batch: &mut Vec<Record>,
) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    let records = std::mem::take(batch);
    let registry = Arc::clone(registry);
    let session_id = session_id.to_string();
    let (written, failure) =
        tokio::task::spawn_blocking(move || registry.write_raw_records(&session_id, records))
            .await
            .context("joining the AHR batch write")?;
    match failure {
        Some(error) => Err(error),
        None => Ok(written),
    }
}

/// Result of one QUIC ingest call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuicIngestSummary {
    pub session_id: String,
    pub written: usize,
    pub acknowledged_seq: u64,
}

/// Read length-prefixed AHR record frames from `reader` until EOF and
/// ingest them into the per-session AHR file. Mirrors the HTTP path's
/// HWM diff-recovery semantics.
///
/// `recordings_dir` MUST match the server's
/// `ServerConfig::recordings_dir`; the helper resolves the canonical
/// `events.ahr` path the same way the HTTP handler does.
///
/// `tenant` is the tenant the stream's peer was authenticated for. A
/// session of that tenant under recording generations is refused before
/// anything is read or written (see the module docs).
pub async fn ingest_recording_stream<R>(
    db: Arc<Database>,
    registry: Arc<AhrEventWriterRegistry>,
    recordings_dir: &std::path::Path,
    tenant: &TenantContext,
    session_id: &str,
    reader: &mut R,
) -> Result<QuicIngestSummary>
where
    R: AsyncRead + Unpin,
{
    let generation = crate::handlers::recording::recording_generation_on(&db, tenant, session_id)
        .await
        .map_err(|error| anyhow::anyhow!("classifying the session: {error}"))?;
    if generation.is_some() {
        warn!(
            component = "quic-recording-ingest",
            session_id = %session_id,
            "refusing a recording under recording generations on the QUIC stream"
        );
        anyhow::bail!(
            "session {session_id} is under recording generations; its recording is uploaded \
             only through the HTTP recording routes, which check its recording generation"
        );
    }
    let events_path = events_ahr_path(recordings_dir, session_id);
    let store = RecordingsIndexStore::new(db.pool());
    let row = store
        .ensure_row(session_id, &events_path.to_string_lossy())
        .await
        .context("recordings_index ensure_row")?;

    let hwm: u64 = row.acknowledged_seq.max(0) as u64;
    let mut written: usize = 0;
    let mut max_written_seq: u64 = hwm;
    let mut batch: Vec<Record> = Vec::new();
    let mut batch_bytes = 0usize;

    loop {
        let mut len_buf = [0u8; 4];
        match reader.read_exact(&mut len_buf).await {
            Ok(_) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        // Cap the per-frame size at the same limit the HTTP path uses
        // (the AHR format produces small per-event records — a single
        // 64 MiB frame is already orders of magnitude beyond the design
        // budget; reject anything bigger to keep the buffer bounded).
        if len > 64 * 1024 * 1024 {
            warn!(
                component = "quic-recording-ingest",
                session_id = %session_id,
                frame_len = len,
                "rejecting oversized AHR frame from QUIC stream"
            );
            anyhow::bail!("oversized AHR frame: {len} bytes");
        }
        let mut frame = vec![0u8; len];
        reader.read_exact(&mut frame).await?;

        let (record, _consumed) = Record::parse_from_bytes(&frame).context("decode AHR record")?;

        let event_seq: Option<u64> = if let Record::AgentEvent(ref ev) = record {
            Some(ev.event_idx as u64)
        } else {
            None
        };
        if let Some(ev_seq) = event_seq {
            if ev_seq <= hwm {
                debug!(
                    component = "quic-recording-ingest",
                    session_id = %session_id,
                    event_idx = ev_seq,
                    acknowledged_seq = hwm,
                    "dropping retransmit (event_idx <= HWM)"
                );
                continue;
            }
            // A number past the highest before it plus one is a gap, counted
            // as the append route counts one (FHA-M5).
            crate::handlers::recording::record_seq_gap(
                crate::handlers::recording::RecordingIngest::Quic,
                session_id,
                None,
                max_written_seq,
                ev_seq,
            );
            max_written_seq = max_written_seq.max(ev_seq);
        }
        batch.push(record);
        batch_bytes += len;
        if batch_bytes >= BATCH_MAX_BYTES || batch.len() >= BATCH_MAX_RECORDS {
            written += write_batch(&registry, session_id, &mut batch).await?;
            batch_bytes = 0;
        }
    }
    written += write_batch(&registry, session_id, &mut batch).await?;

    if max_written_seq > hwm {
        db.bump_acknowledged_seq_grouped(
            session_id,
            &events_path.to_string_lossy(),
            max_written_seq as i64,
        )
        .await
        .context("recordings_index bump_acknowledged_seq")?;
    }

    Ok(QuicIngestSummary {
        session_id: session_id.to_string(),
        written,
        acknowledged_seq: max_written_seq,
    })
}
