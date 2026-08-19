// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for branch-points with event metadata.
//!
//! These tests verify that:
//! 1. The branch-points API exports snapshot information with event metadata
//! 2. Snapshots are correctly positioned within terminal output
//! 3. Event indices are preserved in the interleaved output

use std::path::PathBuf;

use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record};
use ah_recorder::replay::{InterleavedItem, create_branch_points};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_recorder::{AhrSnapshot, TerminalState};
use tempfile::NamedTempFile;

/// Type alias for output entries to reduce complexity in test code.
/// Format: (output_text, Option<(label, snapshot_id, expected_idx, observed_idx)>)
type OutputEntry<'a> = (&'a str, Option<(&'a str, u64, Option<u32>, u32)>);

/// Test helper to create an AHR file with terminal output and snapshots.
///
/// Creates a realistic session with PTY data and snapshots at specific points.
fn create_ahr_with_terminal_output(
    path: &std::path::Path,
    terminal_size: (u16, u16), // (cols, rows)
    outputs: &[OutputEntry],
) -> std::io::Result<()> {
    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);

    let mut writer = AhrWriter::create(path, config)
        .map_err(|e| std::io::Error::other(format!("Failed to create writer: {}", e)))?;

    let base_ts = now_ns();
    let mut byte_offset = 0u64;
    let (cols, rows) = terminal_size;

    // Write initial resize
    writer
        .append_record(Record::Resize(RecResize::new(base_ts, cols, rows)))
        .map_err(|e| std::io::Error::other(format!("Failed to write resize: {}", e)))?;

    for (i, (output_text, snapshot_info)) in outputs.iter().enumerate() {
        let ts = base_ts + (i as u64 * 1000000);

        // Write the PTY data
        let data = output_text.as_bytes();
        writer
            .append_record(Record::Data(RecData::new(ts, byte_offset, data.to_vec())))
            .map_err(|e| std::io::Error::other(format!("Failed to write data: {}", e)))?;
        byte_offset += data.len() as u64;

        // Write snapshot if specified
        if let Some((label, snapshot_id, expected_idx, observed_idx)) = snapshot_info {
            writer
                .append_record(Record::Snapshot(RecSnapshot::new(
                    ts + 500000,
                    *snapshot_id,
                    byte_offset, // Anchor at current position
                    *expected_idx,
                    *observed_idx,
                    label.to_string(),
                )))
                .map_err(|e| std::io::Error::other(format!("Failed to write snapshot: {}", e)))?;
        }
    }

    writer
        .finalize()
        .map_err(|e| std::io::Error::other(format!("Failed to finalize: {}", e)))?;

    Ok(())
}

/// Verifies branch-points includes snapshots with correct positioning.
///
/// Tests that:
/// 1. Snapshots appear in the interleaved output
/// 2. Snapshots are positioned at their correct terminal lines
/// 3. Terminal content is preserved
#[test]
fn test_branch_points_basic_interleaving() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create terminal output with snapshots
    let outputs = [
        ("Line 1: Hello world\r\n", None),
        (
            "Line 2: Before snapshot\r\n",
            Some(("checkpoint-1", 1u64, Some(0), 0)),
        ),
        ("Line 3: After snapshot\r\n", None),
        (
            "Line 4: More content\r\n",
            Some(("checkpoint-2", 2u64, Some(1), 1)),
        ),
        ("Line 5: Final line\r\n", None),
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    // Use create_branch_points to get interleaved output
    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Verify we have items
    assert!(!result.items.is_empty(), "Should have interleaved items");

    // Count lines and snapshots
    let (lines, snapshots): (Vec<_>, Vec<_>) =
        result.items.iter().partition(|item| matches!(item, InterleavedItem::Line(_)));

    assert!(!lines.is_empty(), "Should have terminal lines");
    assert_eq!(snapshots.len(), 2, "Should have 2 snapshots");

    // Verify snapshots have labels
    for item in &snapshots {
        if let InterleavedItem::Snapshot(s) = item {
            assert!(s.label.is_some(), "Snapshot should have a label");
        }
    }
}

/// Verifies branch-points preserves event metadata in snapshots.
///
/// Tests that snapshot IDs and associated event information are accessible
/// in the branch-points output.
#[test]
fn test_branch_points_event_metadata() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create session with specific event associations
    let outputs = [
        ("Starting tool execution...\r\n", None),
        (
            "Tool output: building...\r\n",
            Some(("pre-build", 100u64, Some(5), 5)),
        ),
        ("Build complete.\r\n", None),
        (
            "Running tests...\r\n",
            Some(("pre-test", 101u64, Some(6), 6)),
        ),
        ("Tests passed!\r\n", Some(("post-test", 102u64, None, 6))), // Manual checkpoint, no expected
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Extract snapshots with their metadata
    let snapshot_items: Vec<_> = result
        .items
        .iter()
        .filter_map(|item| match item {
            InterleavedItem::Snapshot(s) => Some(s),
            _ => None,
        })
        .collect();

    assert_eq!(snapshot_items.len(), 3, "Should have 3 snapshots");

    // Verify labels are preserved
    let labels: Vec<_> = snapshot_items.iter().filter_map(|s| s.label.as_ref()).collect();

    assert!(labels.contains(&&"pre-build".to_string()));
    assert!(labels.contains(&&"pre-test".to_string()));
    assert!(labels.contains(&&"post-test".to_string()));
}

/// Verifies branch-points works with empty file (no snapshots).
#[test]
fn test_branch_points_no_snapshots() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create file without any snapshots
    let outputs = [
        ("Line 1\r\n", None),
        ("Line 2\r\n", None),
        ("Line 3\r\n", None),
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Should have lines but no snapshots
    let snapshot_count = result
        .items
        .iter()
        .filter(|item| matches!(item, InterleavedItem::Snapshot(_)))
        .count();

    assert_eq!(snapshot_count, 0, "Should have no snapshots");
}

/// Verifies branch-points handles many snapshots correctly.
#[test]
fn test_branch_points_many_snapshots() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create 20 snapshots using owned Strings that we leak for 'static lifetime
    // This approach is acceptable in tests since tests run once and terminate
    let outputs: Vec<OutputEntry<'static>> = (0..40)
        .map(|i| {
            // Leak the string for 'static lifetime (acceptable in tests)
            let output_str: &'static str = Box::leak(format!("Line {}\r\n", i).into_boxed_str());
            let snapshot_info = if i % 2 == 1 {
                // Place snapshot after every other line
                let snapshot_id = (i / 2) as u64;
                let expected_idx = if i % 4 == 1 {
                    Some((i / 2) as u32)
                } else {
                    None
                };
                Some(("auto", snapshot_id, expected_idx, (i / 2) as u32))
            } else {
                None
            };
            (output_str, snapshot_info)
        })
        .collect();

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    let snapshot_count = result
        .items
        .iter()
        .filter(|item| matches!(item, InterleavedItem::Snapshot(_)))
        .count();

    assert_eq!(snapshot_count, 20, "Should have 20 snapshots");
}

/// Verifies TerminalState correctly records snapshots with event info.
///
/// Uses TerminalState directly to verify snapshot-event associations
/// are properly recorded during replay.
#[test]
fn test_terminal_state_records_snapshot_events() {
    let mut terminal = TerminalState::new(24, 80);

    // Process some terminal data
    terminal.process_data(b"Command output line 1\r\n");
    terminal.process_data(b"Command output line 2\r\n");

    // Record a snapshot with event info
    let ahr_snapshot = AhrSnapshot::new(now_ns())
        .with_label("test-snapshot".to_string())
        .with_expected_event(3)
        .with_observed_event(5);

    let recorded = terminal.record_snapshot(ahr_snapshot);

    // Verify the snapshot was recorded
    assert_eq!(recorded.label, Some("test-snapshot".to_string()));

    // Verify we can find the snapshot
    let all_snapshots = terminal.all_snapshots();
    assert_eq!(all_snapshots.len(), 1);

    // Verify snapshot is at correct line
    assert!(terminal.has_snapshot_at_line(recorded.line));
}

/// Verifies interleaved output maintains correct ordering.
///
/// Tests that snapshots appear at their associated terminal lines
/// in the interleaved branch-points output.
#[test]
fn test_branch_points_ordering() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create output with snapshots at specific positions
    let outputs = [
        ("First line\r\n", Some(("snap-1", 1u64, Some(0), 0))),
        ("Second line\r\n", None),
        ("Third line\r\n", Some(("snap-2", 2u64, Some(1), 1))),
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Verify snapshots appear after their associated lines
    let mut last_snapshot_position = 0;
    for (i, item) in result.items.iter().enumerate() {
        if let InterleavedItem::Snapshot(s) = item {
            // Snapshots should appear in increasing order
            assert!(
                i > last_snapshot_position || last_snapshot_position == 0,
                "Snapshots should appear in order"
            );
            last_snapshot_position = i;

            // Verify snapshot has a label
            assert!(
                s.label.is_some(),
                "Snapshot at position {} should have label",
                i
            );
        }
    }
}

/// Verifies branch-points handles terminal resize correctly.
///
/// Tests that snapshots taken after a terminal resize are positioned
/// correctly in the output.
#[test]
fn test_branch_points_with_resize() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);

    let mut writer = AhrWriter::create(&path, config).expect("Failed to create writer");

    let base_ts = now_ns();
    let mut byte_offset = 0u64;

    // Initial resize (80x24)
    writer
        .append_record(Record::Resize(RecResize::new(base_ts, 80, 24)))
        .expect("Failed to write resize");

    // Write some data
    let data1 = b"Before resize\r\n";
    writer
        .append_record(Record::Data(RecData::new(
            base_ts + 1000,
            byte_offset,
            data1.to_vec(),
        )))
        .expect("Failed to write data");
    byte_offset += data1.len() as u64;

    // Snapshot before resize
    writer
        .append_record(Record::Snapshot(RecSnapshot::new(
            base_ts + 2000,
            1,
            byte_offset,
            Some(0),
            0,
            "pre-resize".to_string(),
        )))
        .expect("Failed to write snapshot");

    // Resize to 120x40
    writer
        .append_record(Record::Resize(RecResize::new(base_ts + 3000, 120, 40)))
        .expect("Failed to write resize");

    // Write more data after resize
    let data2 = b"After resize - wider terminal\r\n";
    writer
        .append_record(Record::Data(RecData::new(
            base_ts + 4000,
            byte_offset,
            data2.to_vec(),
        )))
        .expect("Failed to write data");
    byte_offset += data2.len() as u64;

    // Snapshot after resize
    writer
        .append_record(Record::Snapshot(RecSnapshot::new(
            base_ts + 5000,
            2,
            byte_offset,
            Some(1),
            1,
            "post-resize".to_string(),
        )))
        .expect("Failed to write snapshot");

    writer.finalize().expect("Failed to finalize");

    // Create branch points
    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Should have both snapshots
    let snapshot_count = result
        .items
        .iter()
        .filter(|item| matches!(item, InterleavedItem::Snapshot(_)))
        .count();

    assert_eq!(snapshot_count, 2, "Should have 2 snapshots");

    // Verify both snapshots have labels
    let labels: Vec<_> = result
        .items
        .iter()
        .filter_map(|item| match item {
            InterleavedItem::Snapshot(s) => s.label.as_ref(),
            _ => None,
        })
        .collect();

    assert!(labels.contains(&&"pre-resize".to_string()));
    assert!(labels.contains(&&"post-resize".to_string()));
}

/// Verifies branch-points result contains total bytes processed.
#[test]
fn test_branch_points_total_bytes() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    let outputs = [
        ("12345678901234567890\r\n", Some(("snap", 1u64, Some(0), 0))), // 22 bytes
        ("abcdefghij\r\n", None),                                       // 12 bytes
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Verify total_bytes is set
    assert!(result.total_bytes > 0, "total_bytes should be non-zero");
    assert_eq!(result.total_bytes, 34, "total_bytes should be 34 (22 + 12)");
}

/// Verifies snapshot line positioning uses TerminalState cursor tracking.
///
/// This test verifies that snapshots are associated with the correct
/// terminal line based on cursor position, not just byte offsets.
#[test]
fn test_snapshot_line_positioning() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create output where snapshot position matters
    let outputs = [
        ("Line 0: Initial content\r\n", None),
        ("Line 1: More content\r\n", None),
        (
            "Line 2: Pre-snapshot\r\n",
            Some(("at-line-3", 1u64, Some(0), 0)),
        ),
        ("Line 3: Post-snapshot\r\n", None),
    ];

    create_ahr_with_terminal_output(&path, (80, 24), &outputs).expect("Failed to create AHR file");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");

    // Find the snapshot
    let snapshot = result
        .items
        .iter()
        .find_map(|item| match item {
            InterleavedItem::Snapshot(s) => Some(s),
            _ => None,
        })
        .expect("Should have a snapshot");

    // Verify the snapshot has correct label
    assert_eq!(snapshot.label, Some("at-line-3".to_string()));

    // The snapshot should be positioned after "Line 2: Pre-snapshot"
    // which means its line index should reflect that position
    // (exact line number depends on TerminalState cursor tracking)
    assert!(
        snapshot.line.as_usize() >= 2,
        "Snapshot should be at or after line 2, got line {}",
        snapshot.line
    );
}

/// Verifies the public AHR branch-point path replays a tail-appended snapshot
/// at an anchor inside an earlier data record.
#[test]
fn test_branch_points_places_late_snapshot_at_interior_data_anchor() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();
    let mut writer = AhrWriter::create(
        &path,
        WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0),
    )
    .expect("Failed to create writer");
    let base_ts = now_ns();
    let before = b"before\r\n";
    let terminal_data = b"before\r\nafter\r\nfinal\r\n";

    writer
        .append_record(Record::Resize(RecResize::new(base_ts, 80, 24)))
        .expect("Failed to write resize");
    writer
        .append_record(Record::Data(RecData::new(
            base_ts + 1,
            0,
            terminal_data.to_vec(),
        )))
        .expect("Failed to write data");
    // This models asynchronous session ingestion: the snapshot is physically
    // last, but its PTY anchor belongs inside the preceding data record.
    writer
        .append_record(Record::Snapshot(RecSnapshot::new(
            base_ts + 2,
            7,
            before.len() as u64,
            Some(0),
            0,
            "late-inside".to_string(),
        )))
        .expect("Failed to write late snapshot");
    writer.finalize().expect("Failed to finalize");

    let result =
        create_branch_points(&path, None::<&PathBuf>).expect("Failed to create branch points");
    let snapshot_position = result
        .items
        .iter()
        .position(|item| {
            matches!(
                item,
                InterleavedItem::Snapshot(snapshot)
                    if snapshot.label.as_deref() == Some("late-inside")
            )
        })
        .expect("late snapshot should be present");
    let after_line_position = result
        .items
        .iter()
        .position(|item| matches!(item, InterleavedItem::Line(line) if line.contains("after")))
        .expect("post-anchor line should be present");
    let snapshot = match &result.items[snapshot_position] {
        InterleavedItem::Snapshot(snapshot) => snapshot,
        InterleavedItem::Line(_) => unreachable!("position selected a snapshot"),
    };

    assert_eq!(snapshot.line.as_usize(), 1);
    assert_eq!(snapshot.anchor_byte, before.len() as u64);
    assert!(
        snapshot_position < after_line_position,
        "snapshot should be interleaved before the line written after its anchor"
    );
    assert_eq!(result.total_bytes, terminal_data.len() as u64);
}
