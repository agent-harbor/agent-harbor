// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AHR Event Types
//!
//! This module defines the event types emitted during AHR file replay.
//! These events represent the chronological sequence of terminal operations
//! that were recorded in an AHR file.

/// Events emitted by the AHR reader during replay
///
/// These events represent the chronological sequence of terminal operations
/// that were recorded in an AHR file.
#[derive(Debug, Clone)]
pub enum AhrEvent {
    /// PTY data record containing raw terminal output
    Data {
        ts_ns: u64,
        start_byte_off: u64,
        data: Vec<u8>,
    },
    /// Terminal resize record
    Resize { ts_ns: u64, cols: u16, rows: u16 },
    /// Filesystem snapshot record
    Snapshot(AhrSnapshot),
    /// Agent event record (tool executions, thoughts, status changes, etc.)
    AgentEvent {
        ts_ns: u64,
        event_idx: u32,
        event_kind_tag: u8,
        payload: Vec<u8>,
    },
}

/// A snapshot event from an AHR file
///
/// Contains the basic snapshot information read from the AHR format,
/// including event association indices for correlating with tool executions.
///
/// # Event Association
///
/// The `expected_event_index` and `observed_event_index` fields enable correlation
/// between snapshots and tool executions:
///
/// - `expected_event_index`: Links to a planned tool call in the ExpectedEventTimeline.
///   This is `None` for snapshots that weren't triggered by a planned event.
///
/// - `observed_event_index`: Links to an actual tool execution in the ObservedEventTimeline.
///   This is `None` for legacy AHR files that don't contain event indices.
///
/// # Example
///
/// ```rust
/// use ah_recorder::AhrSnapshot;
///
/// // Create a snapshot with event association
/// let snapshot = AhrSnapshot::new(1234567890)
///     .with_label("post-build".to_string())
///     .with_expected_event(3)
///     .with_observed_event(5);
///
/// assert_eq!(snapshot.expected_event_index, Some(3));
/// assert_eq!(snapshot.observed_event_index, Some(5));
/// ```
#[derive(Debug, Clone)]
pub struct AhrSnapshot {
    /// Timestamp in nanoseconds since UNIX epoch
    pub ts_ns: u64,
    /// Label for this snapshot (optional, for human readability)
    pub label: Option<String>,
    /// Index into ExpectedEventTimeline (if matched to a planned tool call)
    pub expected_event_index: Option<u32>,
    /// Index into ObservedEventTimeline (if available)
    pub observed_event_index: Option<u32>,
    /// PTY byte offset at snapshot time (for terminal positioning)
    pub pty_byte_offset: Option<u64>,
    /// Unique identifier for the filesystem snapshot
    pub snapshot_id: Option<u64>,
    /// Terminal line index at snapshot time, computed by `record_snapshot()`.
    ///
    /// This is the absolute line index (including scrollback) of the cursor
    /// position when the snapshot was recorded. It is `None` until
    /// `TerminalState::record_snapshot()` populates it from the vt100 parser.
    pub terminal_line_index: Option<usize>,
}

impl AhrSnapshot {
    /// Create a new AhrSnapshot with the given timestamp.
    ///
    /// All optional fields are initialized to None.
    pub fn new(ts_ns: u64) -> Self {
        Self {
            ts_ns,
            label: None,
            expected_event_index: None,
            observed_event_index: None,
            pty_byte_offset: None,
            snapshot_id: None,
            terminal_line_index: None,
        }
    }

    /// Set the label for this snapshot.
    pub fn with_label(mut self, label: String) -> Self {
        self.label = Some(label);
        self
    }

    /// Set the expected event index for this snapshot.
    pub fn with_expected_event(mut self, index: u32) -> Self {
        self.expected_event_index = Some(index);
        self
    }

    /// Set the observed event index for this snapshot.
    pub fn with_observed_event(mut self, index: u32) -> Self {
        self.observed_event_index = Some(index);
        self
    }

    /// Set the PTY byte offset for this snapshot.
    pub fn with_pty_byte_offset(mut self, offset: u64) -> Self {
        self.pty_byte_offset = Some(offset);
        self
    }

    /// Set the snapshot ID for this snapshot.
    pub fn with_snapshot_id(mut self, id: u64) -> Self {
        self.snapshot_id = Some(id);
        self
    }

    /// Set the terminal line index for this snapshot.
    pub fn with_terminal_line(mut self, line: usize) -> Self {
        self.terminal_line_index = Some(line);
        self
    }

    /// Check if this snapshot has an associated expected event.
    pub fn has_expected_event(&self) -> bool {
        self.expected_event_index.is_some()
    }

    /// Check if this snapshot has an associated observed event.
    pub fn has_observed_event(&self) -> bool {
        self.observed_event_index.is_some()
    }

    /// Check if the terminal line index has been computed.
    pub fn has_terminal_line(&self) -> bool {
        self.terminal_line_index.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies AhrSnapshot creates with correct default values.
    #[test]
    fn test_ahr_snapshot_creation() {
        let snapshot = AhrSnapshot::new(1234567890);

        assert_eq!(snapshot.ts_ns, 1234567890);
        assert_eq!(snapshot.label, None);
        assert_eq!(snapshot.expected_event_index, None);
        assert_eq!(snapshot.observed_event_index, None);
        assert_eq!(snapshot.pty_byte_offset, None);
        assert_eq!(snapshot.snapshot_id, None);
        assert_eq!(snapshot.terminal_line_index, None);
        assert!(!snapshot.has_expected_event());
        assert!(!snapshot.has_observed_event());
        assert!(!snapshot.has_terminal_line());
    }

    /// Verifies builder methods chain correctly and set values.
    #[test]
    fn test_ahr_snapshot_builder_methods() {
        let snapshot = AhrSnapshot::new(9999999999)
            .with_label("test-label".to_string())
            .with_expected_event(5)
            .with_observed_event(10)
            .with_pty_byte_offset(2048)
            .with_snapshot_id(42)
            .with_terminal_line(15);

        assert_eq!(snapshot.ts_ns, 9999999999);
        assert_eq!(snapshot.label, Some("test-label".to_string()));
        assert_eq!(snapshot.expected_event_index, Some(5));
        assert_eq!(snapshot.observed_event_index, Some(10));
        assert_eq!(snapshot.pty_byte_offset, Some(2048));
        assert_eq!(snapshot.snapshot_id, Some(42));
        assert_eq!(snapshot.terminal_line_index, Some(15));
        assert!(snapshot.has_expected_event());
        assert!(snapshot.has_observed_event());
        assert!(snapshot.has_terminal_line());
    }

    /// Verifies AhrEvent variants can be constructed correctly.
    #[test]
    fn test_ahr_event_variants() {
        let data_event = AhrEvent::Data {
            ts_ns: 1000,
            start_byte_off: 0,
            data: b"hello".to_vec(),
        };

        let resize_event = AhrEvent::Resize {
            ts_ns: 2000,
            cols: 80,
            rows: 24,
        };

        let snapshot_event = AhrEvent::Snapshot(
            AhrSnapshot::new(3000)
                .with_label("checkpoint".to_string())
                .with_observed_event(1),
        );

        // Verify matching works
        match data_event {
            AhrEvent::Data { ts_ns, .. } => assert_eq!(ts_ns, 1000),
            _ => panic!("Expected Data event"),
        }

        match resize_event {
            AhrEvent::Resize { cols, rows, .. } => {
                assert_eq!(cols, 80);
                assert_eq!(rows, 24);
            }
            _ => panic!("Expected Resize event"),
        }

        match snapshot_event {
            AhrEvent::Snapshot(s) => {
                assert_eq!(s.label, Some("checkpoint".to_string()));
                assert_eq!(s.observed_event_index, Some(1));
            }
            _ => panic!("Expected Snapshot event"),
        }
    }
}
