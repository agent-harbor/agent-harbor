// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing M13 — follower recording RPCs.
//!
//! A **follower** viewer (a second connection to a local session, or a remote
//! shared viewer) does not hold the full session history. Instead of replaying
//! a local recording it asks the server, which answers from the recording it
//! holds locally at `{recordings_dir}/{session_id}/recording.ahr` via
//! [`ah_recorder::replay_ahr_file`]. Three RPCs are provided:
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
//! `/moments` AgentHarborFS filesystem-snapshot RPCs: the terminal snapshot-moments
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
use crate::executor_routing::{DispatchDecision, ExecutorRoute, resolve_executor_dispatch};
use crate::handlers::sessions::{
    executor_unreachable_response, map_pull_error, require_tenant_session_row,
};
use crate::state::AppState;
use ah_local_db::{RecordingsIndexStore, TenantContext};
use ah_recorder::{AhrEvent, LineIndex, ReplayResult, TerminalState, replay_ahr_file};
use ah_rest_api_contract::redaction::{RedactionPolicy, redact_text, redact_value};
use ah_rest_api_contract::{
    RecordingHistoryEvent, RecordingHistoryQuery, RecordingHistoryResponse, RecordingMoment,
    RecordingMomentIndexResponse, RecordingSeekRequest, RecordingSeekResponse,
};
use axum::{
    Extension, Json,
    extract::{Path as AxumPath, Query, State},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;

/// True when `policy` redacts (any non-owner scope). The owner path
/// ([`RedactionPolicy::None`]) is kept byte-identical to the pre-redaction
/// behavior: no traversal, no allocation.
fn policy_redacts(policy: RedactionPolicy) -> bool {
    !matches!(policy, RedactionPolicy::None)
}

/// Resolve the redaction policy (and authorize) for a follower recording RPC.
///
/// When an external `?st=<token>` grant is present it is the authorization: the
/// grant's OWNING tenant is resolved from the grant record (not the caller) and
/// the session membership is checked under it, exactly like
/// [`crate::handlers::sharing::stream_permalink`]. The redaction policy is
/// derived from the GRANT scope server-side — external ⇒ [`RedactionPolicy::SecretsOnly`],
/// internal ⇒ [`RedactionPolicy::None`] — so a client cannot pass a param to
/// downgrade redaction. With no token this falls back to the existing owner
/// (`require_tenant_session`) auth with [`RedactionPolicy::None`] (zero-overhead).
///
/// This is only wired into `recording/moments` and `recording/seek`. The raw
/// `recording/history` bytes stay owner-only (see [`recording_history`]).
async fn recording_redaction_policy(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    st_token: Option<&str>,
) -> ServerResult<(TenantContext, RedactionPolicy)> {
    match st_token {
        Some(token) => {
            // Reuse the sharing token-resolution/authorize helper: it resolves +
            // fail-closed authorizes the `st` grant and derives the un-downgradable
            // external policy from the grant scope.
            let (grant_tenant, policy) =
                crate::handlers::sharing::resolve_share_view_policy(state, session_id, token)
                    .await?;
            // Authorize session membership under the grant's owning tenant.
            require_tenant_session_row(state, &grant_tenant, session_id).await?;
            Ok((grant_tenant, policy))
        }
        None => {
            require_tenant_session_row(state, tenant_ctx, session_id).await?;
            Ok((tenant_ctx.clone(), RedactionPolicy::None))
        }
    }
}

/// Outcome of resolving a session's recording on this server.
enum LocalRecording {
    /// The recording is held locally and its events were read. Shared: the
    /// front door's replays are cached ([`load_local_recording`]).
    Held(std::sync::Arc<ReplayedRecording>),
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
    /// Scrollback the replays hold above the screen. The moments and every
    /// seek are replayed with the same cap, so their line numbers agree.
    scrollback: usize,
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

/// Build the on-disk path to a session's `recording.ahr` under `recordings_dir`.
///
/// `session_id` is validated as a single safe path component (defense in depth
/// against traversal); production ids are UUIDs or `mux:*` identifiers.
fn recording_ahr_path_in(
    recordings_dir: &Path,
    session_id: &str,
) -> ServerResult<std::path::PathBuf> {
    if !is_safe_session_id_component(session_id) {
        return Err(ServerError::BadRequest(format!(
            "unsafe session id path component: {session_id}"
        )));
    }
    Ok(recordings_dir.join(session_id).join(ah_core::SESSION_RECORDING_AHR_FILE_NAME))
}

/// Resolve a session's recording from a given `recordings_dir`, reading it from
/// local storage when held. Returns [`LocalRecording::NotHeld`] when no
/// `recording.ahr` exists there.
///
/// This is the shared M13 read+replay implementation. It is the ONE renderer
/// that runs on whichever node holds the recording: the front-door handler
/// calls it for the local fast path, and the executor's daemon calls the
/// `render_*_from_dir` wrappers below when the front door delegates (so a
/// delegated call re-enters the same code, not a fork).
fn load_recording_from_dir(
    recordings_dir: &Path,
    session_id: &str,
) -> ServerResult<LocalRecording> {
    let path = recording_ahr_path_in(recordings_dir, session_id)?;
    load_recording_from_path(&path)
}

/// Read+replay a recording from an explicit on-disk file path.
///
/// This is the path-agnostic core of the M13 read+replay: the front door
/// passes `<dir>/<session_id>/recording.ahr` (via [`load_recording_from_dir`]),
/// while the executor's in-VM daemon passes its own on-disk recording (which is
/// named `events.ahr` — see
/// `crates/ah-cli/src/server/in_vm_local_services.rs`). The renderer does not
/// care about the filename; it only needs a readable AHR containing the PTY
/// `Data`/`Resize` (and, where present, terminal `Snapshot`) records.
fn load_recording_from_path(path: &Path) -> ServerResult<LocalRecording> {
    if !path.exists() {
        return Ok(LocalRecording::NotHeld);
    }
    let replay = replay_ahr_file(path).map_err(|e| {
        ServerError::Internal(format!(
            "failed to replay recording {}: {e}",
            path.display()
        ))
    })?;
    Ok(LocalRecording::Held(std::sync::Arc::new(replay_recording(
        replay,
        RECORDING_RPC_SCROLLBACK,
    )?)))
}

/// How many recorded bytes (PTY output, [`ReplayedRecording::total_bytes`])
/// the front door's replay cache holds at most (HHP-M2 F11); a recording of
/// more than half of it is replayed for each request and not kept, so one
/// long recording never evicts the others or holds the RSS.
const REPLAY_CACHE_BYTES: u64 = 256 << 20;

/// One cached replay: the recording it was made from, identified by its path,
/// length and modification time (a live recording that grew is replayed
/// again).
struct CachedReplay {
    path: std::path::PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    replay: std::sync::Arc<ReplayedRecording>,
}

/// The front door's replays, most recently used last, within
/// [`REPLAY_CACHE_BYTES`].
static REPLAY_CACHE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::VecDeque<CachedReplay>>,
> = std::sync::LazyLock::new(Default::default);

/// The paths [`load_recording_from_path_cached`] replayed, once per replay
/// (tests: a cached replay replays nothing).
#[cfg(test)]
static REPLAYED: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// [`load_recording_from_path`], from [`REPLAY_CACHE`] when the recording is
/// the one replayed last time (same path, length and modification time).
/// Blocking IO and CPU: run it on the blocking pool.
fn load_recording_from_path_cached(path: &Path) -> ServerResult<LocalRecording> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LocalRecording::NotHeld);
        }
        Err(error) => {
            return Err(ServerError::Internal(format!(
                "failed to read recording {}: {error}",
                path.display()
            )));
        }
    };
    let (len, modified) = (metadata.len(), metadata.modified().ok());
    {
        let mut cache = REPLAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(position) = cache.iter().position(|cached| {
            cached.path == path && cached.len == len && cached.modified == modified
        }) {
            let hit = cache.remove(position).expect("a cached replay");
            let replay = std::sync::Arc::clone(&hit.replay);
            cache.push_back(hit);
            return Ok(LocalRecording::Held(replay));
        }
    }
    #[cfg(test)]
    REPLAYED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(path.to_path_buf());
    let loaded = load_recording_from_path(path)?;
    if let LocalRecording::Held(replay) = &loaded {
        if replay.total_bytes <= REPLAY_CACHE_BYTES / 2 {
            let mut cache = REPLAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.retain(|cached| cached.path != path);
            cache.push_back(CachedReplay {
                path: path.to_path_buf(),
                len,
                modified,
                replay: std::sync::Arc::clone(replay),
            });
            while cache.iter().map(|cached| cached.replay.total_bytes).sum::<u64>()
                > REPLAY_CACHE_BYTES
            {
                cache.pop_front();
            }
        }
    }
    Ok(loaded)
}

/// Scrollback held while replaying a recording for the follower RPCs: the cap
/// the live recorder uses (specs/ah-agent-record.md section 7.7).
const RECORDING_RPC_SCROLLBACK: usize = ah_recorder::LIVE_SCROLLBACK_LINES;

/// Path of `session_id`'s held `recording.ahr`, or `None` when this server
/// does not hold one.
pub fn held_recording_path(
    recordings_dir: &Path,
    session_id: &str,
) -> ServerResult<Option<std::path::PathBuf>> {
    let path = recording_ahr_path_in(recordings_dir, session_id)?;
    Ok(path.exists().then_some(path))
}

/// Path of `session_id`'s `recording.ahr` on this server, or `None` when it
/// has none: the recording it holds in `recordings_dir` (an executor's upload,
/// or a local session's when the two directories are one), else the one a
/// local session's recorder writes in the canonical local-session layout
/// under `local_recordings` (`<dir>/<id>/recording.ahr`,
/// [`ah_core::AgentExecutor::get_recordings_dir`]).
///
/// The daemon's `recordings_dir` (`--recordings-dir`, where it keeps each
/// session's `events.ahr`; by default the platform data directory) and the
/// recorders' directory (`AH_HOME/recordings`, else the platform state
/// directory) are resolved separately and differ on a daemon without
/// `AH_HOME` on Linux and Windows. A reader that looked in only the first
/// found no terminal recording for the sessions the daemon itself launches.
pub fn session_recording_ahr(
    recordings_dir: Option<&Path>,
    local_recordings: Option<&Path>,
    session_id: &str,
) -> ServerResult<Option<std::path::PathBuf>> {
    for root in [recordings_dir, local_recordings].into_iter().flatten() {
        if let Some(path) = held_recording_path(root, session_id)? {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// [`session_recording_ahr`] over the directories `state`'s server is
/// configured with.
pub fn session_recording_on(
    state: &AppState,
    session_id: &str,
) -> ServerResult<Option<std::path::PathBuf>> {
    session_recording_ahr(
        state.config.recordings_dir.as_deref(),
        state.config.local_recordings_dir.as_deref(),
        session_id,
    )
}

/// Resolve a session's recording from the directories this server is
/// configured with ([`session_recording_on`]).
/// HHP-M2 F11: the replay decodes the whole recording and runs it through a
/// terminal emulator (seconds of CPU for a long one), so it runs on the
/// blocking pool, and an unchanged recording is replayed once
/// ([`load_recording_from_path_cached`]).
async fn load_local_recording(state: &AppState, session_id: &str) -> ServerResult<LocalRecording> {
    if state.config.recordings_dir.is_none() && state.config.local_recordings_dir.is_none() {
        return Err(ServerError::NotImplemented(
            "recordings_dir not configured on this server".into(),
        ));
    }
    let Some(path) = session_recording_on(state, session_id)? else {
        return Ok(LocalRecording::NotHeld);
    };
    tokio::task::spawn_blocking(move || load_recording_from_path_cached(&path))
        .await
        .map_err(|error| ServerError::Internal(format!("replaying the recording: {error}")))?
}

/// Replay AHR events through a [`TerminalState`], recording each terminal
/// snapshot the same way `crates/ah-tui/src/replay.rs` does, and capture the
/// resulting snapshot-moments (line index, column, byte anchor).
///
/// The cap is a parameter so tests can pass it with a short recording;
/// production always uses [`RECORDING_RPC_SCROLLBACK`].
fn replay_recording(replay: ReplayResult, scrollback: usize) -> ServerResult<ReplayedRecording> {
    let ReplayResult {
        events,
        initial_cols,
        initial_rows,
        total_bytes,
    } = replay;

    let mut terminal = TerminalState::new_with_scrollback(initial_rows, initial_cols, scrollback);
    let mut moments = Vec::new();
    let mut ordinal = 0usize;
    // Only a `Snapshot` needs the terminal (for its line and column), so the
    // replay stops at the last one: the output after it changes no moment.
    // A long session with no snapshot at all is then not replayed: its
    // megabytes of output went through the emulator, with a million lines of
    // scrollback, only to return an empty list, which is what kept
    // `ah session view` waiting seconds before its first paint.
    let replayed = moment_replay_len(&events);
    for (idx, event) in events[..replayed].iter().enumerate() {
        match event {
            AhrEvent::Data { data, .. } => terminal.process_data(data),
            AhrEvent::Resize { cols, rows, .. } => terminal.resize(*cols, *rows),
            AhrEvent::Snapshot(snapshot) => {
                let anchor_byte = snapshot.pty_byte_offset.ok_or_else(|| {
                    ServerError::Internal(format!(
                        "logical replay event {idx} unexpectedly lost its PTY byte anchor"
                    ))
                })?;
                // `record_snapshot` computes the absolute terminal line index
                // (including scrollback) exactly as a local viewer would.
                let full = terminal.record_snapshot(snapshot.clone());
                // Session-Sharing M16: an in-VM terminal moment carries its
                // correlated AgentHarborFS snapshot id encoded in the label. Decode it
                // so the follower can browse/diff the tree at this moment; the
                // human-readable remainder (if any) stays as the moment label.
                let (fs_snapshot_id, human_label) = match full.label.as_deref() {
                    Some(label) => ah_rest_api_contract::decode_fs_snapshot_moment_label(label),
                    None => (None, None),
                };
                let moment = RecordingMoment {
                    id: snapshot
                        .snapshot_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| format!("moment-{ordinal}")),
                    index: ordinal,
                    label: human_label,
                    ts_ns: snapshot.ts_ns,
                    anchor_byte,
                    terminal_line: full.line.as_usize(),
                    column: full.column.as_usize(),
                    fs_snapshot_id,
                };
                moments.push((idx, moment));
                ordinal += 1;
            }
            AhrEvent::AgentEvent { .. } => {}
        }
    }

    Ok(ReplayedRecording {
        events,
        initial_cols,
        initial_rows,
        total_bytes,
        moments,
        scrollback,
    })
}

/// How many of `events`, from the first, the moment index has to replay: up
/// to and including the last `Snapshot`, and none when there is no snapshot.
fn moment_replay_len(events: &[AhrEvent]) -> usize {
    events
        .iter()
        .rposition(|event| matches!(event, AhrEvent::Snapshot(_)))
        .map_or(0, |last| last + 1)
}

/// Replay up to a stop point and return the terminal state plus the PTY byte
/// offset actually reached.
fn render_up_to(rec: &ReplayedRecording, stop: &Stop) -> (TerminalState, u64) {
    let mut terminal =
        TerminalState::new_with_scrollback(rec.initial_rows, rec.initial_cols, rec.scrollback);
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
                        // Snapshot anchors can move a physically later record
                        // ahead of earlier-timestamped PTY data. The snapshot
                        // has no terminal effect, so skip it without truncating
                        // the remainder of a timestamp-bounded replay.
                        continue;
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
///
/// The grid holds the lines still in memory, oldest to newest. They are walked
/// in the absolute numbering that moments carry and only `TerminalState`
/// converts to its in-memory index (specs/ah-agent-record.md section 7.7):
/// past the scrollback cap `grid[0]` is absolute line
/// `first_line_index_in_memory()`, which the seek response reports.
///
/// Each already-rendered terminal line is scrubbed with [`redact_text`] under
/// `policy` (safe: these are decoded text lines, not raw ANSI bytes). Under
/// [`RedactionPolicy::None`] the owner path is untouched — a borrowed (non-match)
/// scrub reuses the line's own `String` with no extra allocation.
fn render_grid(terminal: &TerminalState, policy: RedactionPolicy) -> Vec<String> {
    let first_held = terminal.first_line_index_in_memory().as_usize();
    (first_held..terminal.total_output_lines())
        .map(|line| {
            // Every index in the held range has content; the fallback only
            // guards against the range and the accessor ever disagreeing.
            let content = terminal.line_content_by_line_index(LineIndex(line)).unwrap_or_default();
            match redact_text(&content, policy) {
                // None (owner) or a redacting policy with no match: reuse the
                // line's own allocation unchanged.
                Cow::Borrowed(_) => content,
                Cow::Owned(scrubbed) => scrubbed,
            }
        })
        .collect()
}

/// Scrub a moment's human-readable label with [`redact_text`] under `policy`.
/// No-op (and no allocation) under [`RedactionPolicy::None`].
fn redact_moment_label(moment: &mut RecordingMoment, policy: RedactionPolicy) {
    if let Some(label) = moment.label.take() {
        moment.label = match redact_text(&label, policy) {
            Cow::Borrowed(_) => Some(label),
            Cow::Owned(scrubbed) => Some(scrubbed),
        };
    }
}

/// Scrub a follower-visible seek/history event range for an external (redacting)
/// policy. [`RedactionPolicy::None`] is a zero-overhead no-op (owner path).
///
/// **Defense-in-depth only (redaction S3).** External seek is now GRID-ONLY:
/// [`build_seek_response`] forces `include_events=false` for any redacting policy,
/// so raw PTY byte events never reach an external follower and this function's
/// redacting branch is no longer on the external seek path (base64 PTY bytes
/// cannot be reliably scrubbed at the byte level — that is exactly why events are
/// gated out rather than scrubbed). It is retained as a belt-and-suspenders scrub
/// in case a future caller ever routes an event range through a redacting policy.
///
/// `data_base64` carries raw PTY output — the same owner-only-class bytes that
/// keep [`recording_history`] owner-only — so it is decoded, run through the text
/// scrubber, and re-encoded. Any remaining string leaves are then scrubbed via
/// [`redact_value`], matching the SSE viewer path.
fn redact_history_events(events: &mut Vec<RecordingHistoryEvent>, policy: RedactionPolicy) {
    if !policy_redacts(policy) {
        return;
    }
    for ev in events.iter_mut() {
        if let Some(b64) = ev.data_base64.take() {
            let decoded = B64.decode(b64.as_bytes()).unwrap_or_default();
            let text = String::from_utf8_lossy(&decoded);
            ev.data_base64 = Some(B64.encode(redact_text(&text, policy).as_bytes()));
        }
    }
    if let Ok(mut value) = serde_json::to_value(&*events) {
        redact_value(&mut value, policy);
        if let Ok(scrubbed) = serde_json::from_value::<Vec<RecordingHistoryEvent>>(value) {
            *events = scrubbed;
        }
    }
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

/// Build the moment-index response from a replayed recording, scrubbing each
/// moment label under `policy`. [`RedactionPolicy::None`] (owner) leaves labels
/// untouched.
fn build_moment_index(
    session_id: String,
    rec: &ReplayedRecording,
    policy: RedactionPolicy,
) -> RecordingMomentIndexResponse {
    let mut moments = rec.moments.iter().map(|(_, moment)| moment.clone()).collect::<Vec<_>>();
    if policy_redacts(policy) {
        for moment in moments.iter_mut() {
            redact_moment_label(moment, policy);
        }
    }
    RecordingMomentIndexResponse {
        session_id,
        initial_cols: rec.initial_cols,
        initial_rows: rec.initial_rows,
        total_bytes: rec.total_bytes,
        moments,
    }
}

/// `GET /api/v1/sessions/{id}/recording/moments` — the terminal
/// snapshot-moment index.
///
/// M15 freshness policy: when the recording is held locally **and** finalized,
/// the local aggregate is authoritative — answer from it and never consult the
/// executor. Otherwise (not held, or held but still live/unfinalized) the
/// session's executor holds the source of truth for the live tail, so delegate
/// the RPC to it via the [`crate::executor_routing::ExecutorSessionRouter`] and
/// relay the executor-rendered response — mirroring
/// [`crate::handlers::sessions::get_session_diff`]. A genuine `404` is returned
/// only when there is no route AND no local recording.
pub async fn recording_moments(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> ServerResult<Response> {
    // An external `?st=<token>` grant authorizes a redacted read; otherwise the
    // owner path (`require_tenant_session`, policy None) applies unchanged.
    let (route_tenant, policy) = recording_redaction_policy(
        &state,
        &tenant_ctx,
        &session_id,
        params.get("st").map(String::as_str),
    )
    .await?;
    let local = load_local_recording(&state, &session_id).await?;

    if !answer_from_local_aggregate(&state, &session_id, &local).await {
        if let Some(route) = route_for_session(&state, &route_tenant, &session_id).await {
            if let Some(resp) = try_delegate_recording(
                &state,
                &route_tenant,
                &session_id,
                &route,
                RecordingRpc::Moments,
                policy,
            )
            .await?
            {
                return Ok(resp);
            }
        }
    }

    match local {
        LocalRecording::Held(rec) => {
            Ok(Json(build_moment_index(session_id, &rec, policy)).into_response())
        }
        LocalRecording::NotHeld => Err(recording_not_held(&session_id)),
    }
}

/// Build the seek response from a replayed recording and the seek request,
/// scrubbing the rendered grid, the resolved moment label, and the returned
/// event range under `policy`. [`RedactionPolicy::None`] (owner) is untouched.
fn build_seek_response(
    session_id: String,
    rec: &ReplayedRecording,
    request: &RecordingSeekRequest,
    policy: RedactionPolicy,
) -> ServerResult<RecordingSeekResponse> {
    // Resolve the seek target and where to stop the replay.
    let (mut moment, stop): (Option<RecordingMoment>, Stop) =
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

    let (terminal, byte_pos) = render_up_to(rec, &stop);
    let anchor_byte = match &moment {
        Some(m) => m.anchor_byte,
        None => byte_pos,
    };

    // Scrub the resolved moment's label (the grid + events are scrubbed below).
    if policy_redacts(policy) {
        if let Some(m) = moment.as_mut() {
            redact_moment_label(m, policy);
        }
    }

    let include_grid = request.include_grid.unwrap_or(true);
    // External seek is GRID-ONLY (redaction S3): raw PTY byte events
    // (`data_base64`) are owner-only, like `recording/history`, because base64
    // bytes cannot be reliably scrubbed. A redacting (external) policy therefore
    // forces `events: None` regardless of the client-controlled `include_events`
    // flag; the owner (None policy) path is unchanged and still honors the flag.
    let include_events = request.include_events.unwrap_or(false) && !policy_redacts(policy);

    let grid = include_grid.then(|| render_grid(&terminal, policy));
    let events = include_events.then(|| collect_seek_events(rec, &stop, policy));

    let (cols, rows) = terminal_dims(&terminal);
    Ok(RecordingSeekResponse {
        session_id,
        moment,
        anchor_byte,
        cols,
        rows,
        grid,
        first_line_index: terminal.first_line_index_in_memory().as_usize(),
        events,
    })
}

/// `POST /api/v1/sessions/{id}/recording/seek` — the terminal state (rendered
/// grid) and/or minimal AHR event range at a given moment. Delegates to the
/// session's executor under the M15 freshness policy (see [`recording_moments`]).
pub async fn recording_seek(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
    Json(request): Json<RecordingSeekRequest>,
) -> ServerResult<Response> {
    // An external `?st=<token>` grant authorizes a redacted seek/replay;
    // otherwise the owner path (`require_tenant_session`, policy None) applies.
    let (route_tenant, policy) = recording_redaction_policy(
        &state,
        &tenant_ctx,
        &session_id,
        params.get("st").map(String::as_str),
    )
    .await?;
    let local = load_local_recording(&state, &session_id).await?;

    if !answer_from_local_aggregate(&state, &session_id, &local).await {
        if let Some(route) = route_for_session(&state, &route_tenant, &session_id).await {
            if let Some(resp) = try_delegate_recording(
                &state,
                &route_tenant,
                &session_id,
                &route,
                RecordingRpc::Seek(&request),
                policy,
            )
            .await?
            {
                return Ok(resp);
            }
        }
    }

    match local {
        LocalRecording::Held(rec) => {
            Ok(Json(build_seek_response(session_id, &rec, &request, policy)?).into_response())
        }
        LocalRecording::NotHeld => Err(recording_not_held(&session_id)),
    }
}

/// Build the history-range response from a replayed recording and query.
fn build_history_response(
    session_id: String,
    rec: &ReplayedRecording,
    query: &RecordingHistoryQuery,
) -> RecordingHistoryResponse {
    let from_byte = query.from.unwrap_or(0);
    let to_byte = query.to.unwrap_or(rec.total_bytes);
    let events = collect_history_events(rec, query);

    RecordingHistoryResponse {
        session_id,
        from_byte,
        to_byte,
        events,
    }
}

/// `GET /api/v1/sessions/{id}/recording/history` — a bounded AHR event range
/// so a follower can extend its scrollback on demand. Delegates to the
/// session's executor under the M15 freshness policy (see [`recording_moments`]).
///
/// **Owner-only** (redaction S3): unlike `recording/moments` and
/// `recording/seek`, this endpoint has **no** `?st=` grant path. It returns the
/// raw `data_base64` PTY byte stream, which is not reliably scrubbable at the
/// byte level, so an external share token must never reach it — it stays
/// `require_tenant_session`-only (owner tenant, policy None). The
/// `session_sharing_redaction_honesty` guard locks this in.
pub async fn recording_history(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    Query(query): Query<RecordingHistoryQuery>,
) -> ServerResult<Response> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let local = load_local_recording(&state, &session_id).await?;

    if !answer_from_local_aggregate(&state, &session_id, &local).await {
        if let Some(route) = route_for_session(&state, &tenant_ctx, &session_id).await {
            // History is owner-only (no `st` path — see the handler doc); it never
            // redacts, so it delegates under `RedactionPolicy::None`.
            if let Some(resp) = try_delegate_recording(
                &state,
                &tenant_ctx,
                &session_id,
                &route,
                RecordingRpc::History(&query),
                RedactionPolicy::None,
            )
            .await?
            {
                return Ok(resp);
            }
        }
    }

    match local {
        LocalRecording::Held(rec) => {
            Ok(Json(build_history_response(session_id, &rec, &query)).into_response())
        }
        LocalRecording::NotHeld => Err(recording_not_held(&session_id)),
    }
}

// =============================================================================
// M15 — shared render helpers + executor delegation
// =============================================================================

/// Session-Sharing M15 public render entry points. The executor's daemon calls
/// these when the front-door server delegates a recording RPC (so the delegated
/// call re-enters the SAME M13 read+replay+render code that the local fast path
/// uses — one implementation, on whichever node holds the recording). `Ok(None)`
/// means the recording is not held under `recordings_dir`.
pub fn render_moment_index_from_dir(
    recordings_dir: &Path,
    session_id: &str,
) -> ServerResult<Option<RecordingMomentIndexResponse>> {
    match load_recording_from_dir(recordings_dir, session_id)? {
        // The executor renders the raw (owner) body; the delegating front door
        // applies any external redaction on relay (see `relay_recording_body`).
        LocalRecording::Held(rec) => Ok(Some(build_moment_index(
            session_id.to_string(),
            &rec,
            RedactionPolicy::None,
        ))),
        LocalRecording::NotHeld => Ok(None),
    }
}

/// See [`render_moment_index_from_dir`]. Renders the seek-at-moment response.
pub fn render_seek_from_dir(
    recordings_dir: &Path,
    session_id: &str,
    request: &RecordingSeekRequest,
) -> ServerResult<Option<RecordingSeekResponse>> {
    match load_recording_from_dir(recordings_dir, session_id)? {
        LocalRecording::Held(rec) => Ok(Some(build_seek_response(
            session_id.to_string(),
            &rec,
            request,
            RedactionPolicy::None,
        )?)),
        LocalRecording::NotHeld => Ok(None),
    }
}

/// See [`render_moment_index_from_dir`]. Renders the bounded history range.
pub fn render_history_from_dir(
    recordings_dir: &Path,
    session_id: &str,
    query: &RecordingHistoryQuery,
) -> ServerResult<Option<RecordingHistoryResponse>> {
    match load_recording_from_dir(recordings_dir, session_id)? {
        LocalRecording::Held(rec) => Ok(Some(build_history_response(
            session_id.to_string(),
            &rec,
            query,
        ))),
        LocalRecording::NotHeld => Ok(None),
    }
}

// -----------------------------------------------------------------------------
// Path-based render entry points (Session-Sharing M15 executor-side render).
//
// The executor's in-VM daemon holds its recording under a DIFFERENT filename
// than the front door (`events.ahr`, not `recording.ahr`), so it cannot use the
// `*_from_dir` wrappers (which hardcode `recording.ahr`). These variants take
// the recording file path directly and re-enter the SAME read+replay+render
// code, so a delegated executor-side call renders identically to the front
// door's local fast path. `Ok(None)` means the file does not exist.
// -----------------------------------------------------------------------------

/// See [`render_moment_index_from_dir`]. Renders the moment index from an
/// explicit recording file path (the executor's on-disk `events.ahr`).
pub fn render_moment_index_from_file(
    recording_path: &Path,
    session_id: &str,
) -> ServerResult<Option<RecordingMomentIndexResponse>> {
    match load_recording_from_path(recording_path)? {
        LocalRecording::Held(rec) => Ok(Some(build_moment_index(
            session_id.to_string(),
            &rec,
            RedactionPolicy::None,
        ))),
        LocalRecording::NotHeld => Ok(None),
    }
}

/// See [`render_moment_index_from_file`]. Renders the seek-at-moment response.
pub fn render_seek_from_file(
    recording_path: &Path,
    session_id: &str,
    request: &RecordingSeekRequest,
) -> ServerResult<Option<RecordingSeekResponse>> {
    match load_recording_from_path(recording_path)? {
        LocalRecording::Held(rec) => Ok(Some(build_seek_response(
            session_id.to_string(),
            &rec,
            request,
            RedactionPolicy::None,
        )?)),
        LocalRecording::NotHeld => Ok(None),
    }
}

/// See [`render_moment_index_from_file`]. Renders the bounded history range.
pub fn render_history_from_file(
    recording_path: &Path,
    session_id: &str,
    query: &RecordingHistoryQuery,
) -> ServerResult<Option<RecordingHistoryResponse>> {
    match load_recording_from_path(recording_path)? {
        LocalRecording::Held(rec) => Ok(Some(build_history_response(
            session_id.to_string(),
            &rec,
            query,
        ))),
        LocalRecording::NotHeld => Ok(None),
    }
}

/// Which recording RPC to delegate. Seek/History borrow the decoded request so
/// the front door forwards exactly what the follower asked for.
enum RecordingRpc<'a> {
    Moments,
    Seek(&'a RecordingSeekRequest),
    History(&'a RecordingHistoryQuery),
}

impl RecordingRpc<'_> {
    fn method(&self) -> &'static str {
        match self {
            RecordingRpc::Moments => "get_recording_moments",
            RecordingRpc::Seek(_) => "recording_seek",
            RecordingRpc::History(_) => "get_recording_history",
        }
    }
}

/// M15 freshness policy predicate: answer from the local aggregate only when
/// this server **holds** the recording AND it is **finalized** (the recorder
/// has sealed it, so there is no newer live tail on the executor). A not-held
/// or still-live/unfinalized recording must be answered by the executor —
/// otherwise a follower could see a stale/partial view from a lagging local
/// aggregate. The finalized flag is the authoritative
/// `recordings_index.finalized` marker (Session-Sharing M4/M13).
async fn answer_from_local_aggregate(
    state: &AppState,
    session_id: &str,
    local: &LocalRecording,
) -> bool {
    if !matches!(local, LocalRecording::Held(_)) {
        return false;
    }
    recording_finalized_locally(state, session_id).await
}

/// True when this server's `recordings_index` marks the session's recording
/// finalized. A missing row (never registered / still streaming) is treated as
/// not finalized, so the front door defers to the executor's live tail.
async fn recording_finalized_locally(state: &AppState, session_id: &str) -> bool {
    match RecordingsIndexStore::new(state.db.pool()).get(session_id).await {
        Ok(Some(record)) => record.finalized,
        Ok(None) => false,
        Err(err) => {
            tracing::warn!(
                component = "recording-rpc",
                session_id = %session_id,
                error = %err,
                "failed to read recordings_index finalized flag; treating as not finalized"
            );
            false
        }
    }
}

/// Resolve the session's executor route through the optional router.
/// Every caller has already authorized the session under `tenant_ctx`.
/// Metadata-free static routes therefore retain their legacy test/local
/// behavior, while a known foreign binding and hosted durable request routes
/// remain fail-closed.
async fn route_for_session(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> Option<ExecutorRoute> {
    let router = state.executor_session_router.as_ref()?;
    if let Some(route) = router.route_session_for_tenant(tenant_ctx, session_id).await {
        return Some(route);
    }
    if router.route_tenant_id(session_id).await.is_some() {
        return None;
    }
    router.route_session(session_id).await
}

/// Delegate a recording RPC to the session's executor and relay the rendered
/// response — the exact dispatch shape used by
/// [`crate::handlers::sessions::get_session_diff`]: presence-gated activation,
/// [`resolve_executor_dispatch`], the typed pull-RPC client, and
/// [`map_pull_error`] / [`executor_unreachable_response`] for the error paths.
///
/// Returns `Ok(None)` when the route resolves to `Local` (the router has no
/// remote opinion) so the caller falls through to the local codepath.
async fn try_delegate_recording(
    state: &AppState,
    route_tenant: &TenantContext,
    session_id: &str,
    route: &ExecutorRoute,
    rpc: RecordingRpc<'_>,
    policy: RedactionPolicy,
) -> ServerResult<Option<Response>> {
    use crate::executor_routing::{current_presence, ensure_executor_available};
    // The presence of the route tenant's executor: another organization's
    // executor under the same id never decides this route's reachability.
    let scope = crate::executor_presence::PresenceScope::for_request(
        state.config.deployment_mode,
        route_tenant.org_id().as_str(),
    );

    let executor_id_for_presence = match route {
        ExecutorRoute::Executor { executor_id, .. } => Some(executor_id.clone()),
        ExecutorRoute::Local => None,
    };

    // LR1: materialize a socket-activated executor and wait for presence before
    // dispatching, exactly as the diff path does.
    if let Some(id) = executor_id_for_presence.as_deref() {
        let current = current_presence(state.executor_presence.as_ref(), id, &scope).await;
        let needs_activation = !matches!(
            current,
            Some(
                crate::executor_presence::ExecutorPresence::Available
                    | crate::executor_presence::ExecutorPresence::Degraded
            )
        );
        if needs_activation {
            if let Err(tag) = ensure_executor_available(
                state.executor_presence.as_ref(),
                state.executor_activator.as_ref(),
                id,
                &scope,
                state.executor_activation_wait,
            )
            .await
            {
                return Ok(Some(executor_unreachable_response(id, tag)));
            }
        }
    }

    let presence = match executor_id_for_presence.as_deref() {
        Some(id) => current_presence(state.executor_presence.as_ref(), id, &scope).await,
        None => None,
    };

    let method = rpc.method();
    match resolve_executor_dispatch(route, presence.as_ref()) {
        DispatchDecision::LocalFallback => Ok(None),
        DispatchDecision::Unreachable {
            executor_id,
            presence,
        } => Ok(Some(executor_unreachable_response(&executor_id, presence))),
        DispatchDecision::Dispatch {
            executor_id,
            executor_session_id,
            client,
        } => {
            let payload = match rpc {
                RecordingRpc::Moments => client.recording_moments(executor_session_id).await,
                RecordingRpc::Seek(request) => {
                    // External seek is GRID-ONLY (redaction S3): never let a
                    // redacting relay ask the executor to render raw PTY byte
                    // events. Force `include_events=false` in the forwarded
                    // request so the executor omits them at the source; the
                    // relay additionally strips any `events` key defensively
                    // (see `relay_recording_body`). Owner (None) is unchanged.
                    let forwarded: Cow<'_, RecordingSeekRequest> = if policy_redacts(policy) {
                        let mut req = request.clone();
                        req.include_events = Some(false);
                        Cow::Owned(req)
                    } else {
                        Cow::Borrowed(request)
                    };
                    let request_json = serde_json::to_string(forwarded.as_ref()).map_err(|e| {
                        ServerError::Internal(format!("failed to encode seek request: {e}"))
                    })?;
                    client.recording_seek(executor_session_id, request_json).await
                }
                RecordingRpc::History(query) => {
                    let query_json = serde_json::to_string(query).map_err(|e| {
                        ServerError::Internal(format!("failed to encode history query: {e}"))
                    })?;
                    client.recording_history(executor_session_id, query_json).await
                }
            }
            .map_err(|e| map_pull_error(method, &executor_id, e))?;

            Ok(Some(relay_recording_body(
                session_id,
                method,
                &executor_id,
                payload,
                policy,
            )?))
        }
    }
}

/// Relay the executor-rendered recording body verbatim, rewriting only the
/// top-level `session_id` to the REST-facing id (so parent-recording aliases
/// stay keyed by the URL id, exactly like `get_session_diff`).
fn relay_recording_body(
    session_id: &str,
    method: &'static str,
    executor_id: &str,
    payload: ah_executor_control_proto::RecordingRpcPayload,
    policy: RedactionPolicy,
) -> ServerResult<Response> {
    let mut body: serde_json::Value = serde_json::from_str(&payload.body_json).map_err(|e| {
        ServerError::Internal(format!(
            "executor {executor_id} returned an undecodable {method} body: {e}"
        ))
    })?;
    // The executor renders the raw owner body; apply any external redaction here
    // (server-side, un-downgradable) so a delegated moments/seek response is
    // scrubbed on the same seam as the local fast path. `None` is a no-op.
    redact_value(&mut body, policy);
    if let Some(obj) = body.as_object_mut() {
        // External seek is GRID-ONLY (redaction S3). `redact_value` scrubs JSON
        // string leaves by regex but CANNOT scrub a base64 PTY blob, so raw byte
        // events must never leave here under a redacting policy. We already force
        // `include_events=false` in the forwarded request (see
        // `try_delegate_recording`); this is the belt-and-suspenders guarantee —
        // defensively drop any `events` key so no `data_base64` reaches an
        // external caller even if the executor were to include them.
        if policy_redacts(policy) {
            obj.remove("events");
        }
        obj.insert(
            "sessionId".to_string(),
            serde_json::Value::String(session_id.to_string()),
        );
    }
    Ok(Json(body).into_response())
}

/// Collect the minimal `Data`/`Resize` events needed to render the state at a
/// seek stop point — i.e. the range `[start, stop)`.
fn collect_seek_events(
    rec: &ReplayedRecording,
    stop: &Stop,
    policy: RedactionPolicy,
) -> Vec<RecordingHistoryEvent> {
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
                    if matches!(event, AhrEvent::Snapshot(_)) {
                        continue;
                    }
                    break;
                }
            }
            Stop::End => {}
        }
        if let Some(history) = history_event(event) {
            out.push(history);
        }
    }
    // Scrub the event range for an external policy (no-op for the owner path).
    redact_history_events(&mut out, policy);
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

// =============================================================================
// Terminal keyframes (TDP-AREQ7: the timeline scrubs the TUI)
// =============================================================================

/// Query of `GET /api/v1/sessions/{id}/recording/keyframes`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingKeyframesQuery {
    /// The moment to show (Unix ms).
    pub at: Option<u64>,
    /// Keyframe indices the client holds already: their screen is left out.
    pub have: Option<String>,
}

/// One keyframe as the client receives it.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingKeyframeDto {
    pub index: usize,
    pub t_ms: u64,
    pub byte_off: u64,
    pub cols: u16,
    pub rows: u16,
    /// The bytes that repaint the screen on a reset terminal; absent when the
    /// client said it has this keyframe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen: Option<String>,
}

/// PTY output or a resize after the keyframe.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum RecordingOutputDto {
    Data {
        t_ms: u64,
        byte_off: u64,
        data_base64: String,
    },
    Resize {
        t_ms: u64,
        cols: u16,
        rows: u16,
    },
}

/// Response of `GET /api/v1/sessions/{id}/recording/keyframes`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingKeyframesResponse {
    pub session_id: String,
    pub interval_ms: u64,
    pub interval_bytes: u64,
    /// How many keyframes the recording has.
    pub count: usize,
    /// Every keyframe's time (Unix ms), in order: the client picks the nearest
    /// one before a moment and asks only for what it lacks.
    pub times_ms: Vec<u64>,
    /// The keyframe at or before `at` (absent without `at`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyframe: Option<RecordingKeyframeDto>,
    /// The output from the keyframe up to `at`.
    pub output: Vec<RecordingOutputDto>,
}

/// A recording's keyframe index, built once and kept while the file is
/// unchanged; a recording that grew (a live session) is extended from its last
/// indexed block.
struct KeyframeState {
    len: u64,
    modified: Option<std::time::SystemTime>,
    builder: ah_recorder::keyframes::KeyframeBuilder,
    /// The AHR blocks (unsealed recordings): a seek decodes from the one that
    /// holds its keyframe.
    blocks: Option<Vec<ah_recorder::keyframes::BlockIndexEntry>>,
    /// Where the next block to index starts (after the last complete block).
    next_block_off: u64,
    /// The PTY events, kept only when the blocks cannot be read (a sealed recording).
    events: Option<Vec<AhrEvent>>,
    /// How many times the index was extended rather than built.
    extensions: u32,
}

impl KeyframeState {
    /// The bytes the entry holds, for the cache's budget.
    fn approx_bytes(&self) -> usize {
        self.builder.approx_bytes()
            + self.blocks.as_ref().map_or(0, |blocks| blocks.len() * 24)
            + self.events.as_ref().map_or(0, |events| {
                events
                    .iter()
                    .map(|event| match event {
                        AhrEvent::Data { data, .. } => data.len() + 32,
                        _ => 32,
                    })
                    .sum()
            })
    }

    /// Builds the index of the recording at `path` (one pass). An unsealed
    /// recording is read block by block up to its last complete block, so a
    /// block still being written is left for the next request.
    fn build(path: &Path, len: u64, modified: Option<std::time::SystemTime>) -> ServerResult<Self> {
        let failed = |e: std::io::Error| {
            ServerError::Internal(format!(
                "failed to replay recording {}: {e}",
                path.display()
            ))
        };
        let unsealed = std::fs::File::open(path)
            .ok()
            .and_then(|file| {
                ah_recorder::keyframes::read_blocks_from(std::io::BufReader::new(file), 0).ok()
            })
            .filter(|(blocks, ..)| !blocks.is_empty());
        let (replay, blocks, next_block_off) = match unsealed {
            Some((blocks, events, next)) => (
                ah_recorder::replay_ahr_events(events).map_err(failed)?,
                Some(blocks),
                next,
            ),
            None => (replay_ahr_file(path).map_err(failed)?, None, len),
        };
        let mut builder = ah_recorder::keyframes::KeyframeBuilder::new(
            replay.initial_cols,
            replay.initial_rows,
            ah_recorder::keyframes::KEYFRAME_INTERVAL_NS,
            ah_recorder::keyframes::KEYFRAME_INTERVAL_BYTES,
        );
        builder.feed(&replay.events);
        let events = blocks.is_none().then(|| {
            replay
                .events
                .into_iter()
                .filter(|event| matches!(event, AhrEvent::Data { .. } | AhrEvent::Resize { .. }))
                .collect()
        });
        Ok(Self {
            len,
            modified,
            builder,
            blocks,
            next_block_off,
            events,
            extensions: 0,
        })
    }

    /// Extends the index with the blocks written since it was last read.
    /// Returns false when it cannot (a sealed recording, or one that shrank),
    /// and the caller builds it again.
    fn extend(&mut self, path: &Path, len: u64, modified: Option<std::time::SystemTime>) -> bool {
        let Some(blocks) = self.blocks.as_mut() else {
            return false;
        };
        if len < self.next_block_off {
            return false;
        }
        let Ok(file) = std::fs::File::open(path) else {
            return false;
        };
        // Only complete blocks are read; one still being written is read
        // again on the next request.
        let Ok((new_blocks, events, next)) = ah_recorder::keyframes::read_blocks_from(
            std::io::BufReader::new(file),
            self.next_block_off,
        ) else {
            return false;
        };
        blocks.extend(new_blocks);
        self.builder.feed(&events);
        self.next_block_off = next;
        self.len = len;
        self.modified = modified;
        self.extensions += 1;
        true
    }
}

struct KeyframeCacheEntry {
    state: std::sync::Mutex<KeyframeState>,
}

/// The keyframe indexes the server keeps, least recently used first, bounded
/// by the bytes they hold.
#[derive(Default)]
struct KeyframeCache {
    entries: Vec<(
        std::path::PathBuf,
        std::sync::Arc<KeyframeCacheEntry>,
        usize,
    )>,
}

/// The keyframe cache's budget.
const KEYFRAME_CACHE_BYTES: usize = 256 * 1024 * 1024;

impl KeyframeCache {
    /// The entry of `path`, now the most recently used.
    fn touch(&mut self, path: &Path) -> Option<std::sync::Arc<KeyframeCacheEntry>> {
        let at = self.entries.iter().position(|(p, ..)| p == path)?;
        let item = self.entries.remove(at);
        let entry = item.1.clone();
        self.entries.push(item);
        Some(entry)
    }

    /// Records `path`'s entry at `bytes` and evicts the least recently used
    /// entries past the budget (never the one just recorded).
    fn record(
        &mut self,
        path: &Path,
        entry: std::sync::Arc<KeyframeCacheEntry>,
        bytes: usize,
        budget: usize,
    ) {
        self.entries.retain(|(p, ..)| p != path);
        self.entries.push((path.to_path_buf(), entry, bytes));
        let mut total: usize = self.entries.iter().map(|(.., b)| b).sum();
        while total > budget && self.entries.len() > 1 {
            let (.., evicted) = self.entries.remove(0);
            total -= evicted;
        }
    }

    #[cfg(test)]
    fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(.., b)| b).sum()
    }
}

static KEYFRAME_CACHE: std::sync::LazyLock<std::sync::Mutex<KeyframeCache>> =
    std::sync::LazyLock::new(Default::default);

/// The keyframe index of the recording at `path`: from the cache when the
/// file is unchanged, extended when it grew, else built (one pass) and cached.
fn keyframe_index_for(path: &Path) -> ServerResult<std::sync::Arc<KeyframeCacheEntry>> {
    keyframe_index_in(&KEYFRAME_CACHE, path, KEYFRAME_CACHE_BYTES)
}

fn keyframe_index_in(
    cache: &std::sync::Mutex<KeyframeCache>,
    path: &Path,
    budget: usize,
) -> ServerResult<std::sync::Arc<KeyframeCacheEntry>> {
    let meta = std::fs::metadata(path)
        .map_err(|e| ServerError::Internal(format!("recording {}: {e}", path.display())))?;
    let (len, modified) = (meta.len(), meta.modified().ok());
    let cached = cache.lock().ok().and_then(|mut cache| cache.touch(path));
    if let Some(entry) = cached {
        let bytes = {
            let mut state = entry
                .state
                .lock()
                .map_err(|_| ServerError::Internal("keyframe cache poisoned".into()))?;
            let fresh = state.len == len && state.modified == modified;
            if !fresh && !state.extend(path, len, modified) {
                *state = KeyframeState::build(path, len, modified)?;
            }
            state.approx_bytes()
        };
        if let Ok(mut cache) = cache.lock() {
            cache.record(path, entry.clone(), bytes, budget);
        }
        return Ok(entry);
    }
    let state = KeyframeState::build(path, len, modified)?;
    let bytes = state.approx_bytes();
    let entry = std::sync::Arc::new(KeyframeCacheEntry {
        state: std::sync::Mutex::new(state),
    });
    if let Ok(mut cache) = cache.lock() {
        cache.record(path, entry.clone(), bytes, budget);
    }
    Ok(entry)
}

/// The keyframe at or before `at_ms` and the output from it up to `at_ms`.
pub fn render_keyframes_from_file(
    path: &Path,
    session_id: &str,
    query: &RecordingKeyframesQuery,
) -> ServerResult<RecordingKeyframesResponse> {
    let entry = keyframe_index_for(path)?;
    let state = entry
        .state
        .lock()
        .map_err(|_| ServerError::Internal("keyframe cache poisoned".into()))?;
    let index = state.builder.index();
    let ms = |ns: u64| ns / 1_000_000;
    let mut response = RecordingKeyframesResponse {
        session_id: session_id.to_string(),
        interval_ms: ms(index.interval_ns),
        interval_bytes: index.interval_bytes,
        count: index.keyframes.len(),
        times_ms: index.keyframes.iter().map(|k| ms(k.ts_ns)).collect(),
        keyframe: None,
        output: Vec::new(),
    };
    let Some(at_ms) = query.at else {
        return Ok(response);
    };
    let until_ns = at_ms.saturating_mul(1_000_000).saturating_add(999_999);
    let Some(keyframe) = index.at(until_ns) else {
        return Ok(response);
    };
    let have: Vec<usize> = query
        .have
        .as_deref()
        .unwrap_or("")
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    let output = match (&state.blocks, &state.events) {
        (Some(blocks), _) => {
            let file = std::fs::File::open(path)
                .map_err(|e| ServerError::Internal(format!("recording {}: {e}", path.display())))?;
            ah_recorder::keyframes::read_output_between(
                std::io::BufReader::new(file),
                blocks,
                keyframe.byte_off,
                until_ns,
            )
            .map_err(|e| ServerError::Internal(format!("recording {}: {e}", path.display())))?
        }
        (None, Some(events)) => events
            .iter()
            .filter(|event| match event {
                AhrEvent::Data {
                    ts_ns,
                    start_byte_off,
                    data,
                } => *ts_ns <= until_ns && start_byte_off + data.len() as u64 > keyframe.byte_off,
                AhrEvent::Resize { ts_ns, .. } => *ts_ns >= keyframe.ts_ns && *ts_ns <= until_ns,
                _ => false,
            })
            .cloned()
            .collect(),
        (None, None) => Vec::new(),
    };
    response.output = output
        .into_iter()
        .filter_map(|event| match event {
            AhrEvent::Data {
                ts_ns,
                start_byte_off,
                data,
            } => {
                // Only the bytes from the keyframe on.
                let skip = keyframe.byte_off.saturating_sub(start_byte_off) as usize;
                let rest = data.get(skip.min(data.len())..).unwrap_or_default();
                (!rest.is_empty()).then(|| RecordingOutputDto::Data {
                    t_ms: ms(ts_ns),
                    byte_off: start_byte_off.max(keyframe.byte_off),
                    data_base64: B64.encode(rest),
                })
            }
            AhrEvent::Resize { ts_ns, cols, rows } if ts_ns >= keyframe.ts_ns => {
                Some(RecordingOutputDto::Resize {
                    t_ms: ms(ts_ns),
                    cols,
                    rows,
                })
            }
            _ => None,
        })
        .collect();
    response.keyframe = Some(RecordingKeyframeDto {
        index: keyframe.index,
        t_ms: ms(keyframe.ts_ns),
        byte_off: keyframe.byte_off,
        cols: keyframe.cols,
        rows: keyframe.rows,
        screen: (!have.contains(&keyframe.index)).then(|| keyframe.screen.clone()),
    });
    Ok(response)
}

/// `GET /api/v1/sessions/{id}/recording/keyframes?at=<ms>&have=<i,j>` — the
/// terminal at a moment, for the activity strip's scrub (TDP-AREQ7): the
/// nearest keyframe before it and the output after it. The keyframe index is
/// built once per recording and cached; the output is decoded from the AHR
/// block that holds the keyframe.
///
/// **Owner-only**, as `recording/history`: it returns raw PTY bytes, which an
/// external share token must never reach. Served from the recording this
/// server holds; a recording held by an executor is not delegated (yet).
pub async fn recording_keyframes(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
    Query(query): Query<RecordingKeyframesQuery>,
) -> ServerResult<Response> {
    require_tenant_session_row(&state, &tenant_ctx, &session_id).await?;
    let Some(path) = session_recording_on(&state, &session_id)? else {
        return Err(recording_not_held(&session_id));
    };
    let response =
        tokio::task::spawn_blocking(move || render_keyframes_from_file(&path, &session_id, &query))
            .await
            .map_err(|e| ServerError::Internal(format!("keyframes task: {e}")))??;
    Ok(Json(response).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_recorder::{AhrSnapshot, replay_ahr_events};

    /// A recording of `seconds` of output, a line every 100 ms, in blocks of
    /// about 4 KB (the recorder's own block bound is larger; smaller blocks
    /// make the seek's block choice visible).
    fn line_recording(dir: &Path, seconds: u64) -> std::path::PathBuf {
        use ah_recorder::format::{RecData, RecResize, Record};
        use ah_recorder::writer::{AhrWriter, WriterConfig};
        let path = dir.join("rec.ahr");
        let start = 1_795_000_000_000_000_000u64;
        let mut writer =
            AhrWriter::create(&path, WriterConfig::default().with_max_block_size(4096)).unwrap();
        writer.append_record(Record::Resize(RecResize::new(start, 80, 24))).unwrap();
        let mut off = 0u64;
        for i in 0..seconds * 10 {
            let line = format!("\x1b[32mline {i:06}\x1b[0m output of a long session\r\n");
            writer
                .append_record(Record::Data(RecData::new(
                    start + 1_000_000 + i * 100_000_000,
                    off,
                    line.as_bytes().to_vec(),
                )))
                .unwrap();
            off += line.len() as u64;
        }
        writer.finalize().unwrap();
        path
    }

    fn screen_at(response: &RecordingKeyframesResponse, screen: &str) -> String {
        let keyframe = response.keyframe.as_ref().unwrap();
        let mut parser = vt100::Parser::new(keyframe.rows, keyframe.cols, 0);
        parser.process(screen.as_bytes());
        for output in &response.output {
            if let RecordingOutputDto::Data { data_base64, .. } = output {
                parser.process(&B64.decode(data_base64).unwrap());
            }
        }
        parser.screen().contents()
    }

    #[test]
    fn tdp_areq7_a_growing_recording_extends_its_keyframe_index_from_the_last_block() {
        let dir = tempfile::tempdir().unwrap();
        let full = line_recording(dir.path(), 120);
        let bytes = std::fs::read(&full).unwrap();
        let blocks = ah_recorder::keyframes::index_blocks(std::io::Cursor::new(&bytes)).unwrap();
        assert!(blocks.len() > 8);
        let growing = dir.path().join("growing.ahr");
        let cache = std::sync::Mutex::new(KeyframeCache::default());
        // Mid-write: a third of the blocks and part of the next one.
        let third = blocks.len() / 3;
        let cut = (blocks[third].file_off + blocks[third + 1].file_off) / 2;
        std::fs::write(&growing, &bytes[..cut as usize]).unwrap();
        let entry = keyframe_index_in(&cache, &growing, usize::MAX).unwrap();
        let early = entry.state.lock().unwrap().builder.index().keyframes.len();
        assert_eq!(
            entry.state.lock().unwrap().next_block_off,
            blocks[third].file_off
        );
        // The rest arrives: the index grows from the last complete block.
        std::fs::write(&growing, &bytes).unwrap();
        let entry = keyframe_index_in(&cache, &growing, usize::MAX).unwrap();
        let state = entry.state.lock().unwrap();
        assert_eq!(state.extensions, 1);
        assert!(state.builder.index().keyframes.len() > early);
        let whole = KeyframeState::build(&full, bytes.len() as u64, None).unwrap();
        assert_eq!(state.builder.index(), whole.builder.index());
        assert_eq!(state.blocks, whole.blocks);
    }

    #[test]
    fn tdp_areq7_the_keyframe_cache_evicts_the_least_recently_used_past_its_budget() {
        let dirs: Vec<_> = (0..3).map(|_| tempfile::tempdir().unwrap()).collect();
        let paths: Vec<_> = dirs.iter().map(|dir| line_recording(dir.path(), 30)).collect();
        let cache = std::sync::Mutex::new(KeyframeCache::default());
        keyframe_index_in(&cache, &paths[0], usize::MAX).unwrap();
        let one = cache.lock().unwrap().total_bytes();
        assert!(one > 0);
        // A budget for two: the third evicts the least recently used.
        let budget = one * 2 + one / 2;
        keyframe_index_in(&cache, &paths[1], budget).unwrap();
        keyframe_index_in(&cache, &paths[0], budget).unwrap();
        keyframe_index_in(&cache, &paths[2], budget).unwrap();
        let kept: Vec<_> =
            cache.lock().unwrap().entries.iter().map(|(path, ..)| path.clone()).collect();
        assert_eq!(kept, vec![paths[0].clone(), paths[2].clone()]);
        assert!(cache.lock().unwrap().total_bytes() <= budget);
    }

    #[test]
    fn tdp_areq7_the_terminal_at_a_moment_is_its_keyframe_and_the_output_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = line_recording(dir.path(), 120);
        let start_ms = 1_795_000_000_000u64;
        // 61.25 s in: lines 0..=612 are written (line i at 1 ms + 100 ms * i).
        let at = start_ms + 61_250;
        let query = RecordingKeyframesQuery {
            at: Some(at),
            have: None,
        };
        let response = render_keyframes_from_file(&path, "s", &query).unwrap();
        assert_eq!(response.count, 60);
        let keyframe = response.keyframe.as_ref().unwrap();
        assert_eq!(keyframe.t_ms, start_ms + 60_001);
        let screen = keyframe.screen.clone().unwrap();
        let contents = screen_at(&response, &screen);
        assert!(contents.contains("line 000612"), "{contents}");
        assert!(!contents.contains("line 000613"), "{contents}");
        // A client that has the keyframe gets the output only.
        let again = render_keyframes_from_file(
            &path,
            "s",
            &RecordingKeyframesQuery {
                at: Some(at),
                have: Some(format!("{}", keyframe.index)),
            },
        )
        .unwrap();
        assert!(again.keyframe.unwrap().screen.is_none());
        assert_eq!(again.output.len(), response.output.len());
    }

    /// TDP-AREQ7's budget, the server's share: a hover preview on a one-hour
    /// recording. The index is built once (the first call); each seek then
    /// decodes only the block holding its keyframe. Prints the measurement.
    #[test]
    fn tdp_areq7_a_seek_in_a_one_hour_recording_is_fast() {
        let dir = tempfile::tempdir().unwrap();
        let path = line_recording(dir.path(), 3600);
        let start_ms = 1_795_000_000_000u64;
        let build = std::time::Instant::now();
        let first =
            render_keyframes_from_file(&path, "s", &RecordingKeyframesQuery::default()).unwrap();
        let build_ms = build.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(first.count, 1800);
        let mut samples = Vec::new();
        for i in 0..200u64 {
            let at = start_ms + (i * 17_929) % 3_600_000;
            let started = std::time::Instant::now();
            let response = render_keyframes_from_file(
                &path,
                "s",
                &RecordingKeyframesQuery {
                    at: Some(at),
                    have: None,
                },
            )
            .unwrap();
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
            assert!(response.keyframe.is_some());
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p95 = samples[samples.len() * 95 / 100];
        {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stdout(),
                "keyframe index of a one-hour recording: built in {build_ms:.1} ms; seek p95 {p95:.2} ms"
            );
        }
        assert!(p95 < 50.0, "seek p95 {p95} ms");
    }

    fn write_recording(root: &Path, session_id: &str) -> std::path::PathBuf {
        let path = root.join(session_id).join(ah_core::SESSION_RECORDING_AHR_FILE_NAME);
        std::fs::create_dir_all(path.parent().expect("a session directory")).expect("mkdir");
        std::fs::write(&path, b"recording").expect("write");
        path
    }

    #[test]
    fn a_local_sessions_recording_is_found_where_its_recorder_wrote_it() {
        // The daemon keeps `events.ahr` in its own `--recordings-dir`; the
        // session's recorder wrote `recording.ahr` under AH_HOME/recordings.
        let daemon = tempfile::tempdir().expect("tempdir");
        let local = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(daemon.path().join("s-local")).expect("mkdir");
        let written = write_recording(local.path(), "s-local");
        assert_eq!(
            session_recording_ahr(Some(daemon.path()), Some(local.path()), "s-local")
                .expect("resolves"),
            Some(written)
        );
    }

    #[test]
    fn the_recording_this_server_holds_comes_first() {
        let daemon = tempfile::tempdir().expect("tempdir");
        let local = tempfile::tempdir().expect("tempdir");
        let held = write_recording(daemon.path(), "s-both");
        write_recording(local.path(), "s-both");
        assert_eq!(
            session_recording_ahr(Some(daemon.path()), Some(local.path()), "s-both")
                .expect("resolves"),
            Some(held)
        );
    }

    #[test]
    fn no_recording_anywhere_is_none_and_an_unsafe_id_is_refused() {
        let daemon = tempfile::tempdir().expect("tempdir");
        let local = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            session_recording_ahr(Some(daemon.path()), Some(local.path()), "s-none")
                .expect("resolves"),
            None
        );
        assert_eq!(
            session_recording_ahr(None, None, "s-none").expect("resolves"),
            None
        );
        assert!(session_recording_ahr(None, Some(local.path()), "../escape").is_err());
    }

    fn write_test_log(test_name: &str, contents: &str) -> std::path::PathBuf {
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("ah-rest-server crate must be inside the workspace");
        let dir = workspace_root.join("target").join("test-logs").join("ah-rest-recording-rpc");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        std::fs::write(&path, contents).expect("write test log");
        path
    }

    fn hint(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    /// The grid line holding absolute line `line`, or `None` when the grid
    /// does not hold it: `grid[0]` is absolute line `first_line_index`.
    fn grid_line(seek: &RecordingSeekResponse, line: usize) -> Option<&str> {
        let grid = seek.grid.as_ref()?;
        let offset = line.checked_sub(seek.first_line_index)?;
        grid.get(offset).map(String::as_str)
    }

    /// Past the scrollback cap, a seek's grid still finds each moment's line
    /// by the moment's absolute `terminal_line`, both when seeking the moment
    /// and when seeking the end of the recording: the response's
    /// `first_line_index` is the absolute index of `grid[0]`
    /// (specs/ah-agent-record.md section 7.7).
    #[test]
    fn seek_grid_holds_a_moments_line_past_the_scrollback_cap() {
        const SCROLLBACK: usize = 5;
        const ROWS: u16 = 4;
        const LINES: usize = 30;
        const EARLY_LINE: usize = 2;
        const MOMENT_LINE: usize = 25;

        // One data record of `line N\r\n` lines; each moment is anchored after
        // the text of its line, so its cursor sits on that line. The early
        // moment's line drops off the top before the recording ends.
        let mut stream = Vec::new();
        let mut early_anchor = 0;
        let mut anchor = 0;
        for line in 0..LINES {
            stream.extend_from_slice(format!("line {line}").as_bytes());
            if line == EARLY_LINE {
                early_anchor = stream.len() as u64;
            }
            if line == MOMENT_LINE {
                anchor = stream.len() as u64;
            }
            stream.extend_from_slice(b"\r\n");
        }
        let events = vec![
            AhrEvent::Resize {
                ts_ns: 1,
                cols: 20,
                rows: ROWS,
            },
            AhrEvent::Data {
                ts_ns: 2,
                start_byte_off: 0,
                data: stream,
            },
            AhrEvent::Snapshot(
                AhrSnapshot::new(3)
                    .with_pty_byte_offset(early_anchor)
                    .with_label("before-cap".into()),
            ),
            AhrEvent::Snapshot(
                AhrSnapshot::new(4).with_pty_byte_offset(anchor).with_label("after-cap".into()),
            ),
        ];
        let replay = replay_ahr_events(events).expect("valid replay timeline");
        let rec = replay_recording(replay, SCROLLBACK).expect("replayed recording");
        let log = write_test_log(
            "seek-grid-past-scrollback-cap",
            &format!(
                "replays {LINES} lines with scrollback {SCROLLBACK} and {ROWS} rows; moments: {:?}\n",
                rec.moments
            ),
        );

        assert_eq!(rec.moments.len(), 2, "{}", hint(&log));
        let early = &rec.moments[0].1;
        let moment = &rec.moments[1].1;
        assert_eq!(early.label.as_deref(), Some("before-cap"), "{}", hint(&log));
        assert_eq!(moment.label.as_deref(), Some("after-cap"), "{}", hint(&log));
        assert_eq!(early.terminal_line, EARLY_LINE, "{}", hint(&log));
        assert_eq!(moment.terminal_line, MOMENT_LINE, "{}", hint(&log));
        let expected = format!("line {MOMENT_LINE}");

        let at_moment = build_seek_response(
            "s".into(),
            &rec,
            &RecordingSeekRequest {
                moment_index: Some(moment.index),
                ..RecordingSeekRequest::default()
            },
            RedactionPolicy::None,
        )
        .expect("seek at the moment");
        assert_eq!(
            grid_line(&at_moment, moment.terminal_line).map(str::trim_end),
            Some(expected.as_str()),
            "seeking the moment: grid {:?}; {}",
            at_moment.grid,
            hint(&log)
        );

        let at_end = build_seek_response(
            "s".into(),
            &rec,
            &RecordingSeekRequest::default(),
            RedactionPolicy::None,
        )
        .expect("seek at the end");
        assert_eq!(
            grid_line(&at_end, moment.terminal_line).map(str::trim_end),
            Some(expected.as_str()),
            "seeking the end: grid {:?}; {}",
            at_end.grid,
            hint(&log)
        );

        // Each replay holds SCROLLBACK + ROWS lines, so `grid[0]` is the
        // first of those: lines 0..=25 at the moment (cursor on line 25), and
        // lines 0..=30 at the end (the stream ends with a newline).
        let held = SCROLLBACK + usize::from(ROWS);
        assert_eq!(
            at_moment.first_line_index,
            MOMENT_LINE + 1 - held,
            "{}",
            hint(&log)
        );
        assert_eq!(at_end.first_line_index, LINES + 1 - held, "{}", hint(&log));
        // The early moment keeps its absolute line, which the end's grid no
        // longer holds: a client sees it below `first_line_index`.
        assert!(
            early.terminal_line < at_end.first_line_index,
            "{}",
            hint(&log)
        );
        assert_eq!(
            grid_line(&at_end, early.terminal_line),
            None,
            "a moment whose line dropped off is not in the grid; {}",
            hint(&log)
        );
    }

    /// Full-screen redraws as a TUI agent (Claude Code) draws them: each frame
    /// hides the cursor and rewrites every row of a 197x42 grid by absolute
    /// cursor addressing, with colour; `frames` of them.
    fn redraw_frames(frames: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for frame in 0..frames {
            out.extend_from_slice(b"\x1b[?25l\x1b[H");
            for row in 1..=42 {
                out.extend_from_slice(
                    format!(
                        "\x1b[{row};1H\x1b[2K\x1b[38;5;{}m\u{2502} frame {frame:06} row {row:02} \u{25cf} working on the task\x1b[0m",
                        (frame + row) % 256
                    )
                    .as_bytes(),
                );
            }
            out.extend_from_slice(b"\x1b[?25h");
        }
        out
    }

    /// `count` lines of agent-like output: colored text, a cursor move up and
    /// a line erase each, so the emulator does real work per byte.
    fn busy_output(count: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for line in 0..count {
            out.extend_from_slice(
                format!(
                    "\x1b[1A\x1b[2K\x1b[38;5;{}m● working on step {line}\x1b[0m\r\n",
                    line % 256
                )
                .as_bytes(),
            );
        }
        out
    }

    #[test]
    fn the_moment_replay_stops_at_the_last_snapshot() {
        let data = |ts_ns| AhrEvent::Data {
            ts_ns,
            start_byte_off: 0,
            data: b"x".to_vec(),
        };
        assert_eq!(moment_replay_len(&[]), 0);
        assert_eq!(
            moment_replay_len(&[data(1), data(2)]),
            0,
            "no snapshot: nothing to replay"
        );
        let events = [
            data(1),
            AhrEvent::Snapshot(AhrSnapshot::new(2).with_pty_byte_offset(1)),
            data(3),
            AhrEvent::Snapshot(AhrSnapshot::new(4).with_pty_byte_offset(1)),
            data(5),
            data(6),
        ];
        assert_eq!(
            moment_replay_len(&events),
            4,
            "through the last snapshot, inclusive"
        );
    }

    /// HHP-M2 F11: the recording RPCs replay an unchanged recording once:
    /// a second load shares the first replay; a recording that changed (a
    /// live one grew) is replayed again.
    #[test]
    fn an_unchanged_recording_is_replayed_once() {
        use ah_recorder::format::{RecData, RecResize, Record};
        use ah_recorder::writer::{AhrWriter, WriterConfig};
        let write = |path: &Path, records: u64| {
            let mut writer = AhrWriter::create(path, WriterConfig::default()).expect("AHR writer");
            writer
                .append_record(Record::Resize(RecResize::new(1, 80, 24)))
                .expect("resize record");
            let mut offset = 0u64;
            for ts in 0..records {
                let chunk = format!("line {ts}\r\n").into_bytes();
                let len = chunk.len() as u64;
                writer
                    .append_record(Record::Data(RecData::new(ts + 2, offset, chunk)))
                    .expect("data record");
                offset += len;
            }
            writer.finalize().expect("finalize AHR");
        };
        let replays_of = |path: &Path| {
            REPLAYED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .filter(|replayed| replayed.as_path() == path)
                .count()
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recording.ahr");
        write(&path, 20);

        let LocalRecording::Held(first) = load_recording_from_path_cached(&path).expect("loads")
        else {
            panic!("the recording is held");
        };
        let LocalRecording::Held(second) = load_recording_from_path_cached(&path).expect("loads")
        else {
            panic!("the recording is held");
        };
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "the second load is the first replay"
        );
        assert_eq!(replays_of(&path), 1, "replayed once");

        write(&path, 40);
        let LocalRecording::Held(third) = load_recording_from_path_cached(&path).expect("loads")
        else {
            panic!("the recording is held");
        };
        assert!(
            !std::sync::Arc::ptr_eq(&first, &third),
            "a changed recording is replayed again"
        );
        assert!(third.total_bytes > first.total_bytes);
        assert_eq!(replays_of(&path), 2);

        assert!(matches!(
            load_recording_from_path_cached(&dir.path().join("missing.ahr")).expect("loads"),
            LocalRecording::NotHeld
        ));
    }

    /// TMUX-AREQ2 (`specs/Terminal-Multiplexers/tmux.md`): the moment index
    /// of a long recording answers within a fixed bound. The operator's
    /// report (2026-11-05): `GET .../recording/moments` of a long session
    /// with no snapshot took 3.3-4.1 s to answer `"moments":[]`, and
    /// `ah session view` waited for it before its first paint. Measured here
    /// from the file, as the handler does it: read, decode, index.
    #[test]
    fn tmux_areq2_moments_cost_bounded() {
        use ah_recorder::format::{RecData, RecResize, Record};
        use ah_recorder::writer::{AhrWriter, WriterConfig};

        // At least 4 MB of full-screen redraws, written in recorder-sized
        // records, with no snapshot (an interactive Claude session's shape).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recording.ahr");
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("AHR writer");
        writer
            .append_record(Record::Resize(RecResize::new(1, 197, 42)))
            .expect("resize record");
        let chunk = redraw_frames(2);
        let mut total = 0u64;
        let mut ts = 2u64;
        while total < 4 * 1024 * 1024 {
            writer
                .append_record(Record::Data(RecData::new(ts, total, chunk.clone())))
                .expect("data record");
            total += chunk.len() as u64;
            ts += 1;
        }
        writer.finalize().expect("finalize AHR");

        let started = std::time::Instant::now();
        let LocalRecording::Held(rec) = load_recording_from_path(&path).expect("loads") else {
            panic!("the recording is held");
        };
        let index = build_moment_index("s".into(), &rec, RedactionPolicy::None);
        let took = started.elapsed();
        let log = write_test_log(
            "tmux-areq2-moments-cost-bounded",
            &format!("{total} bytes of output, no snapshot: indexed in {took:?}\n"),
        );
        assert!(index.moments.is_empty(), "{}", hint(&log));
        assert_eq!(index.total_bytes, total, "{}", hint(&log));
        // Replaying the output through the emulator (the old behavior) took
        // 2.8 s here in a debug build on a loaded host, 3-7 s for the
        // operator's 4.4 MB session in a release build; reading and decoding
        // the file takes about 6 ms. The bound leaves a loaded debug-build CI
        // host room on both sides.
        assert!(
            took < std::time::Duration::from_millis(500),
            "indexing took {took:?}; {}",
            hint(&log)
        );
    }

    /// Stopping at the last snapshot changes no moment: output after it is
    /// not where any moment stands.
    #[test]
    fn output_after_the_last_snapshot_changes_no_moment() {
        let before = busy_output(50);
        let anchor = before.len() as u64;
        let events = |tail: &[u8]| {
            vec![
                AhrEvent::Resize {
                    ts_ns: 1,
                    cols: 40,
                    rows: 10,
                },
                AhrEvent::Data {
                    ts_ns: 2,
                    start_byte_off: 0,
                    data: before.clone(),
                },
                AhrEvent::Snapshot(
                    AhrSnapshot::new(3).with_pty_byte_offset(anchor).with_label("m".into()),
                ),
                AhrEvent::Data {
                    ts_ns: 4,
                    start_byte_off: anchor,
                    data: tail.to_vec(),
                },
            ]
        };
        let moments = |tail: &[u8]| {
            let replay = replay_ahr_events(events(tail)).expect("valid replay timeline");
            replay_recording(replay, 100).expect("replayed recording").moments
        };
        let short = moments(b"done\r\n");
        let long = moments(&busy_output(500));
        assert_eq!(short.len(), 1);
        assert_eq!(short, long);
    }
}
