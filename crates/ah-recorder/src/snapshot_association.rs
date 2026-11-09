// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Snapshot Event Association
//!
//! This module provides the [`SnapshotEventAssociation`] structure which links
//! filesystem snapshots to specific events in the event timeline. This enables
//! precise tracking of which tool execution triggered each snapshot.
//!
//! The association supports two types of event indices:
//! - `expected_event_index`: Links to the ExpectedEventTimeline (planned tool calls)
//! - `observed_event_index`: Links to the ObservedEventTimeline (actual tool executions)
//!
//! This design allows correlation between:
//! - What the agent planned to do (expected events)
//! - What actually happened (observed events)
//! - The state of the filesystem at each point (snapshots)

use serde::{Deserialize, Serialize};

/// Sentinel value indicating no expected event is associated with this snapshot.
///
/// This matches the binary format where 0xFFFFFFFF represents "None" for the
/// expected_event_idx field.
pub const NO_EXPECTED_EVENT: u32 = 0xFFFFFFFF;

/// Association between a snapshot and the events that triggered it.
///
/// Each snapshot in an AHR recording can be linked to both expected and observed
/// events in the timeline. This enables precise time-travel functionality where
/// we can navigate to the exact state captured by a specific tool execution.
///
/// # Event Timeline Integration
///
/// The `expected_event_index` and `observed_event_index` fields reference indices
/// into their respective event timelines:
///
/// - **ExpectedEventTimeline**: Contains tool calls as planned by the agent,
///   before execution. An expected event may not have a corresponding observed
///   event if the tool call was cancelled or failed.
///
/// - **ObservedEventTimeline**: Contains tool executions as they actually occurred,
///   including their outputs and side effects.
///
/// # Terminal Positioning
///
/// The `pty_byte_offset` and `terminal_line_index` fields enable precise positioning
/// within the terminal output during replay:
///
/// - `pty_byte_offset`: The exact byte position in the PTY stream at snapshot time
/// - `terminal_line_index`: The corresponding terminal line (computed during replay)
///
/// # Example
///
/// ```rust
/// use ah_recorder::SnapshotEventAssociation;
///
/// // Create association for a snapshot triggered by observed event 5
/// let assoc = SnapshotEventAssociation::new(1, 5, 1024, 1234567890)
///     .with_expected_event(3)  // Link to expected event 3
///     .with_label("post-build-snapshot".to_string());
///
/// assert_eq!(assoc.snapshot_id, 1);
/// assert_eq!(assoc.observed_event_index, 5);
/// assert_eq!(assoc.expected_event_index, Some(3));
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotEventAssociation {
    /// Unique identifier for the snapshot.
    ///
    /// This corresponds to the snapshot_id field in RecSnapshot and can be used
    /// to cross-reference with filesystem snapshot storage.
    pub snapshot_id: u64,

    /// Index into the ExpectedEventTimeline, if this snapshot was triggered
    /// by a planned tool call.
    ///
    /// This is `None` for snapshots that were triggered manually or by events
    /// that weren't part of the expected tool call sequence.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_event_index: Option<u32>,

    /// Index into the ObservedEventTimeline.
    ///
    /// Every snapshot must be associated with an observed event, as snapshots
    /// are only taken when actual execution occurs.
    pub observed_event_index: u32,

    /// PTY byte offset at the time the snapshot was taken.
    ///
    /// This is the byte position in the raw PTY output stream and can be used
    /// to correlate with RecData records in the AHR file for precise terminal
    /// state reconstruction.
    pub pty_byte_offset: u64,

    /// Terminal line index at snapshot time, computed during replay.
    ///
    /// This represents the cursor line position when the snapshot was taken.
    /// It's computed by replaying the PTY data through a vt100 terminal emulator
    /// up to `pty_byte_offset`. This field is `None` if the terminal position
    /// hasn't been computed yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_line_index: Option<usize>,

    /// Timestamp when the snapshot was taken, in nanoseconds since UNIX epoch.
    ///
    /// Uses CLOCK_REALTIME for wall-clock time consistency with other AHR records.
    pub timestamp_ns: u64,

    /// Optional human-readable label for this snapshot.
    ///
    /// Labels help identify significant snapshots during debugging and replay,
    /// e.g., "pre-build", "post-test-run", "after-file-edit".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl SnapshotEventAssociation {
    /// Create a new snapshot event association.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - Unique identifier for the snapshot
    /// * `observed_event_index` - Index into the ObservedEventTimeline
    /// * `pty_byte_offset` - PTY byte offset at snapshot time
    /// * `timestamp_ns` - Timestamp in nanoseconds since UNIX epoch
    ///
    /// # Returns
    ///
    /// A new `SnapshotEventAssociation` with no expected event index, terminal
    /// line index, or label set.
    pub fn new(
        snapshot_id: u64,
        observed_event_index: u32,
        pty_byte_offset: u64,
        timestamp_ns: u64,
    ) -> Self {
        Self {
            snapshot_id,
            expected_event_index: None,
            observed_event_index,
            pty_byte_offset,
            terminal_line_index: None,
            timestamp_ns,
            label: None,
        }
    }

    /// Associate this snapshot with an expected event index.
    ///
    /// This links the snapshot to a planned tool call in the ExpectedEventTimeline.
    ///
    /// # Arguments
    ///
    /// * `index` - Index into the ExpectedEventTimeline
    ///
    /// # Returns
    ///
    /// Self for method chaining.
    pub fn with_expected_event(mut self, index: u32) -> Self {
        self.expected_event_index = Some(index);
        self
    }

    /// Set a human-readable label for this snapshot.
    ///
    /// # Arguments
    ///
    /// * `label` - Descriptive label for the snapshot
    ///
    /// # Returns
    ///
    /// Self for method chaining.
    pub fn with_label(mut self, label: String) -> Self {
        self.label = Some(label);
        self
    }

    /// Set the terminal line index for this snapshot.
    ///
    /// This is typically called during replay when the terminal position
    /// has been computed by replaying PTY data through vt100.
    ///
    /// # Arguments
    ///
    /// * `line` - Terminal line index (0-based)
    ///
    /// # Returns
    ///
    /// Self for method chaining.
    pub fn with_terminal_line(mut self, line: usize) -> Self {
        self.terminal_line_index = Some(line);
        self
    }

    /// Convert expected_event_index to u32 for binary serialization.
    ///
    /// Returns `NO_EXPECTED_EVENT` (0xFFFFFFFF) if no expected event is set.
    pub fn expected_event_index_raw(&self) -> u32 {
        self.expected_event_index.unwrap_or(NO_EXPECTED_EVENT)
    }

    /// Create from raw binary values.
    ///
    /// This is used when reading from the binary AHR format.
    ///
    /// # Arguments
    ///
    /// * `snapshot_id` - Unique identifier for the snapshot
    /// * `expected_event_idx_raw` - Raw u32 value (0xFFFFFFFF means None)
    /// * `observed_event_idx` - Index into the ObservedEventTimeline
    /// * `pty_byte_offset` - PTY byte offset at snapshot time
    /// * `timestamp_ns` - Timestamp in nanoseconds since UNIX epoch
    pub fn from_raw(
        snapshot_id: u64,
        expected_event_idx_raw: u32,
        observed_event_idx: u32,
        pty_byte_offset: u64,
        timestamp_ns: u64,
    ) -> Self {
        Self {
            snapshot_id,
            expected_event_index: if expected_event_idx_raw == NO_EXPECTED_EVENT {
                None
            } else {
                Some(expected_event_idx_raw)
            },
            observed_event_index: observed_event_idx,
            pty_byte_offset,
            terminal_line_index: None,
            timestamp_ns,
            label: None,
        }
    }

    /// Check if this snapshot has an associated expected event.
    pub fn has_expected_event(&self) -> bool {
        self.expected_event_index.is_some()
    }

    /// Check if the terminal line index has been computed.
    pub fn has_terminal_line(&self) -> bool {
        self.terminal_line_index.is_some()
    }
}

/// The CoW snapshots that bracket one traced command: the session's latest
/// snapshot when the command started (`pre`) and the first snapshot taken
/// after it ended (`post`), with the post snapshot's reclaimable bytes when
/// its producer reported them (OpenTelemetry export, milestone M3).
///
/// Spec: `specs/OpenTelemetry-Observability-Export.md` § "Session, Campaign,
/// Command, and Snapshot Spans". The association is made by the event fusion
/// buffer, which sees every snapshot the recorder registers
/// ([`crate::event_fusion::EventFusionBuffer`]); this type only carries it
/// onto the `ah.command_exec` span.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandSnapshotAssociation {
    /// The snapshot the command's filesystem started from (see
    /// [`Self::apply_to_span`] for how a snapshot is named).
    pub pre_id: Option<String>,
    /// The snapshot that captured the command's effects.
    pub post_id: Option<String>,
    /// Bytes deleting the post snapshot would free
    /// (`SnapshotUsage::used_bytes` of a provider that can attribute them).
    pub reclaimable_bytes: Option<u64>,
}

/// `ah.command_exec` attribute: the pre-command snapshot id.
pub const ATTR_SNAPSHOT_PRE_ID: &str = "ah.snapshot.pre_id";
/// `ah.command_exec` attribute: the post-command snapshot id.
pub const ATTR_SNAPSHOT_POST_ID: &str = "ah.snapshot.post_id";
/// `ah.command_exec` attribute: reclaimable bytes of the post snapshot.
pub const ATTR_SNAPSHOT_RECLAIMABLE_BYTES: &str = "ah.snapshot.reclaimable_bytes";

impl CommandSnapshotAssociation {
    /// Stamp the known snapshot attributes on `span`; an unknown one is
    /// omitted, never reported as empty or zero. A snapshot the recorder
    /// numbered is named by its `RecSnapshot::snapshot_id` in decimal; one it
    /// records as pending (id 0, a snapshot-service snapshot) by the
    /// provider's snapshot id the service reported with it.
    pub fn apply_to_span(&self, span: &mut ah_otel::SpanRecord) {
        if let Some(pre) = &self.pre_id {
            span.set_attribute(ATTR_SNAPSHOT_PRE_ID, pre.as_str());
        }
        if let Some(post) = &self.post_id {
            span.set_attribute(ATTR_SNAPSHOT_POST_ID, post.as_str());
        }
        if let Some(bytes) = self.reclaimable_bytes {
            span.set_attribute(ATTR_SNAPSHOT_RECLAIMABLE_BYTES, bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies SnapshotEventAssociation creates with correct default values.
    #[test]
    fn test_snapshot_event_association_creation() {
        let assoc = SnapshotEventAssociation::new(42, 5, 1024, 1234567890);

        assert_eq!(assoc.snapshot_id, 42);
        assert_eq!(assoc.observed_event_index, 5);
        assert_eq!(assoc.pty_byte_offset, 1024);
        assert_eq!(assoc.timestamp_ns, 1234567890);
        assert_eq!(assoc.expected_event_index, None);
        assert_eq!(assoc.terminal_line_index, None);
        assert_eq!(assoc.label, None);

        // Verify raw conversion for None
        assert_eq!(assoc.expected_event_index_raw(), NO_EXPECTED_EVENT);
        assert!(!assoc.has_expected_event());
        assert!(!assoc.has_terminal_line());
    }

    /// Verifies builder methods chain correctly and set values.
    #[test]
    fn test_snapshot_event_association_builder_methods() {
        let assoc = SnapshotEventAssociation::new(1, 10, 2048, 9999999999)
            .with_expected_event(3)
            .with_label("test-snapshot".to_string())
            .with_terminal_line(42);

        assert_eq!(assoc.snapshot_id, 1);
        assert_eq!(assoc.observed_event_index, 10);
        assert_eq!(assoc.pty_byte_offset, 2048);
        assert_eq!(assoc.timestamp_ns, 9999999999);
        assert_eq!(assoc.expected_event_index, Some(3));
        assert_eq!(assoc.terminal_line_index, Some(42));
        assert_eq!(assoc.label, Some("test-snapshot".to_string()));

        // Verify raw conversion for Some
        assert_eq!(assoc.expected_event_index_raw(), 3);
        assert!(assoc.has_expected_event());
        assert!(assoc.has_terminal_line());
    }

    /// Verifies from_raw handles NO_EXPECTED_EVENT sentinel correctly.
    #[test]
    fn test_snapshot_event_association_from_raw() {
        // Test with NO_EXPECTED_EVENT
        let assoc1 = SnapshotEventAssociation::from_raw(1, NO_EXPECTED_EVENT, 5, 1000, 12345);
        assert_eq!(assoc1.expected_event_index, None);

        // Test with valid expected event
        let assoc2 = SnapshotEventAssociation::from_raw(2, 7, 8, 2000, 67890);
        assert_eq!(assoc2.expected_event_index, Some(7));
        assert_eq!(assoc2.observed_event_index, 8);
    }

    /// Verifies JSON serialization and deserialization round-trip.
    #[test]
    fn test_snapshot_event_association_serialization() {
        let original = SnapshotEventAssociation::new(100, 20, 4096, 1111111111)
            .with_expected_event(15)
            .with_label("roundtrip-test".to_string())
            .with_terminal_line(99);

        // Serialize to JSON
        let json = serde_json::to_string(&original).expect("Failed to serialize");

        // Verify JSON structure
        assert!(json.contains("\"snapshot_id\":100"));
        assert!(json.contains("\"expected_event_index\":15"));
        assert!(json.contains("\"observed_event_index\":20"));
        assert!(json.contains("\"pty_byte_offset\":4096"));
        assert!(json.contains("\"terminal_line_index\":99"));
        assert!(json.contains("\"timestamp_ns\":1111111111"));
        assert!(json.contains("\"label\":\"roundtrip-test\""));

        // Deserialize back
        let deserialized: SnapshotEventAssociation =
            serde_json::from_str(&json).expect("Failed to deserialize");

        assert_eq!(original, deserialized);
    }

    /// Verifies JSON serialization skips None fields correctly.
    #[test]
    fn test_snapshot_event_association_serialization_skip_none() {
        let assoc = SnapshotEventAssociation::new(1, 2, 3, 4);

        let json = serde_json::to_string(&assoc).expect("Failed to serialize");

        // These optional fields should not appear when None
        assert!(!json.contains("expected_event_index"));
        assert!(!json.contains("terminal_line_index"));
        assert!(!json.contains("label"));
    }

    /// Verifies equality comparison works correctly.
    #[test]
    fn test_snapshot_event_association_equality() {
        let assoc1 = SnapshotEventAssociation::new(1, 2, 3, 4)
            .with_expected_event(5)
            .with_label("test".to_string());

        let assoc2 = SnapshotEventAssociation::new(1, 2, 3, 4)
            .with_expected_event(5)
            .with_label("test".to_string());

        let assoc3 = SnapshotEventAssociation::new(1, 2, 3, 4)
            .with_expected_event(6) // Different expected event
            .with_label("test".to_string());

        assert_eq!(assoc1, assoc2);
        assert_ne!(assoc1, assoc3);
    }
}
