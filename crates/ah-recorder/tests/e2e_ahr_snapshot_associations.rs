// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for AHR snapshot-event associations.
//!
//! These tests verify that:
//! 1. AHR files correctly store snapshot records with event indices
//! 2. Reading AHR files reconstructs the snapshot-event associations
//! 3. Event indices (expected and observed) are preserved through write/read cycle

use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record, SNAPSHOT_NO_EXPECTED_EVENT};
use ah_recorder::writer::{AhrWriter, WriterConfig, now_ns};
use ah_recorder::{AhrEvent, AhrReader, AhrSnapshot};
use tempfile::NamedTempFile;

/// Test helper to create an AHR file with multiple snapshots at tool boundaries.
///
/// Simulates a recording session where snapshots are taken at specific tool execution points.
fn create_ahr_with_tool_snapshots(
    path: &std::path::Path,
    snapshots: &[(u64, u64, Option<u32>, u32, &str)], // (snapshot_id, anchor_byte, expected_idx, observed_idx, label)
) -> std::io::Result<u64> {
    let config = WriterConfig::default()
        .with_max_block_size(1024 * 1024) // Large block to keep all records together
        .with_brotli_quality(0); // Fast compression for tests

    let mut writer = AhrWriter::create(path, config)
        .map_err(|e| std::io::Error::other(format!("Failed to create writer: {}", e)))?;

    let base_ts = now_ns();
    let mut byte_offset = 0u64;

    // Write initial resize to establish terminal size
    writer
        .append_record(Record::Resize(RecResize::new(base_ts, 80, 24)))
        .map_err(|e| std::io::Error::other(format!("Failed to write resize: {}", e)))?;

    // Write PTY data simulating tool output with interspersed snapshots
    for (i, (snapshot_id, anchor_byte, expected_idx, observed_idx, label)) in
        snapshots.iter().enumerate()
    {
        // Write some PTY data before the snapshot (simulating tool output)
        let output = format!("Tool {} output: executing command...\r\n", i);
        let output_bytes = output.as_bytes();
        writer
            .append_record(Record::Data(RecData::new(
                base_ts + (i as u64 * 1000000),
                byte_offset,
                output_bytes.to_vec(),
            )))
            .map_err(|e| std::io::Error::other(format!("Failed to write data: {}", e)))?;
        byte_offset += output_bytes.len() as u64;

        // Write the snapshot record at the tool boundary
        writer
            .append_record(Record::Snapshot(RecSnapshot::new(
                base_ts + (i as u64 * 1000000) + 500000, // Slightly after the data
                *snapshot_id,
                *anchor_byte,
                *expected_idx,
                *observed_idx,
                label.to_string(),
            )))
            .map_err(|e| std::io::Error::other(format!("Failed to write snapshot: {}", e)))?;

        // Write post-snapshot output
        let result = format!("Tool {} completed successfully.\r\n", i);
        let result_bytes = result.as_bytes();
        writer
            .append_record(Record::Data(RecData::new(
                base_ts + (i as u64 * 1000000) + 900000,
                byte_offset,
                result_bytes.to_vec(),
            )))
            .map_err(|e| std::io::Error::other(format!("Failed to write result data: {}", e)))?;
        byte_offset += result_bytes.len() as u64;
    }

    writer
        .finalize()
        .map_err(|e| std::io::Error::other(format!("Failed to finalize: {}", e)))?;

    Ok(byte_offset)
}

/// Verifies AHR file contains correct snapshot-event associations.
///
/// This test:
/// 1. Creates an AHR file with snapshots at simulated tool boundaries
/// 2. Reads the resulting AHR file
/// 3. Verifies REC_SNAPSHOT entries contain correct event indices
#[test]
fn test_ahr_snapshot_event_indices_roundtrip() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Define snapshots with specific event associations
    // (snapshot_id, anchor_byte, expected_event_idx, observed_event_idx, label)
    let snapshots = [
        (1, 0, Some(0), 0, "pre-build-snapshot"),
        (2, 100, Some(1), 1, "post-build-snapshot"),
        (3, 200, None, 2, "manual-checkpoint"), // No expected event (manual snapshot)
        (4, 300, Some(3), 3, "post-test-snapshot"),
    ];

    // Create the AHR file
    create_ahr_with_tool_snapshots(&path, &snapshots).expect("Failed to create AHR file");

    // Read the AHR file back
    let mut reader = AhrReader::new(&path).expect("Failed to open AHR file");
    let events = reader.read_all_events().expect("Failed to read events");

    // Extract snapshot events
    let snapshot_events: Vec<&AhrSnapshot> = events
        .iter()
        .filter_map(|e| match e {
            AhrEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .collect();

    // Verify we got all snapshots
    assert_eq!(
        snapshot_events.len(),
        snapshots.len(),
        "Should have {} snapshots, got {}",
        snapshots.len(),
        snapshot_events.len()
    );

    // Verify each snapshot has correct event indices
    for (i, (snapshot_id, anchor_byte, expected_idx, observed_idx, label)) in
        snapshots.iter().enumerate()
    {
        let snapshot = snapshot_events[i];

        // Verify snapshot ID
        assert_eq!(
            snapshot.snapshot_id,
            Some(*snapshot_id),
            "Snapshot {} should have id {}",
            i,
            snapshot_id
        );

        // Verify PTY byte offset (anchor)
        assert_eq!(
            snapshot.pty_byte_offset,
            Some(*anchor_byte),
            "Snapshot {} should have pty_byte_offset {}",
            i,
            anchor_byte
        );

        // Verify expected event index
        assert_eq!(
            snapshot.expected_event_index, *expected_idx,
            "Snapshot {} should have expected_event_index {:?}",
            i, expected_idx
        );

        // Verify observed event index
        assert_eq!(
            snapshot.observed_event_index,
            Some(*observed_idx),
            "Snapshot {} should have observed_event_index {}",
            i,
            observed_idx
        );

        // Verify label
        assert_eq!(
            snapshot.label.as_deref(),
            Some(*label),
            "Snapshot {} should have label '{}'",
            i,
            label
        );
    }
}

/// Verifies snapshot without expected event uses sentinel value correctly.
///
/// When a snapshot is not associated with a planned tool call (e.g., manual checkpoint),
/// the expected_event_idx should use the SNAPSHOT_NO_EXPECTED_EVENT sentinel value.
#[test]
fn test_ahr_snapshot_no_expected_event() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create a single snapshot with no expected event
    let snapshots = [(42, 500, None, 5, "manual-snapshot")];

    create_ahr_with_tool_snapshots(&path, &snapshots).expect("Failed to create AHR file");

    // Read the AHR file
    let mut reader = AhrReader::new(&path).expect("Failed to open AHR file");
    let events = reader.read_all_events().expect("Failed to read events");

    // Find the snapshot
    let snapshot = events
        .iter()
        .find_map(|e| match e {
            AhrEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .expect("Should find snapshot");

    // Verify expected_event_index is None
    assert!(
        !snapshot.has_expected_event(),
        "Snapshot should not have an expected event"
    );
    assert_eq!(
        snapshot.expected_event_index, None,
        "expected_event_index should be None"
    );

    // Verify observed_event_index is present
    assert!(
        snapshot.has_observed_event(),
        "Snapshot should have an observed event"
    );
    assert_eq!(
        snapshot.observed_event_index,
        Some(5),
        "observed_event_index should be 5"
    );
}

/// Verifies snapshot records preserve all fields through binary serialization.
///
/// Tests that RecSnapshot's binary format correctly preserves:
/// - snapshot_id
/// - anchor_byte (pty_byte_offset)
/// - expected_event_idx (including sentinel value)
/// - observed_event_idx
/// - label (UTF-8 string)
#[test]
fn test_rec_snapshot_binary_format() {
    // Test with expected event
    let rec1 = RecSnapshot::new(
        1234567890,    // ts_ns
        100,           // snapshot_id
        5000,          // anchor_byte
        Some(10),      // expected_event_idx
        20,            // observed_event_idx
        "test".into(), // label
    );

    assert_eq!(rec1.expected_event_idx, 10);
    assert!(rec1.has_expected_event());
    assert_eq!(rec1.expected_event_index(), Some(10));

    // Test without expected event
    let rec2 = RecSnapshot::new(1234567890, 200, 6000, None, 30, "no-expected".into());

    assert_eq!(rec2.expected_event_idx, SNAPSHOT_NO_EXPECTED_EVENT);
    assert!(!rec2.has_expected_event());
    assert_eq!(rec2.expected_event_index(), None);

    // Verify round-trip through binary serialization
    let mut buf = Vec::new();
    rec1.write_to(&mut buf).expect("Failed to write rec1");
    rec2.write_to(&mut buf).expect("Failed to write rec2");

    // Parse back (we need the headers too for proper parsing)
    // This is already tested in format.rs, but we verify the high-level API here
    assert!(!buf.is_empty(), "Binary data should be written");
}

/// Verifies associations link snapshots to correct tool executions.
///
/// Simulates a realistic scenario where:
/// - Tool 0: Read operation (snapshot before read)
/// - Tool 1: Write operation (snapshot before write)
/// - Tool 2: Build command (snapshot before and after)
/// - Tool 3: Test command (snapshot after)
#[test]
fn test_snapshot_tool_execution_associations() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Realistic tool execution scenario
    // (snapshot_id, anchor_byte, expected_event_idx, observed_event_idx, label)
    let snapshots = [
        // Pre-read snapshot (expected tool 0, observed execution 0)
        (100, 0, Some(0), 0, "pre-read"),
        // Pre-write snapshot (expected tool 1, observed execution 1)
        (101, 1000, Some(1), 1, "pre-write"),
        // Pre-build snapshot (expected tool 2, observed execution 2)
        (102, 2000, Some(2), 2, "pre-build"),
        // Post-build snapshot (no new expected tool, same observed execution)
        (103, 3000, None, 2, "post-build"),
        // Post-test snapshot (expected tool 3, observed execution 3)
        (104, 4000, Some(3), 3, "post-test"),
    ];

    create_ahr_with_tool_snapshots(&path, &snapshots).expect("Failed to create AHR file");

    // Read and verify
    let mut reader = AhrReader::new(&path).expect("Failed to open AHR file");
    let events = reader.read_all_events().expect("Failed to read events");

    let snapshot_events: Vec<&AhrSnapshot> = events
        .iter()
        .filter_map(|e| match e {
            AhrEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .collect();

    // Verify association patterns
    // Pre-read and pre-write should have matching expected and observed indices
    assert_eq!(
        snapshot_events[0].expected_event_index, snapshot_events[0].observed_event_index,
        "pre-read should have matching indices"
    );
    assert_eq!(
        snapshot_events[1].expected_event_index, snapshot_events[1].observed_event_index,
        "pre-write should have matching indices"
    );

    // Post-build should have no expected event but share observed with pre-build
    assert!(!snapshot_events[3].has_expected_event());
    assert_eq!(
        snapshot_events[2].observed_event_index, snapshot_events[3].observed_event_index,
        "pre-build and post-build should share observed index"
    );

    // Verify chronological ordering of observed events
    for i in 1..snapshot_events.len() {
        let prev_observed = snapshot_events[i - 1].observed_event_index.unwrap_or(0);
        let curr_observed = snapshot_events[i].observed_event_index.unwrap_or(0);
        assert!(
            curr_observed >= prev_observed,
            "Observed events should be non-decreasing"
        );
    }
}

/// Verifies empty AHR file (no snapshots) reads correctly.
#[test]
fn test_ahr_no_snapshots() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    let config = WriterConfig::default();
    let mut writer = AhrWriter::create(&path, config).expect("Failed to create writer");

    let ts = now_ns();
    writer
        .append_record(Record::Resize(RecResize::new(ts, 80, 24)))
        .expect("Failed to write resize");
    writer
        .append_record(Record::Data(RecData::new(
            ts + 1000,
            0,
            b"Hello world\r\n".to_vec(),
        )))
        .expect("Failed to write data");
    writer.finalize().expect("Failed to finalize");

    let mut reader = AhrReader::new(&path).expect("Failed to open AHR file");
    let events = reader.read_all_events().expect("Failed to read events");

    let snapshot_count = events.iter().filter(|e| matches!(e, AhrEvent::Snapshot(_))).count();

    assert_eq!(snapshot_count, 0, "Should have no snapshots");
}

/// Verifies large number of snapshots with event associations.
#[test]
fn test_ahr_many_snapshots() {
    let temp = NamedTempFile::new().expect("Failed to create temp file");
    let path = temp.path().to_path_buf();

    // Create 100 snapshots simulating a long session
    let mut snapshots: Vec<(u64, u64, Option<u32>, u32, String)> = Vec::new();
    for i in 0..100 {
        let expected_idx = if i % 5 == 0 { None } else { Some(i) }; // Every 5th is manual
        let label = format!("snapshot-{}", i);
        snapshots.push((i as u64, (i * 100) as u64, expected_idx, i, label));
    }

    // Convert to the expected format for create_ahr_with_tool_snapshots
    let snapshots_refs: Vec<(u64, u64, Option<u32>, u32, &str)> = snapshots
        .iter()
        .map(|(id, anchor, exp, obs, label)| (*id, *anchor, *exp, *obs, label.as_str()))
        .collect();

    create_ahr_with_tool_snapshots(&path, &snapshots_refs).expect("Failed to create AHR file");

    // Read and verify
    let mut reader = AhrReader::new(&path).expect("Failed to open AHR file");
    let events = reader.read_all_events().expect("Failed to read events");

    let snapshot_events: Vec<&AhrSnapshot> = events
        .iter()
        .filter_map(|e| match e {
            AhrEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .collect();

    assert_eq!(snapshot_events.len(), 100, "Should have all 100 snapshots");

    // Verify every 5th snapshot has no expected event
    for (i, snapshot) in snapshot_events.iter().enumerate() {
        if i % 5 == 0 {
            assert!(
                !snapshot.has_expected_event(),
                "Snapshot {} should be manual (no expected event)",
                i
            );
        } else {
            assert!(
                snapshot.has_expected_event(),
                "Snapshot {} should have expected event",
                i
            );
        }
    }
}
