// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing M13 — follower recording RPCs.
//!
//! A **follower** viewer (a second connection to a local session, or a remote
//! shared viewer) does not hold the full session history. Instead of replaying
//! a local recording it asks the server, which answers from the recording it
//! holds locally at `{recordings_dir}/{session_id}/recording.ahr` via
//! [`ah_recorder::AhrReader`]. Three RPCs are provided:
//!
//! - `GET  /api/v1/sessions/{id}/recording/moments` — the terminal
//!   snapshot-moment index (`ah_recorder::Snapshot`: id, label, timestamp,
//!   byte anchor, scrollback line), matching what a local `all_snapshots()`
//!   would produce for the same AHR.
//! - `POST /api/v1/sessions/{id}/recording/seek` — the terminal state (rendered
//!   grid) and/or the minimal AHR `Data`/`Resize` event range **at** a given
//!   moment, rendered through the same [`ah_recorder::TerminalState`] replay
//!   path as `crates/ah-tui/src/replay.rs`.
//! - `GET  /api/v1/sessions/{id}/recording/history` — a bounded AHR event
//!   range `[from, to)` (by PTY byte offset or timestamp) so the follower can
//!   extend its scrollback on demand.
//!
//! These are deliberately a **separate surface** from the `/timeline` +
//! `/moments` AgentFS filesystem-snapshot RPCs: the terminal snapshot-moments
//! read from `recording.ahr` carry PTY byte anchors and terminal scrollback
//! line indices, which the filesystem-oriented `SessionMoment` does not model
//! (see the M13 deliverable, which sanctions
//! `GET /api/v1/sessions/{id}/recording/moments`).
//!
//! **M15 delegation seam.** Each handler resolves the recording through
//! [`load_local_recording`], which returns [`LocalRecording::NotHeld`] when the
//! server does not hold the recording locally. Today that case maps to a `404`
//! rather than fabricating an empty answer. M15 will insert an
//! executor-delegation branch at that seam — mirroring the
//! `state.executor_session_router` dispatch in
//! [`crate::handlers::sessions::get_session_diff`] — before falling through to
//! the `404`.

use crate::ServerResult;
use crate::ahr_events::is_safe_session_id_component;
use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session;
use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_recorder::{AhrEvent, AhrReader, InMemoryLineIndex, TerminalState};
use ah_rest_api_contract::{
    RecordingHistoryEvent, RecordingHistoryQuery, RecordingHistoryResponse, RecordingMoment,
    RecordingMomentIndexResponse, RecordingSeekRequest, RecordingSeekResponse,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};

/// Outcome of resolving a session's recording on this server.
enum LocalRecording {
    /// The recording is held locally and its events were read.
    Held(ReplayedRecording),
    /// The server does not hold this recording (M15 executor-delegation case).
    NotHeld,
}

/// A recording replayed through a [`TerminalState`], capturing the same
/// snapshot-moment positions a local viewer's `all_snapshots()` would compute.
struct ReplayedRecording {
    events: Vec<AhrEvent>,
    initial_cols: u16,
    initial_rows: u16,
    total_bytes: u64,
    /// `(event_index, moment)` for each terminal snapshot, in recording order.
    moments: Vec<(usize, RecordingMoment)>,
}

/// Where to stop a replay when rendering terminal state for a seek.
enum Stop {
    /// Replay through and including this event index (inclusive).
    EventIndex(usize),
    /// Replay all `Data` up to (exclusive of) this PTY byte offset.
    ByteOffset(u64),
    /// Replay all events with `ts_ns <= this` value.
    TsNs(u64),
    /// Replay the whole recording.
    End,
}

/// Build the on-disk path to a session's `recording.ahr`.
///
/// `session_id` is validated as a single safe path component (defense in depth
/// against traversal); production ids are UUIDs or `mux:*` identifiers.
fn recording_ahr_path(state: &AppState, session_id: &str) -> ServerResult<std::path::PathBuf> {
    let recordings_dir = state.config.recordings_dir.as_ref().ok_or_else(|| {
        ServerError::NotImplemented("recordings_dir not configured on this server".into())
    })?;
    if !is_safe_session_id_component(session_id) {
        return Err(ServerError::BadRequest(format!(
            "unsafe session id path component: {session_id}"
        )));
    }
    Ok(recordings_dir.join(session_id).join("recording.ahr"))
}

/// Resolve a session's recording, reading it from local storage when held.
///
/// Returns [`LocalRecording::NotHeld`] when no `recording.ahr` exists for the
/// session on this server — the seam where M15 will add executor delegation.
fn load_local_recording(state: &AppState, session_id: &str) -> ServerResult<LocalRecording> {
    let path = recording_ahr_path(state, session_id)?;
    if !path.exists() {
        return Ok(LocalRecording::NotHeld);
    }
    let mut reader = AhrReader::new(&path).map_err(|e| {
        ServerError::Internal(format!(
            "failed to open recording.ahr for {session_id}: {e}"
        ))
    })?;
    let events = reader.read_all_events().map_err(|e| {
        ServerError::Internal(format!(
            "failed to read recording.ahr for {session_id}: {e}"
        ))
    })?;
    Ok(LocalRecording::Held(replay_recording(events)))
}

/// Replay AHR events through a [`TerminalState`], recording each terminal
/// snapshot the same way `crates/ah-tui/src/replay.rs` does, and capture the
/// resulting snapshot-moments (line index, column, byte anchor).
fn replay_recording(events: Vec<AhrEvent>) -> ReplayedRecording {
    // Initial dimensions + total bytes, computed exactly as `replay_ahr_file`.
    let mut initial_cols = 80u16;
    let mut initial_rows = 24u16;
    let mut total_bytes = 0u64;
    for event in &events {
        match event {
            AhrEvent::Data { data, .. } => total_bytes += data.len() as u64,
            AhrEvent::Resize { cols, rows, .. } => {
                initial_cols = *cols;
                initial_rows = *rows;
            }
            AhrEvent::Snapshot(_) | AhrEvent::AgentEvent { .. } => {}
        }
    }

    let mut terminal = TerminalState::new_with_scrollback(initial_rows, initial_cols, 1_000_000);
    let mut moments = Vec::new();
    let mut ordinal = 0usize;
    for (idx, event) in events.iter().enumerate() {
        match event {
            AhrEvent::Data { data, .. } => terminal.process_data(data),
            AhrEvent::Resize { cols, rows, .. } => terminal.resize(*cols, *rows),
            AhrEvent::Snapshot(snapshot) => {
                // `record_snapshot` computes the absolute terminal line index
                // (including scrollback) exactly as a local viewer would.
                let full = terminal.record_snapshot(snapshot.clone());
                let moment = RecordingMoment {
                    id: snapshot
                        .snapshot_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| format!("moment-{ordinal}")),
                    index: ordinal,
                    label: full.label.clone(),
                    ts_ns: snapshot.ts_ns,
                    anchor_byte: snapshot.pty_byte_offset.unwrap_or(0),
                    terminal_line: full.line.as_usize(),
                    column: full.column.as_usize(),
                };
                moments.push((idx, moment));
                ordinal += 1;
            }
            AhrEvent::AgentEvent { .. } => {}
        }
    }

    ReplayedRecording {
        events,
        initial_cols,
        initial_rows,
        total_bytes,
        moments,
    }
}

/// Replay up to a stop point and return the terminal state plus the PTY byte
/// offset actually reached.
fn render_up_to(rec: &ReplayedRecording, stop: &Stop) -> (TerminalState, u64) {
    let mut terminal =
        TerminalState::new_with_scrollback(rec.initial_rows, rec.initial_cols, 1_000_000);
    let mut byte_pos = 0u64;
    for (idx, event) in rec.events.iter().enumerate() {
        if let Stop::EventIndex(target) = stop {
            if idx > *target {
                break;
            }
        }
        match event {
            AhrEvent::Data {
                data,
                start_byte_off,
                ts_ns,
            } => {
                if let Stop::ByteOffset(limit) = stop {
                    if *start_byte_off >= *limit {
                        break;
                    }
                }
                if let Stop::TsNs(limit) = stop {
                    if *ts_ns > *limit {
                        break;
                    }
                }
                terminal.process_data(data);
                byte_pos = start_byte_off + data.len() as u64;
            }
            AhrEvent::Resize { cols, rows, ts_ns } => {
                if let Stop::TsNs(limit) = stop {
                    if *ts_ns > *limit {
                        break;
                    }
                }
                terminal.resize(*cols, *rows);
            }
            AhrEvent::Snapshot(snapshot) => {
                if let Stop::TsNs(limit) = stop {
                    if snapshot.ts_ns > *limit {
                        break;
                    }
                }
                terminal.record_snapshot(snapshot.clone());
            }
            AhrEvent::AgentEvent { .. } => {}
        }
    }
    (terminal, byte_pos)
}

/// Render the full plain-text grid (scrollback + screen) of a terminal state,
/// one `String` per line, matching `interleave_with_terminal_state`.
fn render_grid(terminal: &TerminalState) -> Vec<String> {
    let total_lines = terminal.total_output_lines_in_memory();
    (0..total_lines)
        .map(|line| terminal.line_content(InMemoryLineIndex(line)))
        .collect()
}

/// Convert an AHR `Data`/`Resize` event into its wire representation. Returns
/// `None` for events that carry no follower-visible terminal effect.
fn history_event(event: &AhrEvent) -> Option<RecordingHistoryEvent> {
    match event {
        AhrEvent::Data {
            ts_ns,
            start_byte_off,
            data,
        } => Some(RecordingHistoryEvent {
            kind: "data".to_string(),
            ts_ns: *ts_ns,
            start_byte_off: Some(*start_byte_off),
            data_base64: Some(B64.encode(data)),
            cols: None,
            rows: None,
        }),
        AhrEvent::Resize { ts_ns, cols, rows } => Some(RecordingHistoryEvent {
            kind: "resize".to_string(),
            ts_ns: *ts_ns,
            start_byte_off: None,
            data_base64: None,
            cols: Some(*cols),
            rows: Some(*rows),
        }),
        AhrEvent::Snapshot(_) | AhrEvent::AgentEvent { .. } => None,
    }
}

/// `GET /api/v1/sessions/{id}/recording/moments` — the terminal
/// snapshot-moment index for a session the server holds a recording for.
pub async fn recording_moments(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> ServerResult<Json<RecordingMomentIndexResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let rec = match load_local_recording(&state, &session_id)? {
        LocalRecording::Held(rec) => rec,
        // M15: delegate to the executor here. Until then, 404.
        LocalRecording::NotHeld => return Err(recording_not_held(&session_id)),
    };

    Ok(Json(RecordingMomentIndexResponse {
        session_id,
        initial_cols: rec.initial_cols,
        initial_rows: rec.initial_rows,
        total_bytes: rec.total_bytes,
        moments: rec.moments.into_iter().map(|(_, moment)| moment).collect(),
    }))
}

/// `POST /api/v1/sessions/{id}/recording/seek` — the terminal state (rendered
/// grid) and/or minimal AHR event range at a given moment.
pub async fn recording_seek(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(request): Json<RecordingSeekRequest>,
) -> ServerResult<Json<RecordingSeekResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let rec = match load_local_recording(&state, &session_id)? {
        LocalRecording::Held(rec) => rec,
        LocalRecording::NotHeld => return Err(recording_not_held(&session_id)),
    };

    // Resolve the seek target and where to stop the replay.
    let (moment, stop): (Option<RecordingMoment>, Stop) =
        if let Some(moment_id) = request.moment_id.as_deref() {
            let (event_idx, moment) =
                rec.moments.iter().find(|(_, m)| m.id == moment_id).ok_or_else(|| {
                    ServerError::NotFound(format!(
                        "recording moment '{moment_id}' not found for session {session_id}"
                    ))
                })?;
            (Some(moment.clone()), Stop::EventIndex(*event_idx))
        } else if let Some(index) = request.moment_index {
            let (event_idx, moment) = rec.moments.get(index).ok_or_else(|| {
                ServerError::NotFound(format!(
                    "recording moment index {index} out of range for session {session_id}"
                ))
            })?;
            (Some(moment.clone()), Stop::EventIndex(*event_idx))
        } else if let Some(anchor) = request.anchor_byte {
            (None, Stop::ByteOffset(anchor))
        } else if let Some(ts_ns) = request.ts_ns {
            (None, Stop::TsNs(ts_ns))
        } else {
            (None, Stop::End)
        };

    let (terminal, byte_pos) = render_up_to(&rec, &stop);
    let anchor_byte = match &moment {
        Some(m) => m.anchor_byte,
        None => byte_pos,
    };

    let include_grid = request.include_grid.unwrap_or(true);
    let include_events = request.include_events.unwrap_or(false);

    let grid = include_grid.then(|| render_grid(&terminal));
    let events = include_events.then(|| collect_seek_events(&rec, &stop));

    let (cols, rows) = terminal_dims(&terminal);
    Ok(Json(RecordingSeekResponse {
        session_id,
        moment,
        anchor_byte,
        cols,
        rows,
        grid,
        events,
    }))
}

/// `GET /api/v1/sessions/{id}/recording/history` — a bounded AHR event range
/// so a follower can extend its scrollback on demand.
pub async fn recording_history(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Query(query): Query<RecordingHistoryQuery>,
) -> ServerResult<Json<RecordingHistoryResponse>> {
    require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let rec = match load_local_recording(&state, &session_id)? {
        LocalRecording::Held(rec) => rec,
        LocalRecording::NotHeld => return Err(recording_not_held(&session_id)),
    };

    let from_byte = query.from.unwrap_or(0);
    let to_byte = query.to.unwrap_or(rec.total_bytes);
    let events = collect_history_events(&rec, &query);

    Ok(Json(RecordingHistoryResponse {
        session_id,
        from_byte,
        to_byte,
        events,
    }))
}

/// Collect the minimal `Data`/`Resize` events needed to render the state at a
/// seek stop point — i.e. the range `[start, stop)`.
fn collect_seek_events(rec: &ReplayedRecording, stop: &Stop) -> Vec<RecordingHistoryEvent> {
    let mut out = Vec::new();
    for (idx, event) in rec.events.iter().enumerate() {
        match stop {
            Stop::EventIndex(target) => {
                if idx > *target {
                    break;
                }
            }
            Stop::ByteOffset(limit) => {
                if let AhrEvent::Data { start_byte_off, .. } = event {
                    if *start_byte_off >= *limit {
                        break;
                    }
                }
            }
            Stop::TsNs(limit) => {
                let ts = event_ts(event);
                if ts > *limit {
                    break;
                }
            }
            Stop::End => {}
        }
        if let Some(history) = history_event(event) {
            out.push(history);
        }
    }
    out
}

/// Filter a recording's `Data`/`Resize` events to a half-open range.
///
/// When `fromTs`/`toTs` are given the filter is by timestamp (both event kinds
/// carry `ts_ns`). Otherwise it is by PTY byte offset: a `Data` event is
/// included when its `start_byte_off` lies in `[from, to)`, and a `Resize` is
/// included when the running byte cursor (the offset of the most recent `Data`)
/// lies in `[from, to)`, preserving chronological interleaving.
fn collect_history_events(
    rec: &ReplayedRecording,
    query: &RecordingHistoryQuery,
) -> Vec<RecordingHistoryEvent> {
    let mut out = Vec::new();

    if query.from_ts.is_some() || query.to_ts.is_some() {
        let from_ts = query.from_ts.unwrap_or(0);
        let to_ts = query.to_ts.unwrap_or(u64::MAX);
        for event in &rec.events {
            let ts = event_ts(event);
            if ts >= from_ts && ts < to_ts {
                if let Some(history) = history_event(event) {
                    out.push(history);
                }
            }
        }
        return out;
    }

    let from_byte = query.from.unwrap_or(0);
    let to_byte = query.to.unwrap_or(u64::MAX);
    let mut cursor_byte = 0u64;
    for event in &rec.events {
        match event {
            AhrEvent::Data { start_byte_off, .. } => {
                cursor_byte = *start_byte_off;
                if *start_byte_off >= from_byte && *start_byte_off < to_byte {
                    if let Some(history) = history_event(event) {
                        out.push(history);
                    }
                }
            }
            AhrEvent::Resize { .. } => {
                if cursor_byte >= from_byte && cursor_byte < to_byte {
                    if let Some(history) = history_event(event) {
                        out.push(history);
                    }
                }
            }
            AhrEvent::Snapshot(_) | AhrEvent::AgentEvent { .. } => {}
        }
    }
    out
}

fn event_ts(event: &AhrEvent) -> u64 {
    match event {
        AhrEvent::Data { ts_ns, .. } => *ts_ns,
        AhrEvent::Resize { ts_ns, .. } => *ts_ns,
        AhrEvent::Snapshot(snapshot) => snapshot.ts_ns,
        AhrEvent::AgentEvent { ts_ns, .. } => *ts_ns,
    }
}

/// Return `(cols, rows)` for the terminal state (`dimensions()` yields
/// `(rows, cols)` in standard order).
fn terminal_dims(terminal: &TerminalState) -> (u16, u16) {
    let (rows, cols) = terminal.dimensions();
    (cols, rows)
}

/// The `404` returned when the server does not hold the recording locally. M15
/// replaces this fall-through with executor delegation.
fn recording_not_held(session_id: &str) -> ServerError {
    ServerError::NotFound(format!(
        "recording for session {session_id} is not held on this server \
         (executor delegation is Session-Sharing M15)"
    ))
}
