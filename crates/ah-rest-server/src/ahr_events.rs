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
    EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_FILE_MODIFICATION, EVENT_TAG_SESSION_INFO,
    EVENT_TAG_SUB_AGENT_START, EVENT_TAG_TOOL_EXECUTION, EVENT_TAG_USER_MESSAGE, RecAgentEvent,
    Record,
};
use ah_recorder::reader::AhrReader;
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_rest_api_contract::SessionEvent;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::{debug, trace, warn};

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

    /// Get or create the AHR writer for a session's events file.
    fn get_or_create_writer(&self, session_id: &str) -> Result<Arc<Mutex<AhrWriter>>> {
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

    /// Append an already-decoded AHR `Record` to the session's events file.
    ///
    /// Used by the M10 upstream-append REST endpoint, which receives raw
    /// AHR record frames produced by a remote daemon and persists them
    /// verbatim to the same per-session `events.ahr` the local writer
    /// uses. Bypasses `policy.writes_to_ahr()` because upstream callers
    /// already filtered.
    pub fn write_raw_record(&self, session_id: &str, record: Record) -> Result<()> {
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

/// Build the path to a session's events AHR file.
pub fn events_ahr_path(recordings_dir: &Path, session_id: &str) -> PathBuf {
    recordings_dir.join(session_id).join("events.ahr")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{SessionEvent, SessionStatus};
    use tempfile::TempDir;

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
    fn test_missing_file_returns_empty() {
        let path = PathBuf::from("/nonexistent/events.ahr");
        let events = reconstruct_session_events(&path).unwrap();
        assert!(events.is_empty());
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
