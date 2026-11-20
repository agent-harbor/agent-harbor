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
//!
//! A session whose recording only its origin node uploads, under recording
//! generations (`sessions.recording_generation` is set; Fleet-Session-Archive.md
//! §3 "Session properties"; today an imported session), adds one rule: a
//! re-registration may truncate the recording, so every append and finalize
//! of such a session names the recording generation its registration
//! returned (`X-AH-Recording-Generation`), and one that names another
//! generation is refused with `409` without touching the recording.
//! The generation check, the writes and the high-water-mark update run under
//! the session's events lock ([`AhrEventWriterRegistry::lock_session`]),
//! which the re-import holds across its truncation, so a superseded upload
//! can neither slip frames into the new recording nor move its
//! high-water-mark. Live sessions keep the unlocked path above unchanged.
//!
//! Both routes feed the session index (Fleet-Session-Archive.md §4) when the
//! server indexes uploads (`ServerConfig::index_recordings_on_upload`): a live
//! session's append adds the frames it wrote to the session's entry, and
//! a finalize that finalizes the recording schedules a rebuild of the entry
//! from the whole recording in the background, answering without waiting for
//! it ([`crate::session_index::schedule_rebuild`]). Indexing never fails an
//! upload: an entry left stale is rebuilt by the next search.
//!
//! Both routes also write the public telemetry badge's deduplication ledger
//! (`specs/Public-Telemetry-Badges.md` §2, "Ledger timing";
//! [`crate::telemetry_badges::record_session_attribution`]): an append
//! records the commit and request attribution events of its batch, a
//! finalize those of the whole recording, before the finalization is
//! recorded. An append records its retransmitted frames too, although it does
//! not write them again, and a ledger failure is answered `500` after the
//! frames and the high-water-mark are stored: the client's retransmission of
//! the batch then redoes the ledger write, which is idempotent, and a failed
//! finalize is retried before the recording is marked finalized. The finalize
//! replay also joins what a batch boundary separated (a commit and its patch
//! id event in two appends).

use crate::ServerResult;
use crate::ahr_events::{AhrEventWriterRegistry, SessionEventsGuard, events_ahr_path};
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::recording_upload_auth::{RecordingUploadAuthorization, authorize_recording_upload};
use crate::session_index;
use crate::state::AppState;
use ah_local_db::{
    Database, DatabaseBackend, RecordingGenerations, RecordingsIndexStore, TenantContext,
};
use ah_recorder::format::{EVENT_TAG_SESSION_INFO, Record};
use ah_recorder::reader::AhrReader;
use ah_rest_api_contract::{
    RECORDING_GENERATION_HEADER, RecordingAppendResponse, RecordingFinalizeRequest,
    RecordingFinalizeResponse, SessionEvent,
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
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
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
    // A deleted session's recording is not taken again: `410`, which its
    // origin daemon reads as "stop", rather than the `404` it answers by
    // registering the session again.
    crate::session_deletion::refuse_deleted(&state, &session_id).await?;
    require_recording_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(|e| refused_by_status(&session_id, e.into_response()))?;
    // A direct session's recording is uploaded by its origin only (M20,
    // `PUT /api/v1/sessions/{id}/direct`). Its refusal is logged under its own
    // name (`direct_session_upload_refused`).
    crate::handlers::direct_sessions::require_direct_upload_origin(
        &state,
        &tenant_ctx,
        &session_id,
        &headers,
    )
    .await?;

    let registry = state.ahr_event_writers.as_ref().ok_or_else(|| {
        append_refused(
            &session_id,
            "not_configured",
            ServerError::NotImplemented("AHR event writer not configured on this server".into())
                .into_response(),
        )
    })?;

    // Parse + validate the wire body first.  We want 400-class errors
    // (bad framing, header mismatches) to take precedence over
    // index-row state — and we don't want to materialize a
    // recordings_index row on garbage input.
    let request = parse_append_request(&headers, &body)
        .map_err(|e| append_refused(&session_id, "framing", e.into_response()))?;
    let batch = validate_length_prefixed_frames(
        &request.frames,
        request.expected_frame_count,
        request.expected_last_event_seq,
    )
    .map_err(|e| {
        append_refused(
            &session_id,
            "framing",
            ServerError::BadRequest(format!("invalid frame buffer: {e}")).into_response(),
        )
    })?;

    match session_recording_generation(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?
    {
        None => append_live(&state, &tenant_ctx, registry, &session_id, &request, batch)
            .await
            .map_err(|response| refused_by_status(&session_id, response)),
        Some(_) => {
            let presented = required_recording_generation(&headers)
                .map_err(|e| append_refused(&session_id, "framing", e.into_response()))?;
            append_under_generation(
                &state,
                &tenant_ctx,
                registry,
                &session_id,
                presented,
                &request,
                batch,
            )
            .await
            .map_err(|response| refused_by_status(&session_id, response))
        }
    }
}

/// The append of a session whose recording the server ingests from the
/// running session (no recording generation): unchanged by recording
/// generations, except that the frames it wrote are added to the session
/// index.
async fn append_live(
    state: &AppState,
    tenant_ctx: &TenantContext,
    registry: &Arc<AhrEventWriterRegistry>,
    session_id: &str,
    request: &AppendRequest,
    batch: ValidatedFrameBatch,
) -> Result<Json<RecordingAppendResponse>, Response> {
    // Resolve the recordings_index row (creating it on the very first
    // valid append for a session).  The HWM lives in this row.
    let (_events_path, row) = ensure_recordings_index_row(state, session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    let hwm = refuse_finalized(&row).map_err(|r| append_refused(session_id, "finalized", r))?;
    let (persisted, _) = persist_frames(
        state,
        session_id,
        hwm,
        request,
        batch,
        FrameSink::Live(Arc::clone(registry)),
        Publish::Inline,
    )
    .await?;
    let response = commit_acknowledged_seq(state, session_id, hwm, &persisted).await?;
    if !persisted.indexed.is_empty() {
        session_index::index_appended_frames(
            state,
            tenant_ctx.org_id().as_str(),
            session_id,
            &persisted.indexed,
            response.acknowledged_seq,
        )
        .await;
    }
    record_badge_attribution(state, tenant_ctx, session_id, &persisted.attribution).await?;
    Ok(response)
}

/// The append of a session under recording generations: the generation
/// check, the writes and the high-water-mark update under the session's
/// events lock (see the module docs).
async fn append_under_generation(
    state: &AppState,
    tenant_ctx: &TenantContext,
    registry: &Arc<AhrEventWriterRegistry>,
    session_id: &str,
    presented_generation: u64,
    request: &AppendRequest,
    batch: ValidatedFrameBatch,
) -> Result<Json<RecordingAppendResponse>, Response> {
    ensure_recordings_index_row(state, session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    let guard = registry.lock_session(session_id).await.map_err(|e| {
        ServerError::Internal(format!("locking the recording failed: {e}")).into_response()
    })?;
    require_current_generation(state, tenant_ctx, session_id, presented_generation)
        .await
        .map_err(|response| {
            // A 409 is a superseded generation; anything else is classified
            // by the caller from its status.
            if response.status() == StatusCode::CONFLICT {
                append_refused(session_id, "stale_generation", response)
            } else {
                response
            }
        })?;
    // Read under the lock: a re-import that committed before it reset the
    // row.
    let row = RecordingsIndexStore::new(state.db.pool())
        .get(session_id)
        .await
        .map_err(|e| ServerError::Internal(format!("recordings_index get: {e}")).into_response())?
        .ok_or_else(|| {
            ServerError::Internal("recordings_index row vanished".to_string()).into_response()
        })?;
    let hwm = refuse_finalized(&row).map_err(|r| append_refused(session_id, "finalized", r))?;
    let (persisted, sink) = persist_frames(
        state,
        session_id,
        hwm,
        request,
        batch,
        FrameSink::Held(guard),
        Publish::Deferred,
    )
    .await?;
    let response = commit_acknowledged_seq(state, session_id, hwm, &persisted).await;
    drop(sink);
    // Published after the lock is released: a subscriber's projection may
    // write other sessions' recordings (a sub-agent's parent), and no events
    // lock is ever held while another is taken.
    publish_events(state, session_id, persisted.deferred).await;
    let response = response?;
    record_badge_attribution(state, tenant_ctx, session_id, &persisted.attribution).await?;
    Ok(response)
}

/// Write the badge ledger for `session_id`'s attribution `events`
/// ([`crate::telemetry_badges::record_session_attribution`], on the badge
/// service pool on the real-hosted plane). A failure is answered `500`, so
/// the client sends the batch (or the finalize) again and the idempotent
/// write is redone; nothing of the session's names reaches the log.
async fn record_badge_attribution(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    events: &[SessionEvent],
) -> Result<(), Response> {
    if events.is_empty() {
        return Ok(());
    }
    match crate::telemetry_badges::record_session_attribution(
        crate::telemetry_badges::BadgeIngest::of(state),
        tenant_ctx.org_id().as_str(),
        session_id,
        events,
    )
    .await
    {
        Ok(outcome) => {
            debug!(session_id = %session_id, ?outcome, "recording ingest: badge ledger written");
            Ok(())
        }
        Err(error) => {
            warn!(
                session_id = %session_id,
                error = %format!("{error:#}"),
                "recording ingest: writing the badge ledger failed"
            );
            Err(
                ServerError::Internal("writing the badge ledger failed".to_string())
                    .into_response(),
            )
        }
    }
}

/// Whether `event` is one the badge ledger reads: a commit, its patch id or
/// message digest, a request, or a merge observed in Git
/// (`ah_analytics::ledger_observations`).
fn is_badge_attribution(event: &SessionEvent) -> bool {
    matches!(
        event,
        SessionEvent::SessionGitCommitAttributed(_)
            | SessionEvent::SessionGitCommitPatchId(_)
            | SessionEvent::SessionGitCommitMessageDigest(_)
            | SessionEvent::SessionPullRequestAttributed(_)
            | SessionEvent::SessionPullRequestMergeObserved(_)
    )
}

/// The badge attribution event an agent-event record carries. Every writer
/// tags these session-info (`ah_recorder::format::session_event_kind_tag`),
/// so no other record's payload is decoded.
fn badge_attribution_payload(tag: u8, payload: &[u8]) -> Option<SessionEvent> {
    if tag != EVENT_TAG_SESSION_INFO {
        return None;
    }
    serde_json::from_slice::<SessionEvent>(payload)
        .ok()
        .filter(is_badge_attribution)
}

/// The badge attribution events of the recording at `path`, in file order;
/// none when it does not exist. A recording that ends early (a torn last
/// block) gives the events before the tear, as the session index reads it.
fn recorded_badge_attribution(path: &FsPath) -> anyhow::Result<Vec<SessionEvent>> {
    let mut events = Vec::new();
    if !path.exists() {
        return Ok(events);
    }
    let mut reader = AhrReader::new(path)?;
    let visited = reader.visit_agent_event_records(|_ts_ns, _event_idx, tag, payload| {
        events.extend(badge_attribution_payload(tag, payload));
        Ok(())
    });
    if let Err(error) = visited {
        warn!(
            path = %path.display(),
            error = %error,
            "recording finalize: the recording ended early; badge attribution read up to there"
        );
    }
    Ok(events)
}

/// Log a refused append as `recording_append_refused` (Fleet-Observability.md
/// § 3.3), with the status it is answered and `reason`, and hand the answer
/// back. A server failure (`5xx` other than `501`) is not a refusal and is not
/// logged here. The refusal's text is not logged: the reason names the case,
/// and a framing error quotes what the client sent.
fn append_refused(session_id: &str, reason: &'static str, response: Response) -> Response {
    let status = response.status();
    if status.is_client_error() || status == StatusCode::NOT_IMPLEMENTED {
        warn!(
            target: "ah_audit",
            event = "recording_append_refused",
            session_id = %crate::handlers::direct_sessions::loggable_id(session_id),
            status = status.as_u16(),
            reason,
            "a recording append was refused"
        );
    }
    response
}

/// [`append_refused`] for a refusal whose status alone names its reason: a
/// `400` is the request's framing, a `404` an unknown session, a `501` a
/// server without a recordings store. Any other answer (a `409` is logged
/// where it is made, with its reason) is handed back unlogged.
fn refused_by_status(session_id: &str, response: Response) -> Response {
    let reason = match response.status() {
        StatusCode::BAD_REQUEST => "framing",
        StatusCode::NOT_FOUND => "unknown_session",
        StatusCode::NOT_IMPLEMENTED => "not_configured",
        _ => return response,
    };
    append_refused(session_id, reason, response)
}

/// Gap 4 — reject post-finalize appends with a structured 409 body carrying
/// the current `acknowledged_seq` so the daemon can stop resending, else the
/// high-water mark. We deliberately bypass the generic ProblemDetails shape
/// here because the daemon contract specifies a small JSON object with
/// `error` + `acknowledged_seq`.
#[allow(clippy::result_large_err)]
fn refuse_finalized(row: &ah_local_db::RecordingsIndexRecord) -> Result<u64, Response> {
    if row.finalized {
        let body = json!({
            "error": "session finalized",
            "acknowledged_seq": row.acknowledged_seq as u64,
        });
        return Err((StatusCode::CONFLICT, Json(body)).into_response());
    }
    Ok(row.acknowledged_seq.max(0) as u64)
}

/// When an uploaded event reaches live subscribers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Publish {
    /// Right after its frame is written (a live session).
    Inline,
    /// After the batch, once the caller released the events lock (a session
    /// under recording generations).
    Deferred,
}

/// What [`persist_frames`] wrote.
struct PersistedFrames {
    written: usize,
    frame_count: usize,
    max_written_seq: u64,
    /// The decoded events not yet published ([`Publish::Deferred`]).
    deferred: Vec<SessionEvent>,
    /// The written `AgentEvent` frames, for the session index (a live
    /// session's append on a server that indexes uploads).
    indexed: Vec<session_index::IndexedFrame>,
    /// The batch's badge attribution events, retransmitted frames included,
    /// for the badge ledger ([`record_badge_attribution`]).
    attribution: Vec<SessionEvent>,
}

/// Where an append's frames are written. The writes run on the blocking pool
/// ([`persist_frames`]), so the sink moves there and back.
enum FrameSink {
    /// A live session: the batch under one acquisition of the session's
    /// events lock ([`AhrEventWriterRegistry::write_raw_records`]), so it
    /// lands contiguously even beside a retransmission of it.
    Live(Arc<AhrEventWriterRegistry>),
    /// A session under recording generations: under the events lock the
    /// caller holds from its generation check to its high-water-mark update.
    Held(SessionEventsGuard),
}

impl FrameSink {
    /// Write `records` in order; how many were written and, if one failed,
    /// why. Blocking.
    fn write_all(&self, session_id: &str, records: Vec<Record>) -> (usize, Option<anyhow::Error>) {
        match self {
            Self::Live(registry) => registry.write_raw_records(session_id, records),
            Self::Held(guard) => {
                let mut written = 0;
                for record in records {
                    if let Err(error) = guard.write_raw_record(record) {
                        return (written, Some(error));
                    }
                    written += 1;
                }
                (written, None)
            }
        }
    }
}

/// What persisting one frame that passed the high-water-mark filter yields,
/// once it is written.
struct PlannedFrame {
    seq: Option<u64>,
    event: Option<SessionEvent>,
    indexed: Option<session_index::IndexedFrame>,
}

/// Gap 1 — server-side HWM filter.  Drop any record whose
/// `event_idx <= acknowledged_seq`; persist the survivors through `sink`.
/// Non-AgentEvent records (e.g. PTY data, manifests) carry no event_idx so
/// they always go through — but the daemon should not be re-streaming
/// those, the diff-recovery suffix is the AgentEvent stream.
///
/// The writes, the wait for the session's events lock included, run on the
/// blocking pool: a write can wait for another holder of that lock, or reopen
/// the session's writer, which reads the whole recording
/// (Auto-Daemonization.md § "Event writer lifetime"), and on an async worker
/// either stops every request that worker would serve. The written frames'
/// events are published once the batch is written (or up to a failed write),
/// and the sink is handed back.
async fn persist_frames(
    state: &AppState,
    session_id: &str,
    hwm: u64,
    request: &AppendRequest,
    batch: ValidatedFrameBatch,
    sink: FrameSink,
    publish: Publish,
) -> Result<(PersistedFrames, FrameSink), Response> {
    let inferred_first_seq =
        inferred_first_frame_seq(request.expected_last_event_seq, batch.frame_count)
            .map_err(IntoResponse::into_response)?;
    let mut persisted = PersistedFrames {
        written: 0,
        frame_count: batch.frame_count,
        max_written_seq: hwm,
        deferred: Vec::new(),
        indexed: Vec::new(),
        attribution: Vec::new(),
    };
    let collect_for_index = publish == Publish::Inline && state.config.index_recordings_on_upload;
    let mut records = Vec::with_capacity(batch.records.len());
    let mut planned = Vec::with_capacity(batch.records.len());
    for (index, record) in batch.records.into_iter().enumerate() {
        let fallback_seq = if let Record::AgentEvent(ref ev) = record {
            Some(ev.event_idx as u64)
        } else {
            None
        };
        let frame_seq =
            inferred_first_seq.map(|first_seq| first_seq + index as u64).or(fallback_seq);
        // Read before the high-water-mark filter: a retransmission of a batch
        // whose ledger write failed redoes that write.
        if let Record::AgentEvent(ref event) = record {
            persisted.attribution.extend(badge_attribution_payload(
                event.event_kind_tag,
                &event.payload,
            ));
        }
        if let Some(seq) = frame_seq {
            if seq <= hwm {
                trace_skip(session_id, seq, hwm);
                continue;
            }
        }
        let indexed = match (&record, collect_for_index) {
            (Record::AgentEvent(event), true) => Some(session_index::IndexedFrame {
                event_idx: event.event_idx,
                ts_ns: event.header.ts_ns,
                payload: event.payload.clone(),
            }),
            _ => None,
        };
        planned.push(PlannedFrame {
            seq: frame_seq,
            event: session_event_from_record(&record),
            indexed,
        });
        records.push(record);
    }

    let owned_session_id = session_id.to_string();
    let (sink, written, failure) = tokio::task::spawn_blocking(move || {
        let (written, failure) = sink.write_all(&owned_session_id, records);
        (sink, written, failure)
    })
    .await
    .map_err(|e| {
        ServerError::Internal(format!("persisting AHR frames did not finish: {e}")).into_response()
    })?;

    for frame in planned.into_iter().take(written) {
        if let Some(seq) = frame.seq {
            persisted.max_written_seq = persisted.max_written_seq.max(seq);
        }
        if let Some(indexed) = frame.indexed {
            persisted.indexed.push(indexed);
        }
        if let Some(event) = frame.event {
            match publish {
                Publish::Inline => publish_events(state, session_id, vec![event]).await,
                Publish::Deferred => persisted.deferred.push(event),
            }
        }
        persisted.written += 1;
    }
    if let Some(e) = failure {
        // `{:#}` keeps the cause chain: the outermost context alone
        // ("Failed to open events AHR writer at ...") does not say why.
        warn!(
            session_id = %session_id,
            error = %format_args!("{e:#}"),
            "recording append: failed to persist frame"
        );
        return Err(
            ServerError::Internal(format!("persisting AHR frame failed: {e:#}")).into_response(),
        );
    }
    Ok((persisted, sink))
}

/// Hand uploaded events to the session's live subscribers. The session's
/// persisted wait state is not advanced here: the recording-summary
/// maintainer advances it from the server's `events.ahr`, which these frames
/// were just written to, in the file's one order ([`crate::recording_summaries`];
/// review finding H1 of milestone M16).
async fn publish_events(state: &AppState, session_id: &str, events: Vec<SessionEvent>) {
    for event in events {
        if let Err(err) = state.session_store.publish_session_event(session_id, event).await {
            warn!(
                session_id = %session_id,
                error = %err,
                "recording append: failed to publish uploaded event to live subscribers"
            );
        }
    }
}

/// Bump the HWM if the batch made forward progress and answer the append.
/// `bump_acknowledged_seq` is idempotent — it skips writes that would lower
/// the watermark.
async fn commit_acknowledged_seq(
    state: &AppState,
    session_id: &str,
    hwm: u64,
    persisted: &PersistedFrames,
) -> Result<Json<RecordingAppendResponse>, Response> {
    if persisted.max_written_seq > hwm {
        let store = RecordingsIndexStore::new(state.db.pool());
        store
            .bump_acknowledged_seq(session_id, persisted.max_written_seq as i64)
            .await
            .map_err(|e| {
                ServerError::Internal(format!("recordings_index bump_acknowledged_seq: {e}"))
                    .into_response()
            })?;
    }

    debug!(
        session_id = %session_id,
        acknowledged_seq = persisted.max_written_seq,
        written = persisted.written,
        frame_count = persisted.frame_count,
        previous_hwm = hwm,
        "recording append: persisted batch"
    );

    Ok(Json(RecordingAppendResponse {
        acknowledged_seq: persisted.max_written_seq,
    }))
}

/// The recording generation of `session_id` in the request's tenant
/// (`sessions.recording_generation`): `Some` when only its origin node
/// uploads its recording, under recording generations
/// (Fleet-Session-Archive.md §3 "Session properties"), else `None`.
///
/// Read in the tenant's signed transaction. A PostgreSQL database without a
/// tenant transaction context cannot open one, and the registration that
/// sets the generation, which writes it in such a transaction, never
/// succeeded there: no session is under recording generations, so every
/// session is ingested from the running session without a query.
async fn session_recording_generation(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<u64>> {
    recording_generation_on(&state.db, tenant_ctx, session_id).await
}

/// [`session_recording_generation`] on a bare [`Database`], for an ingest
/// path without an [`AppState`]: `crate::quic_recording_ingest` refuses a
/// session under recording generations with it.
pub(crate) async fn recording_generation_on(
    db: &Database,
    tenant_ctx: &TenantContext,
    session_id: &str,
) -> ServerResult<Option<u64>> {
    if db.backend() == DatabaseBackend::Postgres && !db.has_tenant_transaction_context() {
        return Ok(None);
    }
    let org_id = tenant_ctx.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let generation = RecordingGenerations::get(tx.as_mut(), org_id, session_id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(generation.map(|generation| u64::try_from(generation).unwrap_or_default()))
}

/// The recording generation an append or finalize of a session under
/// recording generations names.
/// Required: the registration response gave the client one.
fn required_recording_generation(headers: &HeaderMap) -> ServerResult<u64> {
    parse_optional_u64_header(headers, RECORDING_GENERATION_HEADER)?.ok_or_else(|| {
        ServerError::BadRequest(format!(
            "this session's recording is uploaded under recording generations: its upload \
             carries {RECORDING_GENERATION_HEADER}, the recording_generation its registration \
             returned"
        ))
    })
}

/// Refuse, with `409` and the current generation, an upload of a session
/// under recording generations that names another generation than the
/// stored one: a re-registration superseded it, and its client registers
/// again. Called under the
/// session's events lock, so the generation cannot change before the
/// caller's writes are done.
async fn require_current_generation(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    presented: u64,
) -> Result<(), Response> {
    let current = session_recording_generation(state, tenant_ctx, session_id)
        .await
        .map_err(IntoResponse::into_response)?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()).into_response())?;
    if current != presented {
        debug!(
            session_id = %session_id,
            presented,
            current,
            "recording upload: refusing a superseded recording generation"
        );
        let body = json!({
            "error": "stale recording generation",
            "recording_generation": current,
            "received_recording_generation": presented,
        });
        return Err((StatusCode::CONFLICT, Json(body)).into_response());
    }
    Ok(())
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
    headers: HeaderMap,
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
    crate::session_deletion::refuse_deleted(&state, &session_id).await?;
    require_recording_session(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    // A direct session's recording is uploaded by its origin only (M20,
    // `PUT /api/v1/sessions/{id}/direct`).
    crate::handlers::direct_sessions::require_direct_upload_origin(
        &state,
        &tenant_ctx,
        &session_id,
        &headers,
    )
    .await?;

    let generation = session_recording_generation(&state, &tenant_ctx, &session_id)
        .await
        .map_err(IntoResponse::into_response)?;
    let registry = state.ahr_event_writers.as_ref();
    match (generation, registry) {
        (Some(_), Some(registry)) => {
            let presented =
                required_recording_generation(&headers).map_err(IntoResponse::into_response)?;
            let guard = registry.lock_session(&session_id).await.map_err(|e| {
                ServerError::Internal(format!("locking the recording failed: {e}")).into_response()
            })?;
            require_current_generation(&state, &tenant_ctx, &session_id, presented).await?;
            let (response, finalized_now) =
                finalize_checked(&state, &tenant_ctx, &session_id, &body, async {
                    guard.finalize()
                })
                .await?;
            drop(guard);
            if finalized_now {
                session_index::schedule_rebuild(&state, tenant_ctx.org_id().as_str(), &session_id);
            }
            Ok(response)
        }
        (Some(_), None) => {
            // No event writer: no append ever reaches this server, so no
            // re-import races the finalize; the generation is still checked.
            let presented =
                required_recording_generation(&headers).map_err(IntoResponse::into_response)?;
            require_current_generation(&state, &tenant_ctx, &session_id, presented).await?;
            let (response, finalized_now) =
                finalize_checked(&state, &tenant_ctx, &session_id, &body, async {}).await?;
            if finalized_now {
                session_index::schedule_rebuild(&state, tenant_ctx.org_id().as_str(), &session_id);
            }
            Ok(response)
        }
        (None, _) => {
            // Closing the writer takes the session's events lock, which can
            // wait for another holder: on the blocking pool.
            let close = {
                let registry = registry.cloned();
                let session_id = session_id.clone();
                async move {
                    if let Some(registry) = registry {
                        let closed = tokio::task::spawn_blocking(move || {
                            registry.finalize_session(&session_id)
                        })
                        .await;
                        if let Err(error) = closed {
                            warn!(error = %error, "recording finalize: closing the writer did not finish");
                        }
                    }
                }
            };
            let (response, finalized_now) =
                finalize_checked(&state, &tenant_ctx, &session_id, &body, close).await?;
            if finalized_now {
                session_index::schedule_rebuild(&state, tenant_ctx.org_id().as_str(), &session_id);
            }
            Ok(response)
        }
    }
}

/// The finalize itself, after the route's checks: `close` flushes the
/// session's buffered events and closes its cached writer before the
/// finalization is recorded (Auto-Daemonization.md § "Event writer
/// lifetime": a finalized recording keeps no descriptor open). The whole
/// recording's badge attribution is then written to the badge ledger, before
/// the finalization is recorded, so a ledger failure leaves the finalize to
/// be retried.
///
/// Also answers whether this call finalized the recording: `false` for the
/// idempotent answer to a recording already finalized (a retry), which
/// schedules no index rebuild (Fleet-Session-Archive.md §4 "When").
async fn finalize_checked(
    state: &AppState,
    tenant_ctx: &TenantContext,
    session_id: &str,
    body: &RecordingFinalizeRequest,
    close: impl std::future::Future<Output = ()>,
) -> Result<(Json<RecordingFinalizeResponse>, bool), Response> {
    let (events_path, row) = ensure_recordings_index_row(state, session_id)
        .await
        .map_err(IntoResponse::into_response)?;

    // Already finalized — return the existing finalized_at idempotently
    // when the daemon repeats the request with the same final_event_seq;
    // otherwise reject.
    if row.finalized {
        let existing_final = row.final_event_seq.unwrap_or(0) as u64;
        if existing_final == body.final_event_seq {
            return Ok((
                Json(RecordingFinalizeResponse {
                    finalized_at: row.finalized_at.clone().unwrap_or_default(),
                }),
                false,
            ));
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

    // Flush any buffered events to disk and close the writer before
    // recording the finalization timestamp; readers that hit the index row
    // should see a fully-flushed file.
    close.await;

    let attribution = tokio::task::spawn_blocking(move || recorded_badge_attribution(&events_path))
        .await
        .map_err(|error| anyhow::anyhow!("reading the recording: {error}"))
        .and_then(|read| read)
        .map_err(|error| {
            warn!(
                session_id = %session_id,
                error = %format!("{error:#}"),
                "recording finalize: reading the recording's badge attribution failed"
            );
            ServerError::Internal("reading the recording failed".to_string()).into_response()
        })?;
    record_badge_attribution(state, tenant_ctx, session_id, &attribution).await?;

    let now = chrono::Utc::now().to_rfc3339();
    let store = RecordingsIndexStore::new(state.db.pool());
    store
        .mark_finalized(session_id, body.final_event_seq as i64, &now)
        .await
        .map_err(|e| {
            ServerError::Internal(format!("recordings_index mark_finalized: {e}")).into_response()
        })?;

    Ok((Json(RecordingFinalizeResponse { finalized_at: now }), true))
}

struct AppendRequest {
    frames: Vec<u8>,
    expected_last_event_seq: Option<u64>,
    expected_frame_count: Option<usize>,
}

/// A frame batch [`validate_length_prefixed_frames`] accepted.
pub struct ValidatedFrameBatch {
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
/// upstream uploader. The length prefix is u32 little-endian. Public so the
/// uploader's integration tests check their batches with the hub's own rule
/// (the agent events of a batch run on, ending at its `last_event_seq`).
pub fn validate_length_prefixed_frames(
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
