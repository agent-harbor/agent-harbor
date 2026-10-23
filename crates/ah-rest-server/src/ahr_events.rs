// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AHR event recording and reconstruction for session events.
//!
//! This module bridges the REST server's `SessionEvent` type with the AHR
//! binary recording format. It provides:
//!
//! - **Writing**: Converting `SessionEvent` to `RecAgentEvent` records and
//!   appending them to a per-session `events.ahr` file.
//! - **Reading**: Reconstructing a `Vec<SessionEvent>` from a historic
//!   `events.ahr` file for replay in the SSE handler.
//!
//! Each session gets its own `events.ahr` file at:
//! `{recordings_dir}/{session_id}/events.ahr`
//!
//! This file is separate from `recording.ahr` (PTY output managed by the
//! recorder process) to avoid cross-process coordination.

use ah_core::EventStoragePolicy;
use ah_recorder::format::{
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_FILE_MODIFICATION, EVENT_TAG_LINK_SPANS,
    EVENT_TAG_SESSION_INFO, EVENT_TAG_SUB_AGENT_START, EVENT_TAG_TOOL_EXECUTION,
    EVENT_TAG_USER_MESSAGE, RecAgentEvent, Record,
};
use ah_recorder::reader::AhrReader;
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use fs2::FileExt;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, trace, warn};

const DELIVERY_OPERATION_ID_FIELD: &str = "_ah_delivery_operation_id";
const DELIVERY_EVENT_INDEX_FIELD: &str = "_ah_delivery_event_index";

/// Manages per-session AHR event writers.
///
/// Thread-safe: uses interior mutability so it can be shared across
/// async tasks without holding the session store's write lock.
pub struct AhrEventWriterRegistry {
    writers: Mutex<HashMap<String, Arc<Mutex<AhrWriter>>>>,
    recordings_dir: PathBuf,
    policy: EventStoragePolicy,
}

impl AhrEventWriterRegistry {
    /// Create a new registry.
    ///
    /// Writers are lazily created on first use for each session.
    pub fn new(recordings_dir: PathBuf, policy: EventStoragePolicy) -> Self {
        Self {
            writers: Mutex::new(HashMap::new()),
            recordings_dir,
            policy,
        }
    }

    /// Return the event-storage policy this registry was configured with.
    pub fn policy(&self) -> EventStoragePolicy {
        self.policy
    }

    /// Return the root directory containing per-session `events.ahr` files.
    pub fn recordings_dir(&self) -> &Path {
        &self.recordings_dir
    }

    /// Get or create the AHR writer for a session's events file.
    fn get_or_create_writer(&self, session_id: &str) -> Result<Arc<Mutex<AhrWriter>>> {
        // Defense-in-depth: refuse session_ids that would let an attacker
        // escape `recordings_dir` and create/append files outside the
        // recordings root. The wire-protocol `RegisterSession` handler and
        // REST handlers each enforce this at their boundary, but the
        // writer-side check ensures any future caller that forgets is
        // still safe.
        if !is_safe_session_id_component(session_id) {
            anyhow::bail!(
                "refusing to open AHR events writer for unsafe session_id (would escape recordings_dir)"
            );
        }

        let mut writers = self
            .writers
            .lock()
            .map_err(|e| anyhow::anyhow!("AHR writer registry lock poisoned: {}", e))?;

        if let Some(writer) = writers.get(session_id) {
            return Ok(Arc::clone(writer));
        }

        let events_path = self.recordings_dir.join(session_id).join("events.ahr");

        debug!(
            session_id = %session_id,
            path = %events_path.display(),
            "Opening AHR events writer (append mode)"
        );

        // Open in append mode so the M9 daemon-side aggregator can adopt
        // an existing `events.ahr` (left behind by a prior daemon
        // process) without truncating the partial recording. Blocks are
        // independent in the AHR format, so appending is safe.
        let config = WriterConfig::default();
        let writer = AhrWriter::open_append(&events_path, config).with_context(|| {
            format!(
                "Failed to open events AHR writer at {}",
                events_path.display()
            )
        })?;

        let writer = Arc::new(Mutex::new(writer));
        writers.insert(session_id.to_string(), Arc::clone(&writer));
        Ok(writer)
    }

    /// Serialize AHR block writes and idempotence scans across registry and
    /// process boundaries. Multiple REST workers may share a recordings
    /// directory, while the writer registry mutex protects only one process.
    fn lock_session_events(&self, session_id: &str) -> Result<File> {
        anyhow::ensure!(
            is_safe_session_id_component(session_id),
            "refusing to lock AHR events for unsafe session_id"
        );
        let session_dir = self.recordings_dir.join(session_id);
        std::fs::create_dir_all(&session_dir).with_context(|| {
            format!(
                "creating AHR session directory at {}",
                session_dir.display()
            )
        })?;
        let lock_path = session_dir.join("events.ahr.lock");
        let lock = OpenOptions::new()
            .create(true)
            // The inode carries only the advisory lock. Preserve it across
            // open calls instead of implying that opening may truncate it.
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("opening AHR event lock at {}", lock_path.display()))?;
        FileExt::lock_exclusive(&lock)
            .with_context(|| format!("locking AHR events at {}", lock_path.display()))?;
        Ok(lock)
    }

    /// Write a session event to the AHR file if the policy says to.
    ///
    /// Returns Ok(()) even if writing is skipped (policy disabled, etc.)
    /// so callers don't need to handle the "not writing" case.
    pub fn write_event(
        &self,
        session_id: &str,
        event: &SessionEvent,
        event_idx: u32,
    ) -> Result<()> {
        if !self.policy.writes_to_ahr() {
            return Ok(());
        }

        let _file_lock = match self.lock_session_events(session_id) {
            Ok(lock) => lock,
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    error = %error,
                    "Failed to lock AHR events, skipping AHR write"
                );
                return Ok(());
            }
        };

        let writer = match self.get_or_create_writer(session_id) {
            Ok(w) => w,
            Err(e) => {
                warn!(
                    session_id = %session_id,
                    error = %e,
                    "Failed to get AHR events writer, skipping AHR write"
                );
                return Ok(());
            }
        };

        let record = session_event_to_record(event, event_idx);

        let mut writer_guard = writer.lock().map_err(|e| {
            anyhow::anyhow!("AHR writer lock poisoned for session {}: {}", session_id, e)
        })?;

        writer_guard.append_record(record).with_context(|| {
            format!(
                "Failed to append event {} to AHR for session {}",
                event_idx, session_id
            )
        })?;

        // Flush immediately after each event write. Event AHR files have very few
        // records (tens to hundreds vs millions for PTY output), so the cost of
        // per-event flushing is negligible and ensures no events are lost if the
        // server crashes or is stopped abruptly.
        writer_guard.flush_current_block().ok();

        trace!(
            session_id = %session_id,
            event_idx = event_idx,
            "Wrote event to AHR"
        );

        Ok(())
    }

    /// Durably append one event index at most once.
    ///
    /// Delivery finalization can commit in SQL immediately before a process
    /// crash. Recovery therefore replays this projection. The AHR event index
    /// is the SQL session cursor minus one; an existing matching record is an
    /// idempotent success, while a different payload at that index is a hard
    /// integrity error. The block flush is part of success for this strict
    /// path, so callers never checkpoint an unflushed mirror.
    pub fn write_event_once(
        &self,
        session_id: &str,
        event: &SessionEvent,
        event_idx: u32,
    ) -> Result<bool> {
        if !self.policy.writes_to_ahr() {
            return Ok(false);
        }

        let _file_lock = self.lock_session_events(session_id)?;
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|error| {
            anyhow::anyhow!("AHR writer lock poisoned for session {session_id}: {error}")
        })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing AHR before idempotence scan for {session_id}"))?;

        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let expected_payload = serde_json::to_vec(event)?;
        let expected_tag = session_event_kind_tag(event);
        let mut existing: Option<(u8, Vec<u8>)> = None;
        let mut matching_index_count = 0_usize;
        if events_path.exists() {
            let mut reader = AhrReader::new(&events_path).with_context(|| {
                format!("opening AHR idempotence scan at {}", events_path.display())
            })?;
            reader
                .visit_agent_event_records(|_timestamp, candidate_idx, tag, payload| {
                    if candidate_idx == event_idx {
                        matching_index_count += 1;
                        existing = Some((tag, payload.to_vec()));
                    }
                    Ok(())
                })
                .with_context(|| {
                    format!(
                        "scanning AHR idempotence index at {}",
                        events_path.display()
                    )
                })?;
        }
        if let Some((tag, payload)) = existing {
            anyhow::ensure!(
                matching_index_count == 1,
                "AHR event index {event_idx} for session {session_id} occurs \
                 {matching_index_count} times"
            );
            anyhow::ensure!(
                tag == expected_tag && payload == expected_payload,
                "AHR event index {event_idx} for session {session_id} contains different data"
            );
            return Ok(false);
        }

        writer_guard
            .append_record(session_event_to_record(event, event_idx))
            .with_context(|| {
                format!("appending event {event_idx} to AHR for session {session_id}")
            })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing event {event_idx} for session {session_id}"))?;
        Ok(true)
    }

    /// Durably append one delivery projection with its stable journal identity.
    ///
    /// Under `AhrOnly`, ordinary events do not occupy `session_events` rows, so
    /// the SQL sequence of a finalized delivery can already exist as an AHR
    /// event index. The reserved JSON fields let recovery find the exact
    /// operation/event pair after a crash while remaining transparent to
    /// `SessionEvent` readers. Indexed policies retain the stricter SQL/AHR
    /// cursor equality; AHR-only projection selects the next free index.
    pub fn write_delivery_event_once(
        &self,
        session_id: &str,
        event: &SessionEvent,
        operation_id: &str,
        operation_event_index: usize,
        preferred_event_idx: u32,
    ) -> Result<(bool, u32)> {
        if !self.policy.writes_to_ahr() {
            return Ok((false, preferred_event_idx));
        }

        let _file_lock = self.lock_session_events(session_id)?;
        let operation_event_index = u64::try_from(operation_event_index)
            .context("delivery operation event index exceeds AHR metadata")?;
        let expected_payload = delivery_event_payload(event, operation_id, operation_event_index)?;
        let expected_tag = session_event_kind_tag(event);
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|error| {
            anyhow::anyhow!("AHR writer lock poisoned for session {session_id}: {error}")
        })?;
        writer_guard
            .flush_current_block()
            .with_context(|| format!("flushing AHR before delivery scan for {session_id}"))?;

        let events_path = events_ahr_path(&self.recordings_dir, session_id);
        let mut identity_matches = Vec::new();
        let mut preferred_occupied = false;
        let mut preferred_holds_a_delivery = false;
        let mut maximum_event_idx = None::<u32>;
        if events_path.exists() {
            let mut reader = AhrReader::new(&events_path).with_context(|| {
                format!("opening AHR delivery scan at {}", events_path.display())
            })?;
            reader
                .visit_agent_event_records(|_timestamp, candidate_idx, tag, payload| {
                    maximum_event_idx = Some(
                        maximum_event_idx
                            .map_or(candidate_idx, |current| current.max(candidate_idx)),
                    );
                    if candidate_idx == preferred_event_idx {
                        preferred_occupied = true;
                        preferred_holds_a_delivery |= delivery_event_identity(payload).is_some();
                    }
                    if delivery_event_identity(payload).is_some_and(
                        |(candidate_id, candidate_index)| {
                            candidate_id == operation_id && candidate_index == operation_event_index
                        },
                    ) {
                        identity_matches.push((candidate_idx, tag, payload.to_vec()));
                    }
                    Ok(())
                })
                .with_context(|| {
                    format!(
                        "scanning AHR delivery identities at {}",
                        events_path.display()
                    )
                })?;
        }

        anyhow::ensure!(
            identity_matches.len() <= 1,
            "AHR delivery identity {operation_id}/{operation_event_index} for session \
             {session_id} occurs {} times",
            identity_matches.len()
        );
        if let Some((event_idx, tag, payload)) = identity_matches.pop() {
            anyhow::ensure!(
                tag == expected_tag && payload == expected_payload,
                "AHR delivery identity {operation_id}/{operation_event_index} for session \
                 {session_id} contains different data"
            );
            return Ok((false, event_idx));
        }

        let event_idx = if preferred_occupied {
            // Under the indexed policy the SQL delivery sequence names the AHR
            // index. Another DELIVERY at that index means the two records
            // disagree, which must not be papered over. A non-delivery record
            // there means the file is shared with the recording aggregator,
            // which writes a recorder-attached session's history under the
            // AHR-only rule with its own indices: then the delivery takes the
            // next free index like any AHR-only projection, and its identity
            // (scanned above) is what makes the write idempotent.
            anyhow::ensure!(
                !self.policy.writes_to_sqlite() || !preferred_holds_a_delivery,
                "AHR event index {preferred_event_idx} for session {session_id} contains \
                 data outside delivery identity {operation_id}/{operation_event_index}"
            );
            maximum_event_idx.and_then(|index| index.checked_add(1)).ok_or_else(|| {
                anyhow::anyhow!("AHR event index space exhausted for {session_id}")
            })?
        } else {
            preferred_event_idx
        };
        writer_guard
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                event_idx,
                expected_tag,
                expected_payload,
            )))
            .with_context(|| {
                format!(
                    "appending delivery {operation_id}/{operation_event_index} to AHR for \
                     session {session_id}"
                )
            })?;
        writer_guard.flush_current_block().with_context(|| {
            format!(
                "flushing delivery {operation_id}/{operation_event_index} for session {session_id}"
            )
        })?;
        Ok((true, event_idx))
    }

    /// Append an already-decoded AHR `Record` to the session's events file.
    ///
    /// Used by the M10 upstream-append REST endpoint, which receives raw
    /// AHR record frames produced by a remote daemon and persists them
    /// verbatim to the same per-session `events.ahr` the local writer
    /// uses. Bypasses `policy.writes_to_ahr()` because upstream callers
    /// already filtered.
    pub fn write_raw_record(&self, session_id: &str, record: Record) -> Result<()> {
        let _file_lock = self.lock_session_events(session_id)?;
        let writer = self.get_or_create_writer(session_id)?;
        let mut writer_guard = writer.lock().map_err(|e| {
            anyhow::anyhow!("AHR writer lock poisoned for session {}: {}", session_id, e)
        })?;
        writer_guard
            .append_record(record)
            .with_context(|| format!("appending raw record for session {}", session_id))?;
        writer_guard.flush_current_block().ok();
        Ok(())
    }

    /// Flush the writer's buffer for a session without removing it.
    /// This ensures all buffered events are written to disk while allowing
    /// further events to be written (e.g., post-completion status transitions).
    pub fn flush_session(&self, session_id: &str) {
        if !self.policy.writes_to_ahr() {
            return;
        }
        let Ok(_file_lock) = self.lock_session_events(session_id) else {
            warn!(session_id = %session_id, "Failed to lock AHR events for flush");
            return;
        };
        if let Ok(writers) = self.writers.lock() {
            if let Some(writer) = writers.get(session_id) {
                if let Ok(mut w) = writer.lock() {
                    if let Err(e) = w.flush_current_block() {
                        warn!(session_id = %session_id, error = %e, "Failed to flush AHR writer");
                    } else {
                        debug!(session_id = %session_id, "Flushed AHR events writer");
                    }
                }
            }
        }
    }

    /// Remove and finalize the writer for a session (e.g., when session completes).
    pub fn finalize_session(&self, session_id: &str) {
        if !self.policy.writes_to_ahr() {
            return;
        }
        let Ok(_file_lock) = self.lock_session_events(session_id) else {
            warn!(session_id = %session_id, "Failed to lock AHR events for finalization");
            return;
        };
        if let Ok(mut writers) = self.writers.lock() {
            if let Some(writer) = writers.remove(session_id) {
                // Drop the Arc<Mutex<AhrWriter>>. If this is the last reference,
                // the AhrWriter's Drop impl will flush remaining records.
                drop(writer);
                debug!(session_id = %session_id, "Finalized AHR events writer");
            }
        }
    }
}

/// Map a `SessionEvent` variant to an AHR event kind tag.
fn session_event_kind_tag(event: &SessionEvent) -> u8 {
    match event {
        SessionEvent::Thought(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::ToolUse(_) => EVENT_TAG_TOOL_EXECUTION,
        SessionEvent::ToolResult(_) => EVENT_TAG_TOOL_EXECUTION,
        SessionEvent::FileEdit(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::FileRead(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::UserInput(_) => EVENT_TAG_USER_MESSAGE,
        SessionEvent::Status(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::Log(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::Error(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::Diff(_) => EVENT_TAG_FILE_MODIFICATION,
        SessionEvent::Plan(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::TurnComplete(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::Workspace(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SubAgent(_) => EVENT_TAG_SUB_AGENT_START,
        SessionEvent::Delegation(_) => EVENT_TAG_SUB_AGENT_START,
        SessionEvent::Orchestration(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::LlmRequest(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::ContextFiles(_) => EVENT_TAG_AGENT_MESSAGE,
        SessionEvent::FleetFence(_) | SessionEvent::FleetHost(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::SessionStarted(_)
        | SessionEvent::SessionAwaitingInput(_)
        | SessionEvent::SessionResumed(_)
        | SessionEvent::SessionEnded(_)
        | SessionEvent::ProxyCredentialRotated(_)
        | SessionEvent::ProxyRateLimitAbsorbed(_)
        | SessionEvent::DispatcherRestarted(_)
        | SessionEvent::AntiHaltingResumeConfirmed(_)
        | SessionEvent::SessionLeadershipMigrated(_)
        | SessionEvent::AgentQuestion(_)
        | SessionEvent::Participant(_)
        | SessionEvent::ContextInjection(_)
        | SessionEvent::LoginRequired(_)
        | SessionEvent::SessionWaitingForRateLimitReset(_)
        | SessionEvent::SessionRateLimitWaitCompleted(_)
        | SessionEvent::SessionAccountSwitched(_) => EVENT_TAG_SESSION_INFO,
        SessionEvent::LinkSpans(_) => EVENT_TAG_LINK_SPANS,
        SessionEvent::PriorityChanged(_) => EVENT_TAG_SESSION_INFO,
    }
}

/// Convert a `SessionEvent` to an AHR `Record`.
///
/// Serializes the full `SessionEvent` as JSON in the payload for maximum
/// fidelity. The event_kind_tag enables fast filtering without deserializing.
fn session_event_to_record(event: &SessionEvent, event_idx: u32) -> Record {
    let tag = session_event_kind_tag(event);
    let payload = serde_json::to_vec(event).unwrap_or_else(|_| b"{}".to_vec());

    Record::AgentEvent(RecAgentEvent::new(now_ns(), event_idx, tag, payload))
}

fn delivery_event_payload(
    event: &SessionEvent,
    operation_id: &str,
    operation_event_index: u64,
) -> Result<Vec<u8>> {
    let mut value = serde_json::to_value(event)?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("serialized SessionEvent is not a JSON object"))?;
    object.insert(
        DELIVERY_OPERATION_ID_FIELD.to_string(),
        serde_json::Value::String(operation_id.to_string()),
    );
    object.insert(
        DELIVERY_EVENT_INDEX_FIELD.to_string(),
        serde_json::Value::Number(operation_event_index.into()),
    );
    Ok(serde_json::to_vec(&value)?)
}

fn delivery_event_identity(payload: &[u8]) -> Option<(String, u64)> {
    let value = serde_json::from_slice::<serde_json::Value>(payload).ok()?;
    let object = value.as_object()?;
    Some((
        object.get(DELIVERY_OPERATION_ID_FIELD)?.as_str()?.to_string(),
        object.get(DELIVERY_EVENT_INDEX_FIELD)?.as_u64()?,
    ))
}

/// Reconstruct session events from an AHR events file.
///
/// Reads all `AgentEvent` records from the file and deserializes them back
/// to `SessionEvent`. Events that fail to deserialize are skipped with a
/// warning.
pub fn reconstruct_session_events(events_ahr_path: &Path) -> Result<Vec<SessionEvent>> {
    let mut session_events = Vec::new();
    visit_session_events(events_ahr_path, |event| session_events.push(event))?;

    debug!(
        path = %events_ahr_path.display(),
        event_count = session_events.len(),
        "Reconstructed session events from AHR"
    );

    Ok(session_events)
}

/// Visit decoded [`SessionEvent`] records in an AHR events file without
/// materializing the whole file in memory.
///
/// This is used by list/status surfaces that only need session metadata. Full
/// replay endpoints should keep using [`reconstruct_session_events`].
pub fn visit_session_events(
    events_ahr_path: &Path,
    mut visit: impl FnMut(SessionEvent),
) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning empty event list"
        );
        return Ok(0);
    }

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let mut count = 0;
    loop {
        let block_events = reader.read_next_block().with_context(|| {
            format!(
                "Failed to read events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;
        let Some(block_events) = block_events else {
            break;
        };
        for ahr_event in block_events {
            if let ah_recorder::ahr_events::AhrEvent::AgentEvent { payload, .. } = ahr_event {
                match serde_json::from_slice::<SessionEvent>(&payload) {
                    Ok(event) => {
                        count += 1;
                        visit(event);
                    }
                    Err(e) => {
                        warn!(
                            error = %e,
                            path = %events_ahr_path.display(),
                            "Failed to deserialize SessionEvent from AHR payload, skipping"
                        );
                    }
                }
            }
        }
    }

    debug!(
        path = %events_ahr_path.display(),
        event_count = count,
        "Visited session events from AHR"
    );

    Ok(count)
}

/// Visit only session-info [`SessionEvent`] records in an AHR events file.
///
/// Session list/status surfaces only need lifecycle and orchestration metadata.
/// Filtering by the binary event-kind tag before JSON deserialization avoids
/// replaying large tool/log payloads when a directory contains many historic
/// recordings. Full event replay should continue using [`visit_session_events`].
pub fn visit_session_info_events(
    events_ahr_path: &Path,
    mut visit: impl FnMut(SessionEvent),
) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning empty session-info event list"
        );
        return Ok(0);
    }

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let mut session_info_count = 0;
    let agent_event_count = reader
        .visit_agent_event_records(|_ts_ns, _event_idx, event_kind_tag, payload| {
            if event_kind_tag != EVENT_TAG_SESSION_INFO {
                return Ok(());
            }
            match serde_json::from_slice::<SessionEvent>(payload) {
                Ok(event) => {
                    session_info_count += 1;
                    visit(event);
                }
                Err(e) => {
                    warn!(
                        error = %e,
                        path = %events_ahr_path.display(),
                        "Failed to deserialize session-info SessionEvent from AHR payload, skipping"
                    );
                }
            }
            Ok(())
        })
        .with_context(|| {
            format!(
                "Failed to read session-info events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;

    trace!(
        path = %events_ahr_path.display(),
        agent_event_count,
        session_info_count,
        "Visited session-info events from AHR"
    );

    Ok(agent_event_count)
}

/// Count all agent-event records in an AHR events file without decoding their
/// JSON payloads.
///
/// Resume cursors and index acknowledgements only need the durable event count;
/// replaying every payload here makes daemon startup and reconnect paths scale
/// with historic tool/log payload volume.
pub fn count_agent_events(events_ahr_path: &Path) -> Result<usize> {
    if !events_ahr_path.exists() {
        debug!(
            path = %events_ahr_path.display(),
            "Events AHR file does not exist, returning zero agent-event count"
        );
        return Ok(0);
    }

    let mut reader = AhrReader::new(events_ahr_path).with_context(|| {
        format!(
            "Failed to open events AHR file at {}",
            events_ahr_path.display()
        )
    })?;

    let count = reader
        .visit_agent_event_records(|_ts_ns, _event_idx, _event_kind_tag, _payload| Ok(()))
        .with_context(|| {
            format!(
                "Failed to count agent events from AHR file at {}",
                events_ahr_path.display()
            )
        })?;

    trace!(
        path = %events_ahr_path.display(),
        agent_event_count = count,
        "Counted agent events from AHR"
    );

    Ok(count)
}

/// Build the path to a session's events AHR file.
///
/// `session_id` must be a single safe path component (see
/// [`is_safe_session_id_component`]). If the caller passes anything that
/// could escape `recordings_dir` (absolute path, `..`, embedded
/// separators, NUL), this function redirects the path to a reserved
/// `__invalid_session_id__` placeholder under `recordings_dir` rather
/// than returning the attacker-controlled escape path. Callers are still
/// expected to reject invalid session_ids upstream (see
/// [`is_safe_session_id_component`]); this is defense in depth.
pub fn events_ahr_path(recordings_dir: &Path, session_id: &str) -> PathBuf {
    if is_safe_session_id_component(session_id) {
        recordings_dir.join(session_id).join("events.ahr")
    } else {
        recordings_dir.join("__invalid_session_id__").join("events.ahr")
    }
}

/// Validate that `session_id` is a single safe path component when joined
/// onto `recordings_dir`. Rejects empty strings, embedded path separators
/// (`/`, `\\`), NUL bytes, and the special `.` / `..` traversal tokens.
///
/// This is intentionally stricter than POSIX requires — production
/// session ids are UUIDs (see `create_session` in `handlers::sessions`)
/// or `mux:<window>:<pane>` identifiers, neither of which carries a
/// path separator. Anything else arriving at a path-construction site
/// is either a bug or an attempt to escape `recordings_dir`.
pub fn is_safe_session_id_component(session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    if session_id == "." || session_id == ".." {
        return false;
    }
    for c in session_id.chars() {
        if c == '/' || c == '\\' || c == '\0' {
            return false;
        }
    }
    // Belt-and-braces: ensure the OS sees this as a single Normal
    // component. PathBuf treats a leading "/" as a root component, a
    // leading drive prefix as Prefix, etc. — by walking components we
    // catch any platform-specific oddity that the char scan above
    // missed.
    let mut iter = Path::new(session_id).components();
    let first = iter.next();
    if iter.next().is_some() {
        return false;
    }
    matches!(first, Some(std::path::Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use ah_rest_api_contract::{SessionEvent, SessionStatus};
    use tempfile::TempDir;

    struct FailureLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl FailureLog {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "ah-rest-ahr-events-{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let file = std::fs::File::create(&path).expect("create AHR event test log");
            Self { path, file }
        }
    }

    impl Drop for FailureLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    #[test]
    fn strict_delivery_projection_is_idempotent_and_rejects_index_conflicts() {
        let mut log = FailureLog::new("strict-delivery-idempotence");
        let tmp = TempDir::new().expect("create AHR tempdir");
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let original = SessionEvent::status(SessionStatus::Running, 10);
        let first = registry.write_event_once("strict-session", &original, 7);
        let replay = registry.write_event_once("strict-session", &original, 7);
        let conflict = registry.write_event_once(
            "strict-session",
            &SessionEvent::status(SessionStatus::Failed, 11),
            7,
        );
        let path = events_ahr_path(tmp.path(), "strict-session");
        let count = count_agent_events(&path);
        let _ = writeln!(
            log.file,
            "first={first:?} replay={replay:?} conflict={conflict:?} count={count:?}"
        );

        assert!(first.expect("first strict append"));
        assert!(!replay.expect("idempotent strict replay"));
        assert!(
            conflict
                .as_ref()
                .is_err_and(|error| error.to_string().contains("different data")),
            "same index with a different event must fail: {conflict:?}"
        );
        assert_eq!(count.expect("count strict AHR events"), 1);
    }

    #[test]
    fn strict_delivery_projection_serializes_independent_registries() {
        let mut log = FailureLog::new("strict-delivery-cross-registry-lock");
        let tmp = TempDir::new().expect("create cross-registry AHR tempdir");
        let first_registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let held_lock = first_registry
            .lock_session_events("shared-session")
            .expect("hold first registry's session lock");
        let second_registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let event = SessionEvent::status(SessionStatus::Running, 10);
        let thread_event = event.clone();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let result = second_registry.write_delivery_event_once(
                "shared-session",
                &thread_event,
                "shared-operation",
                0,
                0,
            );
            result_tx.send(result).expect("report blocked writer result");
        });

        let blocked = matches!(
            result_rx.recv_timeout(std::time::Duration::from_millis(150)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        drop(held_lock);
        let first = result_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("independent registry should resume after lock release");
        writer.join().expect("join independent registry writer");
        let replay = first_registry.write_delivery_event_once(
            "shared-session",
            &event,
            "shared-operation",
            0,
            0,
        );
        let path = events_ahr_path(tmp.path(), "shared-session");
        let count = count_agent_events(&path);
        let _ = writeln!(
            log.file,
            "blocked={blocked} first={first:?} replay={replay:?} count={count:?}"
        );

        assert!(
            blocked,
            "independent AHR registries must share the file lock"
        );
        assert_eq!(first.expect("first cross-registry projection"), (true, 0));
        assert_eq!(
            replay.expect("cross-registry idempotent replay"),
            (false, 0)
        );
        assert_eq!(count.expect("count cross-registry AHR events"), 1);
    }

    #[test]
    fn strict_delivery_projection_rejects_preexisting_duplicate_index() {
        let mut log = FailureLog::new("strict-delivery-duplicate-index");
        let tmp = TempDir::new().expect("create duplicate-index tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let event = SessionEvent::status(SessionStatus::Running, 10);
        registry
            .write_event("duplicate-session", &event, 4)
            .expect("append first duplicate fixture");
        registry
            .write_event("duplicate-session", &event, 4)
            .expect("append second duplicate fixture");
        let result = registry.write_event_once("duplicate-session", &event, 4);
        let path = events_ahr_path(tmp.path(), "duplicate-session");
        let count = count_agent_events(&path);
        let _ = writeln!(log.file, "result={result:?} count={count:?}");

        assert!(
            result.as_ref().is_err_and(|error| error.to_string().contains("occurs 2 times")),
            "strict recovery must quarantine an already-duplicated cursor: {result:?}"
        );
        assert_eq!(count.expect("count duplicate fixture records"), 2);
    }

    /// A recorder-attached session's events.ahr is written by the recording
    /// aggregator (AHR-only indices) and the REST store projects deliveries
    /// into the same file under the indexed policy. Observed 2026-10-07: the
    /// projection found the recorder's event at its SQL index, refused, and
    /// recovery retried every 5 s forever. The projection must land once, at
    /// the next free index, and replay idempotently.
    #[test]
    fn indexed_delivery_projection_into_a_recorder_owned_file_lands_once() {
        let mut log = FailureLog::new("indexed-delivery-into-recorder-file");
        let tmp = TempDir::new().expect("tempdir");
        let recorder =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        for (idx, ts) in [(0, 10), (1, 11)] {
            recorder
                .write_event(
                    "recorded",
                    &SessionEvent::status(SessionStatus::Running, ts),
                    idx,
                )
                .expect("recorder event");
        }
        recorder.flush_session("recorded");
        let rest = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let delivered =
            SessionEvent::user_input("edit greet.py".to_string(), "text", None, None, 12);

        let first = rest.write_delivery_event_once("recorded", &delivered, "op-1", 0, 0);
        let replay = rest.write_delivery_event_once("recorded", &delivered, "op-1", 0, 0);
        let _ = writeln!(log.file, "first={first:?} replay={replay:?}");

        assert_eq!(first.expect("projection lands"), (true, 2));
        assert_eq!(replay.expect("replay is idempotent"), (false, 2));
    }

    /// The guard that remains: under the indexed policy, a different delivery
    /// already at the delivery's own index is a real disagreement.
    #[test]
    fn indexed_delivery_projection_refuses_an_index_held_by_another_delivery() {
        let tmp = TempDir::new().expect("tempdir");
        let rest = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );
        let first = SessionEvent::user_input("one".to_string(), "text", None, None, 1);
        let second = SessionEvent::user_input("two".to_string(), "text", None, None, 2);
        rest.write_delivery_event_once("s", &first, "op-a", 0, 0).expect("first");
        let conflict = rest.write_delivery_event_once("s", &second, "op-b", 0, 0);
        assert!(
            conflict
                .as_ref()
                .is_err_and(|e| e.to_string().contains("outside delivery identity")),
            "{conflict:?}"
        );
    }

    #[test]
    fn ahr_only_delivery_projection_uses_stable_identity_after_index_collision() {
        let mut log = FailureLog::new("ahr-only-delivery-index-collision");
        let tmp = TempDir::new().expect("create AHR-only projection tempdir");
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);
        let ordinary = SessionEvent::status(SessionStatus::Running, 10);
        let delivered = SessionEvent::user_input("continue".to_string(), "text", None, None, 11);
        registry
            .write_event("ahr-only-delivery", &ordinary, 0)
            .expect("append ordinary AHR-only event");

        let first = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &delivered,
            "stable-delivery-operation",
            0,
            0,
        );
        let replay = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &delivered,
            "stable-delivery-operation",
            0,
            0,
        );
        let conflict = registry.write_delivery_event_once(
            "ahr-only-delivery",
            &SessionEvent::user_input("changed".to_string(), "text", None, None, 12),
            "stable-delivery-operation",
            0,
            0,
        );
        registry.flush_session("ahr-only-delivery");
        let reconstructed =
            reconstruct_session_events(&events_ahr_path(tmp.path(), "ahr-only-delivery"));
        let _ = writeln!(
            log.file,
            "first={first:?} replay={replay:?} conflict={conflict:?} reconstructed={reconstructed:?}"
        );

        assert_eq!(first.expect("first delivery projection"), (true, 1));
        assert_eq!(replay.expect("stable delivery replay"), (false, 1));
        assert!(
            conflict
                .as_ref()
                .is_err_and(|error| error.to_string().contains("contains different data")),
            "the stable projection identity must reject changed payload: {conflict:?}"
        );
        assert_eq!(
            reconstructed.expect("reconstruct enriched delivery event"),
            vec![ordinary, delivered],
            "reserved projection metadata must be transparent to AHR history readers"
        );
    }

    #[test]
    fn test_roundtrip_status_event() {
        let tmp = TempDir::new().unwrap();
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);

        let event = SessionEvent::status(SessionStatus::Running, 1234567890);
        registry.write_event("test-session", &event, 0).unwrap();

        // Finalize to flush
        registry.finalize_session("test-session");

        let path = events_ahr_path(tmp.path(), "test-session");
        let events = reconstruct_session_events(&path).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SessionEvent::Status(_)));
    }

    #[test]
    fn test_roundtrip_multiple_events() {
        let tmp = TempDir::new().unwrap();
        let registry = AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            EventStoragePolicy::SqliteIndexed,
        );

        let events_in = [
            SessionEvent::status(SessionStatus::Queued, 1000),
            SessionEvent::status(SessionStatus::Running, 2000),
            SessionEvent::thought("Analyzing the code".into(), None, 3000),
            SessionEvent::tool_use(
                "bash".into(),
                "ls -la".into(),
                "exec-1".into(),
                ah_rest_api_contract::SessionToolStatus::Started,
                4000,
            ),
            SessionEvent::status(SessionStatus::Completed, 5000),
        ];

        for (idx, event) in events_in.iter().enumerate() {
            registry.write_event("multi-session", event, idx as u32).unwrap();
        }

        registry.finalize_session("multi-session");

        let path = events_ahr_path(tmp.path(), "multi-session");
        let events_out = reconstruct_session_events(&path).unwrap();
        assert_eq!(events_out.len(), events_in.len());
    }

    #[test]
    fn count_agent_events_does_not_decode_payloads() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("events.ahr");
        let mut writer = AhrWriter::create(&path, WriterConfig::default()).unwrap();
        let invalid_payload = vec![b'['; 4096];

        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                0,
                EVENT_TAG_TOOL_EXECUTION,
                invalid_payload,
            )))
            .unwrap();
        let status = serde_json::to_vec(&SessionEvent::status(SessionStatus::Running, 1)).unwrap();
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                now_ns(),
                1,
                EVENT_TAG_SESSION_INFO,
                status,
            )))
            .unwrap();
        writer.finalize().unwrap();

        assert_eq!(
            count_agent_events(&path).unwrap(),
            2,
            "count-only scans must include non-session agent records without JSON decoding"
        );
        let mut statuses = Vec::new();
        let count = visit_session_info_events(&path, |event| {
            if let SessionEvent::Status(status) = event {
                statuses.push(status.status);
            }
        })
        .unwrap();
        assert_eq!(count, 2);
        assert_eq!(statuses, vec![SessionStatus::Running]);
    }

    #[test]
    fn test_missing_file_returns_empty() {
        let path = PathBuf::from("/nonexistent/events.ahr");
        let events = reconstruct_session_events(&path).unwrap();
        assert!(events.is_empty());
    }

    /// Regression test for the path-traversal vulnerability where an
    /// attacker-controlled `session_id` arriving via the wire-protocol
    /// `RegisterSession` handshake (or any REST endpoint that joins
    /// `session_id` onto `recordings_dir`) could be used to write
    /// `events.ahr` files outside the configured recordings root.
    ///
    /// The fix is twofold:
    /// 1. `events_ahr_path` redirects unsafe IDs to a reserved
    ///    `__invalid_session_id__` placeholder under `recordings_dir`,
    ///    so even callers that forget to validate at the boundary
    ///    cannot escape.
    /// 2. `AhrEventWriterRegistry::get_or_create_writer` refuses unsafe
    ///    IDs outright, so no file is opened in append mode.
    #[test]
    fn events_ahr_path_blocks_traversal() {
        let tmp = TempDir::new().unwrap();
        let recordings = tmp.path();

        let attacks = [
            "../escape",
            "../../etc/passwd",
            "/etc/passwd",
            "..",
            ".",
            "",
            "a/b",
            "a\\b",
            "\0",
            "with\0null",
        ];

        for attack in attacks {
            let path = events_ahr_path(recordings, attack);
            assert!(
                path.starts_with(recordings),
                "session_id {:?} produced path {} which escapes recordings_dir {}",
                attack,
                path.display(),
                recordings.display()
            );
            // Belt-and-braces: even after textual prefix check, the
            // path must canonicalize (parent-dir-aware) inside the
            // recordings root. We approximate by walking the path and
            // ensuring no ParentDir component appears between the
            // root and the leaf — `events_ahr_path` should produce a
            // clean `<recordings_dir>/__invalid_session_id__/events.ahr`
            // for every attack.
            let suffix = path.strip_prefix(recordings).expect("starts_with checked above");
            for comp in suffix.components() {
                match comp {
                    std::path::Component::Normal(_) => {}
                    other => panic!(
                        "session_id {:?} produced suspicious component {:?} in path {}",
                        attack,
                        other,
                        path.display()
                    ),
                }
            }
        }
    }

    /// Regression: the writer registry must refuse to open an AHR file
    /// for an unsafe session_id. Combined with
    /// `events_ahr_path_blocks_traversal`, this proves the path
    /// traversal attack chain is closed at the writer boundary even
    /// when an upstream caller forgets to validate.
    #[test]
    fn registry_refuses_unsafe_session_id() {
        let tmp = TempDir::new().unwrap();
        let registry =
            AhrEventWriterRegistry::new(tmp.path().to_path_buf(), EventStoragePolicy::AhrOnly);

        // Try to write an event under an attacker-controlled session_id
        // that would have escaped recordings_dir pre-fix. The internal
        // `get_or_create_writer` should bail; `write_event` swallows
        // the error (logging a warning) and returns Ok, so verify by
        // confirming no escape file was created.
        let attacks = ["../escape", "/abs/path", "..", "", "/tmp/elsewhere"];
        for attack in attacks {
            let event = SessionEvent::status(ah_rest_api_contract::SessionStatus::Running, 0);
            let _ = registry.write_event(attack, &event, 0);
        }

        // No file should appear in /tmp/elsewhere or similar — and the
        // recordings_dir itself should contain at most a single
        // `__invalid_session_id__` directory (created by
        // `events_ahr_path` if any read-side call ever lands there)
        // and no traversal-escaping siblings.
        let escape_candidate = PathBuf::from("/tmp/elsewhere/events.ahr");
        assert!(
            !escape_candidate.exists(),
            "writer registry must not create files outside recordings_dir"
        );
    }

    #[test]
    fn is_safe_session_id_component_classifies_inputs() {
        // Real-world session ids — UUIDs and mux refs — must pass.
        assert!(is_safe_session_id_component(
            "0190f44d-89c0-7000-8000-000000000001"
        ));
        assert!(is_safe_session_id_component("mux:tmux-window:0"));
        assert!(is_safe_session_id_component("session_with_underscores"));
        assert!(is_safe_session_id_component("with-dash.and.dot"));

        // Path-traversal sentinels and embedded separators must fail.
        assert!(!is_safe_session_id_component(""));
        assert!(!is_safe_session_id_component("."));
        assert!(!is_safe_session_id_component(".."));
        assert!(!is_safe_session_id_component("../escape"));
        assert!(!is_safe_session_id_component("/abs"));
        assert!(!is_safe_session_id_component("\\abs"));
        assert!(!is_safe_session_id_component("a/b"));
        assert!(!is_safe_session_id_component("a\\b"));
        assert!(!is_safe_session_id_component("with\0null"));
    }

    #[test]
    fn test_event_kind_tags() {
        // Verify that we assign reasonable tags
        let thought = SessionEvent::thought("test".into(), None, 0);
        assert_eq!(session_event_kind_tag(&thought), EVENT_TAG_AGENT_MESSAGE);

        let tool = SessionEvent::tool_use(
            "bash".into(),
            "cmd".into(),
            "id".into(),
            ah_rest_api_contract::SessionToolStatus::Started,
            0,
        );
        assert_eq!(session_event_kind_tag(&tool), EVENT_TAG_TOOL_EXECUTION);

        let status = SessionEvent::status(SessionStatus::Running, 0);
        assert_eq!(session_event_kind_tag(&status), EVENT_TAG_SESSION_INFO);

        let input = SessionEvent::user_input("hello".into(), "text", None, None, 0);
        assert_eq!(session_event_kind_tag(&input), EVENT_TAG_USER_MESSAGE);
    }
}
