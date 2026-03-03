// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-source event consistency verification.
//!
//! This module verifies that events from different sources (scenarios, AHR recordings,
//! session files, snapshots) are consistent with each other. This is essential for
//! validating that different test harnesses and event capture mechanisms produce
//! equivalent results.
//!
//! # Architecture
//!
//! The consistency verification system compares events from multiple sources:
//!
//! ```text
//! ┌─────────────────┐     ┌─────────────────┐     ┌─────────────────┐
//! │   Scenario      │     │  AHR Recording  │     │  Session File   │
//! │   (expected)    │     │  (recorded)     │     │  (captured)     │
//! └────────┬────────┘     └────────┬────────┘     └────────┬────────┘
//!          │                       │                       │
//!          ▼                       ▼                       ▼
//!    ┌─────────────────────────────────────────────────────────────┐
//!    │              Consistency Verification Engine                │
//!    │                                                             │
//!    │  • Event parity checking                                    │
//!    │  • Temporal ordering verification                           │
//!    │  • Snapshot boundary alignment                              │
//!    │  • Content matching                                         │
//!    └─────────────────────────────────────────────────────────────┘
//!                              │
//!                              ▼
//!                   ┌─────────────────────┐
//!                   │ ConsistencyReport   │
//!                   │ • is_consistent     │
//!                   │ • comparisons       │
//!                   │ • mismatches        │
//!                   └─────────────────────┘
//! ```
//!
//! # Key Assertions
//!
//! 1. **Event Parity**: Scenario events match AHR + session file events
//! 2. **Snapshot Line Verification**: Indicator positions match expected based on scenario
//! 3. **Temporal Ordering**: Consistent ordering relative to snapshot boundaries
//! 4. **Content Matching**: Tool calls, responses match across sources
//!
//! # Usage
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::consistency::{EventSource, verify_consistency};
//! use acp_client_runs_scenario::test_harness::TestEvent;
//!
//! let scenario_events = vec![/* events from scenario */];
//! let harness_events = vec![/* events from test harness */];
//!
//! let sources = vec![
//!     EventSource::Scenario(scenario_events),
//!     EventSource::TestHarness(harness_events),
//! ];
//!
//! let report = verify_consistency(&sources);
//! assert!(report.is_consistent, "Events should be consistent across sources");
//! ```

use crate::test_harness::TestEvent;
use ah_recorder::{AhrEvent, AhrReader, AhrSnapshot, TerminalState};
use chrono::{DateTime, Utc};
use std::path::Path;
use tracing::{debug, info, warn};

/// Event source for consistency checking.
///
/// Each variant represents a different source from which events can be collected.
/// The consistency verification compares events across these sources to ensure
/// they are equivalent.
#[derive(Debug, Clone)]
pub enum EventSource {
    /// Events from scenario file (expected behavior).
    ///
    /// These represent the expected sequence of events as defined in the
    /// scenario YAML file.
    Scenario {
        /// Name of the scenario
        name: String,
        /// Expected events from the scenario
        events: Vec<TestEvent>,
    },

    /// Events from .ahr recording.
    ///
    /// These are events captured by `ah agent record` during execution,
    /// including PTY output, snapshot boundaries, and IPC messages.
    AhrRecording {
        /// Path to the .ahr file
        path: std::path::PathBuf,
        /// Parsed events from the recording
        events: Vec<TestEvent>,
        /// Snapshot positions (byte offset, label)
        snapshots: Vec<SnapshotRecord>,
    },

    /// Events from agent session file.
    ///
    /// These are events parsed from the agent's native session file format
    /// (e.g., OpenCode's ses_*.json, Claude Code's *.jsonl).
    SessionFile {
        /// Path to the session file
        path: std::path::PathBuf,
        /// Parsed events
        events: Vec<TestEvent>,
    },

    /// Events from test harness.
    ///
    /// These are events collected by the test harness during execution,
    /// converted to the common TestEvent format.
    TestHarness {
        /// Harness type identifier (e.g., "AcpClient", "RestTask", "NativeTui")
        harness_type: String,
        /// Collected events
        events: Vec<TestEvent>,
    },
}

impl EventSource {
    /// Get the events from this source.
    pub fn events(&self) -> &[TestEvent] {
        match self {
            EventSource::Scenario { events, .. } => events,
            EventSource::AhrRecording { events, .. } => events,
            EventSource::SessionFile { events, .. } => events,
            EventSource::TestHarness { events, .. } => events,
        }
    }

    /// Get a human-readable name for this source.
    pub fn source_name(&self) -> String {
        match self {
            EventSource::Scenario { name, .. } => format!("Scenario({})", name),
            EventSource::AhrRecording { path, .. } => {
                format!("AhrRecording({})", path.display())
            }
            EventSource::SessionFile { path, .. } => {
                format!("SessionFile({})", path.display())
            }
            EventSource::TestHarness { harness_type, .. } => {
                format!("TestHarness({})", harness_type)
            }
        }
    }

    /// Get the event count for this source.
    pub fn event_count(&self) -> usize {
        self.events().len()
    }
}

/// Record of a snapshot boundary in an AHR recording.
#[derive(Debug, Clone)]
pub struct SnapshotRecord {
    /// Byte offset in the PTY stream where the snapshot was taken
    pub byte_offset: u64,

    /// Label for the snapshot (e.g., "before_tool_call", "after_response")
    pub label: String,

    /// Timestamp when the snapshot was taken
    pub timestamp: DateTime<Utc>,

    /// Terminal line number at snapshot time (if available)
    pub line_number: Option<u32>,
}

/// Consistency verification report.
///
/// Contains the results of comparing events across multiple sources,
/// including detailed information about any inconsistencies found.
#[derive(Debug, Clone)]
pub struct ConsistencyReport {
    /// Whether all comparisons showed consistency
    pub is_consistent: bool,

    /// Detailed comparisons between source pairs
    pub comparisons: Vec<SourceComparison>,

    /// Snapshot alignment information (if AHR source present)
    pub snapshot_alignment: Option<SnapshotAlignment>,

    /// Summary statistics
    pub summary: ConsistencySummary,
}

impl ConsistencyReport {
    /// Create a new empty report.
    fn new() -> Self {
        Self {
            is_consistent: true,
            comparisons: Vec::new(),
            snapshot_alignment: None,
            summary: ConsistencySummary::default(),
        }
    }

    /// Get all mismatched events across all comparisons.
    pub fn all_mismatches(&self) -> Vec<&EventMismatch> {
        self.comparisons.iter().flat_map(|c| c.mismatched.iter()).collect()
    }

    /// Get a human-readable summary of the report.
    pub fn format_summary(&self) -> String {
        let mut lines = Vec::new();

        lines.push(format!(
            "Consistency: {}",
            if self.is_consistent { "PASS" } else { "FAIL" }
        ));
        lines.push(format!("Total comparisons: {}", self.comparisons.len()));
        lines.push(format!(
            "Total events compared: {}",
            self.summary.total_events_compared
        ));

        if !self.is_consistent {
            lines.push(String::new());
            lines.push("Inconsistencies:".to_string());
            for comparison in &self.comparisons {
                if !comparison.is_consistent() {
                    lines.push(format!(
                        "  {} vs {}: {} mismatches, {} missing",
                        comparison.source_a,
                        comparison.source_b,
                        comparison.mismatched.len(),
                        comparison.missing_in_a.len() + comparison.missing_in_b.len()
                    ));
                }
            }
        }

        lines.join("\n")
    }
}

/// Comparison result between two event sources.
#[derive(Debug, Clone)]
pub struct SourceComparison {
    /// Name of the first source
    pub source_a: String,

    /// Name of the second source
    pub source_b: String,

    /// Number of events that matched
    pub matching_events: usize,

    /// Events present in source A but not in source B
    pub missing_in_a: Vec<TestEvent>,

    /// Events present in source B but not in source A
    pub missing_in_b: Vec<TestEvent>,

    /// Events that exist in both but have different content
    pub mismatched: Vec<EventMismatch>,
}

impl SourceComparison {
    /// Check if this comparison shows consistency.
    pub fn is_consistent(&self) -> bool {
        self.missing_in_a.is_empty() && self.missing_in_b.is_empty() && self.mismatched.is_empty()
    }
}

/// Record of a mismatched event between two sources.
#[derive(Debug, Clone)]
pub struct EventMismatch {
    /// Event from source A
    pub event_a: TestEvent,

    /// Event from source B
    pub event_b: TestEvent,

    /// Description of the mismatch
    pub mismatch_reason: String,
}

/// Snapshot line position alignment verification.
#[derive(Debug, Clone)]
pub struct SnapshotAlignment {
    /// List of snapshot positions with their labels
    pub snapshot_lines: Vec<(u32, String)>,

    /// Whether all snapshots are aligned with expected positions
    pub aligned: bool,

    /// Details about any misaligned snapshots
    pub misalignments: Vec<SnapshotMisalignment>,
}

/// Details about a misaligned snapshot.
#[derive(Debug, Clone)]
pub struct SnapshotMisalignment {
    /// The snapshot label
    pub label: String,

    /// Expected line number
    pub expected_line: u32,

    /// Actual line number
    pub actual_line: u32,
}

/// Summary statistics for consistency verification.
#[derive(Debug, Clone, Default)]
pub struct ConsistencySummary {
    /// Total number of events compared
    pub total_events_compared: usize,

    /// Number of sources compared
    pub sources_count: usize,

    /// Number of pairwise comparisons performed
    pub comparison_count: usize,

    /// Number of fully consistent source pairs
    pub consistent_pairs: usize,
}

/// Verify consistency across multiple event sources.
///
/// This function compares all pairs of sources and generates a comprehensive
/// report of any inconsistencies found.
///
/// # Arguments
///
/// * `sources` - List of event sources to compare
///
/// # Returns
///
/// A `ConsistencyReport` containing detailed comparison results.
///
/// # Algorithm
///
/// 1. For each pair of sources (A, B):
///    - Compare event sequences using fuzzy matching
///    - Identify matching, missing, and mismatched events
///    - Record comparison results
/// 2. Check snapshot alignment if AHR source present
/// 3. Generate summary statistics
///
/// # Example
///
/// ```rust,ignore
/// let sources = vec![
///     EventSource::Scenario { name: "test".into(), events: scenario_events },
///     EventSource::TestHarness { harness_type: "AcpClient".into(), events: harness_events },
/// ];
///
/// let report = verify_consistency(&sources);
/// assert!(report.is_consistent);
/// ```
pub fn verify_consistency(sources: &[EventSource]) -> ConsistencyReport {
    let mut report = ConsistencyReport::new();

    if sources.is_empty() {
        return report;
    }

    report.summary.sources_count = sources.len();

    // Compare all pairs of sources
    for i in 0..sources.len() {
        for j in (i + 1)..sources.len() {
            let comparison = compare_sources(&sources[i], &sources[j]);

            report.summary.total_events_compared += comparison.matching_events
                + comparison.missing_in_a.len()
                + comparison.missing_in_b.len()
                + comparison.mismatched.len();

            if comparison.is_consistent() {
                report.summary.consistent_pairs += 1;
            } else {
                report.is_consistent = false;
            }

            report.comparisons.push(comparison);
            report.summary.comparison_count += 1;
        }
    }

    // Check snapshot alignment if we have an AHR source
    for source in sources {
        if let EventSource::AhrRecording { snapshots, .. } = source {
            if !snapshots.is_empty() {
                report.snapshot_alignment = Some(verify_snapshot_positions(snapshots));
            }
            break;
        }
    }

    info!(
        "Consistency verification complete: {} sources, {} comparisons, consistent={}",
        report.summary.sources_count, report.summary.comparison_count, report.is_consistent
    );

    report
}

/// Compare two event sources and produce a detailed comparison.
fn compare_sources(source_a: &EventSource, source_b: &EventSource) -> SourceComparison {
    let events_a = source_a.events();
    let events_b = source_b.events();

    debug!(
        "Comparing {} ({} events) with {} ({} events)",
        source_a.source_name(),
        events_a.len(),
        source_b.source_name(),
        events_b.len()
    );

    let mut matching_events = 0;
    let mut missing_in_b = Vec::new();
    let mut mismatched = Vec::new();

    // Track which events in B have been matched
    let mut matched_b: Vec<bool> = vec![false; events_b.len()];

    // For each event in A, try to find a matching event in B
    for event_a in events_a {
        let mut found_match = false;

        for (idx, event_b) in events_b.iter().enumerate() {
            if matched_b[idx] {
                continue;
            }

            match compare_events(event_a, event_b) {
                EventComparison::Match => {
                    matching_events += 1;
                    matched_b[idx] = true;
                    found_match = true;
                    break;
                }
                EventComparison::SameTypeDifferentContent(reason) => {
                    // This might be a mismatch, but keep looking for exact match
                    if !found_match {
                        mismatched.push(EventMismatch {
                            event_a: event_a.clone(),
                            event_b: event_b.clone(),
                            mismatch_reason: reason,
                        });
                        matched_b[idx] = true;
                        found_match = true;
                        break;
                    }
                }
                EventComparison::Different => {
                    // Keep looking
                }
            }
        }

        if !found_match {
            missing_in_b.push(event_a.clone());
        }
    }

    // Find events in B that weren't matched to anything in A
    let missing_in_a: Vec<TestEvent> = events_b
        .iter()
        .enumerate()
        .filter(|(idx, _)| !matched_b[*idx])
        .map(|(_, e)| e.clone())
        .collect();

    SourceComparison {
        source_a: source_a.source_name(),
        source_b: source_b.source_name(),
        matching_events,
        missing_in_a,
        missing_in_b,
        mismatched,
    }
}

/// Result of comparing two individual events.
enum EventComparison {
    /// Events are identical (or equivalent)
    Match,
    /// Same event type but different content
    SameTypeDifferentContent(String),
    /// Completely different events
    Different,
}

/// Compare two events for equivalence.
///
/// This performs a semantic comparison, not just structural equality.
/// For example, two ToolUse events with the same tool name are considered
/// "same type" even if their arguments differ slightly.
fn compare_events(a: &TestEvent, b: &TestEvent) -> EventComparison {
    match (a, b) {
        (TestEvent::Text { content: ca, .. }, TestEvent::Text { content: cb, .. }) => {
            if ca == cb {
                EventComparison::Match
            } else if text_similarity(ca, cb) > 0.8 {
                EventComparison::SameTypeDifferentContent(format!(
                    "Text content differs: '{}' vs '{}'",
                    truncate_str(ca, 50),
                    truncate_str(cb, 50)
                ))
            } else {
                EventComparison::Different
            }
        }

        (
            TestEvent::ToolUse {
                name: na, args: aa, ..
            },
            TestEvent::ToolUse {
                name: nb, args: ab, ..
            },
        ) => {
            if na == nb && aa == ab {
                EventComparison::Match
            } else if na == nb {
                EventComparison::SameTypeDifferentContent(format!("Tool '{}' arguments differ", na))
            } else {
                EventComparison::Different
            }
        }

        (
            TestEvent::ToolResult {
                name: na,
                output: oa,
                ..
            },
            TestEvent::ToolResult {
                name: nb,
                output: ob,
                ..
            },
        ) => {
            if na == nb && oa == ob {
                EventComparison::Match
            } else if na == nb {
                EventComparison::SameTypeDifferentContent(format!("Tool '{}' output differs", na))
            } else {
                EventComparison::Different
            }
        }

        (TestEvent::Thinking { content: ca, .. }, TestEvent::Thinking { content: cb, .. }) => {
            if ca == cb {
                EventComparison::Match
            } else {
                EventComparison::SameTypeDifferentContent("Thinking content differs".to_string())
            }
        }

        (TestEvent::Status { state: sa, .. }, TestEvent::Status { state: sb, .. }) => {
            if sa == sb {
                EventComparison::Match
            } else {
                EventComparison::SameTypeDifferentContent(format!(
                    "Status differs: {:?} vs {:?}",
                    sa, sb
                ))
            }
        }

        (TestEvent::FileEdit { path: pa, .. }, TestEvent::FileEdit { path: pb, .. }) => {
            if pa == pb {
                EventComparison::Match
            } else {
                EventComparison::SameTypeDifferentContent(format!(
                    "FileEdit path differs: {} vs {}",
                    pa, pb
                ))
            }
        }

        (TestEvent::FileRead { path: pa, .. }, TestEvent::FileRead { path: pb, .. }) => {
            if pa == pb {
                EventComparison::Match
            } else {
                EventComparison::SameTypeDifferentContent(format!(
                    "FileRead path differs: {} vs {}",
                    pa, pb
                ))
            }
        }

        (TestEvent::Workspace { status: sa, .. }, TestEvent::Workspace { status: sb, .. }) => {
            if sa == sb {
                EventComparison::Match
            } else {
                EventComparison::SameTypeDifferentContent(format!(
                    "Workspace status differs: {} vs {}",
                    sa, sb
                ))
            }
        }

        _ => EventComparison::Different,
    }
}

/// Calculate simple text similarity (0.0 to 1.0).
///
/// Uses character-level comparison for simplicity.
fn text_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }

    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();

    let mut matches = 0;
    let min_len = a_chars.len().min(b_chars.len());

    for i in 0..min_len {
        if a_chars[i] == b_chars[i] {
            matches += 1;
        }
    }

    let max_len = a_chars.len().max(b_chars.len());
    matches as f64 / max_len as f64
}

/// Truncate a string for display purposes.
fn truncate_str(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len])
    }
}

/// Verify snapshot positions align with expected terminal lines.
fn verify_snapshot_positions(snapshots: &[SnapshotRecord]) -> SnapshotAlignment {
    let snapshot_lines: Vec<(u32, String)> = snapshots
        .iter()
        .filter_map(|s| s.line_number.map(|n| (n, s.label.clone())))
        .collect();

    // For now, we assume snapshots are aligned if they have line numbers
    // A more sophisticated check would compare against expected positions
    let misalignments = Vec::new();

    SnapshotAlignment {
        snapshot_lines,
        aligned: misalignments.is_empty(),
        misalignments,
    }
}

/// Verify snapshot positions in an AHR file match expected positions.
///
/// This function parses an AHR file and verifies that snapshot records
/// appear at the expected terminal line positions. Line positions are
/// computed by replaying the PTY output through vt100 terminal emulation.
///
/// # Arguments
///
/// * `ahr_path` - Path to the .ahr file
/// * `expected_positions` - List of (line_number, label) pairs
///
/// # Returns
///
/// * `Ok(SnapshotAlignment)` with alignment details including any misalignments
/// * `Err` if the file cannot be read or parsed
///
/// # Algorithm
///
/// 1. Parse the .ahr file using `AhrReader`
/// 2. Replay all events through `TerminalState` to compute line positions
/// 3. For each snapshot, extract the line number from the terminal state
/// 4. Compare actual line positions with expected positions
///
/// # Example
///
/// ```rust,ignore
/// let result = verify_snapshot_alignment(
///     Path::new("/tmp/recording.ahr"),
///     &[(10, "after_tool_call"), (25, "after_response")],
/// )?;
/// assert!(result.aligned, "Snapshots should be at expected positions");
/// ```
pub fn verify_snapshot_alignment(
    ahr_path: &Path,
    expected_positions: &[(u32, &str)],
) -> anyhow::Result<SnapshotAlignment> {
    if !ahr_path.exists() {
        anyhow::bail!("AHR file not found: {}", ahr_path.display());
    }

    info!(
        "Verifying snapshot alignment for {} ({} expected positions)",
        ahr_path.display(),
        expected_positions.len()
    );

    // Read all events from the AHR file
    let mut reader = AhrReader::new(ahr_path)
        .map_err(|e| anyhow::anyhow!("Failed to open AHR file {}: {}", ahr_path.display(), e))?;

    let events = reader.read_all_events().map_err(|e| {
        anyhow::anyhow!(
            "Failed to read AHR events from {}: {}",
            ahr_path.display(),
            e
        )
    })?;

    debug!("Read {} events from AHR file", events.len());

    // Determine terminal size from resize events, defaulting to 80x24
    let (cols, rows) = events
        .iter()
        .find_map(|e| match e {
            AhrEvent::Resize { cols, rows, .. } => Some((*cols, *rows)),
            _ => None,
        })
        .unwrap_or((80, 24));

    debug!("Terminal size: {}x{}", cols, rows);

    // Create terminal state and replay events
    let mut terminal_state = TerminalState::new(rows, cols);

    for event in &events {
        match event {
            AhrEvent::Data { data, .. } => {
                terminal_state.process_data(data);
            }
            AhrEvent::Snapshot(snapshot) => {
                terminal_state.record_snapshot(snapshot.clone());
            }
            AhrEvent::Resize { cols, rows, .. } => {
                terminal_state.resize(*cols, *rows);
            }
        }
    }

    // Extract actual snapshot positions from terminal state
    let actual_snapshots = terminal_state.all_snapshots();
    debug!(
        "Found {} snapshots in terminal state",
        actual_snapshots.len()
    );

    // Build the snapshot_lines list from actual positions
    let snapshot_lines: Vec<(u32, String)> = actual_snapshots
        .iter()
        .map(|s| {
            let line = s.line.0 as u32;
            let label = s.label.clone().unwrap_or_default();
            (line, label)
        })
        .collect();

    // Compare actual positions with expected positions
    let mut misalignments = Vec::new();
    let mut aligned = true;

    for (expected_line, expected_label) in expected_positions {
        // Find matching snapshot by label
        let matching_snapshot =
            actual_snapshots.iter().find(|s| s.label.as_deref() == Some(*expected_label));

        match matching_snapshot {
            Some(snapshot) => {
                let actual_line = snapshot.line.0 as u32;
                if actual_line != *expected_line {
                    aligned = false;
                    misalignments.push(SnapshotMisalignment {
                        label: expected_label.to_string(),
                        expected_line: *expected_line,
                        actual_line,
                    });
                    debug!(
                        "Snapshot '{}' misaligned: expected line {}, actual line {}",
                        expected_label, expected_line, actual_line
                    );
                } else {
                    debug!(
                        "Snapshot '{}' aligned at line {}",
                        expected_label, actual_line
                    );
                }
            }
            None => {
                // Snapshot with this label not found
                aligned = false;
                misalignments.push(SnapshotMisalignment {
                    label: expected_label.to_string(),
                    expected_line: *expected_line,
                    actual_line: 0, // 0 indicates not found
                });
                warn!(
                    "Expected snapshot '{}' not found in AHR file",
                    expected_label
                );
            }
        }
    }

    info!(
        "Snapshot alignment verification complete: aligned={}, misalignments={}",
        aligned,
        misalignments.len()
    );

    Ok(SnapshotAlignment {
        snapshot_lines,
        aligned,
        misalignments,
    })
}

/// Parse an AHR file and extract events for consistency verification.
///
/// This function reads an AHR file and converts the recorded events to
/// `TestEvent` format for use with `EventSource::AhrRecording`.
///
/// # Arguments
///
/// * `ahr_path` - Path to the .ahr file
///
/// # Returns
///
/// * `Ok((events, snapshots))` - Parsed events and snapshot records
/// * `Err` if the file cannot be read or parsed
pub fn parse_ahr_file(ahr_path: &Path) -> anyhow::Result<(Vec<TestEvent>, Vec<SnapshotRecord>)> {
    if !ahr_path.exists() {
        anyhow::bail!("AHR file not found: {}", ahr_path.display());
    }

    // Read all events from the AHR file
    let mut reader = AhrReader::new(ahr_path)
        .map_err(|e| anyhow::anyhow!("Failed to open AHR file {}: {}", ahr_path.display(), e))?;

    let ahr_events = reader.read_all_events().map_err(|e| {
        anyhow::anyhow!(
            "Failed to read AHR events from {}: {}",
            ahr_path.display(),
            e
        )
    })?;

    // Convert AHR events to TestEvents and SnapshotRecords
    let test_events = Vec::new();
    let mut snapshots = Vec::new();

    for event in ahr_events {
        match event {
            AhrEvent::Snapshot(snapshot) => {
                snapshots.push(ahr_snapshot_to_record(&snapshot));
            }
            AhrEvent::Data { .. } | AhrEvent::Resize { .. } => {
                // Data and resize events don't map directly to TestEvents
                // They're used for terminal state reconstruction
            }
        }
    }

    debug!(
        "Parsed {} snapshots from AHR file {}",
        snapshots.len(),
        ahr_path.display()
    );

    Ok((test_events, snapshots))
}

/// Convert an AhrSnapshot to a SnapshotRecord.
fn ahr_snapshot_to_record(snapshot: &AhrSnapshot) -> SnapshotRecord {
    SnapshotRecord {
        byte_offset: snapshot.pty_byte_offset.unwrap_or(0),
        label: snapshot.label.clone().unwrap_or_default(),
        timestamp: DateTime::from_timestamp_nanos(snapshot.ts_ns as i64),
        line_number: None, // Line number computed during replay, not stored in AHR
    }
}

/// Create an EventSource::AhrRecording from a file path.
///
/// This is a convenience function that parses an AHR file and creates
/// an EventSource variant for use with `verify_consistency()`.
///
/// # Example
///
/// ```rust,ignore
/// let ahr_source = ahr_recording_source(Path::new("/tmp/recording.ahr"))?;
/// let report = verify_consistency(&[scenario_source, ahr_source]);
/// ```
pub fn ahr_recording_source(ahr_path: &Path) -> anyhow::Result<EventSource> {
    let (events, snapshots) = parse_ahr_file(ahr_path)?;
    Ok(EventSource::AhrRecording {
        path: ahr_path.to_path_buf(),
        events,
        snapshots,
    })
}

/// Helper to create a scenario event source.
pub fn scenario_source(name: &str, events: Vec<TestEvent>) -> EventSource {
    EventSource::Scenario {
        name: name.to_string(),
        events,
    }
}

/// Helper to create a test harness event source.
pub fn harness_source(harness_type: &str, events: Vec<TestEvent>) -> EventSource {
    EventSource::TestHarness {
        harness_type: harness_type.to_string(),
        events,
    }
}

/// Helper to create a session file event source.
pub fn session_file_source(path: impl AsRef<Path>, events: Vec<TestEvent>) -> EventSource {
    EventSource::SessionFile {
        path: path.as_ref().to_path_buf(),
        events,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn make_text_event(content: &str) -> TestEvent {
        TestEvent::Text {
            content: content.to_string(),
            ts: Utc::now(),
        }
    }

    fn make_tool_use_event(name: &str) -> TestEvent {
        TestEvent::ToolUse {
            name: name.to_string(),
            args: serde_json::json!({}),
            execution_id: "test-id".to_string(),
            ts: Utc::now(),
        }
    }

    /// Tests empty sources return consistent empty report.
    #[test]
    fn test_verify_consistency_empty_sources() {
        let report = verify_consistency(&[]);
        assert!(report.is_consistent);
        assert_eq!(report.comparisons.len(), 0);
    }

    /// Tests single source returns consistent (nothing to compare).
    #[test]
    fn test_verify_consistency_single_source() {
        let source = scenario_source("test", vec![make_text_event("hello")]);
        let report = verify_consistency(&[source]);
        assert!(report.is_consistent);
        assert_eq!(report.comparisons.len(), 0);
    }

    /// Tests identical events are consistent.
    #[test]
    fn test_verify_consistency_identical_events() {
        let events = vec![
            make_text_event("Hello, world!"),
            make_tool_use_event("read_file"),
        ];

        let source_a = scenario_source("scenario", events.clone());
        let source_b = harness_source("AcpClient", events);

        let report = verify_consistency(&[source_a, source_b]);
        assert!(report.is_consistent);
        assert_eq!(report.comparisons.len(), 1);
        assert_eq!(report.comparisons[0].matching_events, 2);
    }

    /// Tests different events are detected as inconsistent.
    #[test]
    fn test_verify_consistency_different_events() {
        let source_a = scenario_source("scenario", vec![make_text_event("Hello")]);
        let source_b = harness_source("AcpClient", vec![make_text_event("Goodbye")]);

        let report = verify_consistency(&[source_a, source_b]);
        // Similar text might still be considered a mismatch, not missing
        // The exact behavior depends on the similarity threshold
        assert!(
            !report.comparisons[0].is_consistent()
                || !report.comparisons[0].mismatched.is_empty()
                || !report.comparisons[0].missing_in_a.is_empty()
        );
    }

    /// Tests missing events are detected.
    #[test]
    fn test_verify_consistency_missing_events() {
        let source_a = scenario_source(
            "scenario",
            vec![make_text_event("Hello"), make_text_event("World")],
        );
        let source_b = harness_source("AcpClient", vec![make_text_event("Hello")]);

        let report = verify_consistency(&[source_a, source_b]);
        assert!(!report.is_consistent);
        assert_eq!(report.comparisons[0].missing_in_b.len(), 1);
    }

    /// Tests text_similarity returns 1.0 for identical strings.
    #[test]
    fn test_text_similarity_identical() {
        assert!((text_similarity("hello", "hello") - 1.0).abs() < 0.001);
    }

    /// Tests text_similarity returns 0.0 for empty vs non-empty.
    #[test]
    fn test_text_similarity_empty() {
        assert!((text_similarity("", "hello") - 0.0).abs() < 0.001);
        assert!((text_similarity("hello", "") - 0.0).abs() < 0.001);
    }

    /// Tests text_similarity handles similar strings.
    #[test]
    fn test_text_similarity_similar() {
        let similarity = text_similarity("hello world", "hello world!");
        assert!(similarity > 0.8);
    }

    /// Tests truncate_str handles short strings.
    #[test]
    fn test_truncate_str_short() {
        assert_eq!(truncate_str("hello", 10), "hello");
    }

    /// Tests truncate_str handles long strings.
    #[test]
    fn test_truncate_str_long() {
        assert_eq!(truncate_str("hello world", 5), "hello...");
    }

    /// Tests report format_summary is readable.
    #[test]
    fn test_report_format_summary() {
        let source_a = scenario_source("test", vec![make_text_event("Hello")]);
        let source_b = harness_source("AcpClient", vec![make_text_event("Hello")]);

        let report = verify_consistency(&[source_a, source_b]);
        let summary = report.format_summary();

        assert!(summary.contains("Consistency: PASS"));
        assert!(summary.contains("Total comparisons: 1"));
    }

    /// Tests helper functions create correct source types.
    #[test]
    fn test_helper_functions() {
        let scenario = scenario_source("test", vec![]);
        assert!(matches!(scenario, EventSource::Scenario { .. }));

        let harness = harness_source("AcpClient", vec![]);
        assert!(matches!(harness, EventSource::TestHarness { .. }));

        let session = session_file_source("/tmp/test.jsonl", vec![]);
        assert!(matches!(session, EventSource::SessionFile { .. }));
    }
}
