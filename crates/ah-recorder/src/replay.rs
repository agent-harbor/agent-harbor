// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file replay functionality
//
// Replays AHR recordings to reconstruct the final terminal state
// using vt100 terminal emulation.

use crate::reader::AhrReader;
use crate::terminal_state::{InMemoryLineIndex, LineIndex};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

/// Result of replaying an AHR file
#[derive(Debug)]
pub struct ReplayResult {
    /// All events in logical PTY replay order.
    ///
    /// Data records are split when a snapshot is anchored inside one so the
    /// snapshot is observed after exactly `pty_byte_offset` PTY bytes.
    pub events: Vec<crate::AhrEvent>,
    /// Initial terminal size from recording
    pub initial_cols: u16,
    pub initial_rows: u16,
    /// Total bytes processed
    pub total_bytes: u64,
}

/// An item in the interleaved output (either a terminal line or a snapshot)
#[derive(Debug, Clone)]
pub enum InterleavedItem {
    /// A terminal line
    Line(String),
    /// A snapshot event
    Snapshot(crate::Snapshot),
}

/// Result of creating interleaved branch points
#[derive(Debug)]
pub struct BranchPointsResult {
    /// Interleaved items: terminal lines with snapshots inserted at their associated lines
    pub items: Vec<InterleavedItem>,
    /// Total bytes processed
    pub total_bytes: u64,
}

/// Replay an AHR file to reconstruct the final terminal state
pub fn replay_ahr_file<P: AsRef<Path>>(path: P) -> std::io::Result<ReplayResult> {
    let mut reader = AhrReader::new(path)?;

    // Read every event before planning the logical timeline. A snapshot may be
    // appended at the physical tail while referring to any earlier PTY byte.
    let events = reader.read_all_events()?;

    replay_ahr_events(events)
}

/// Validate AHR events and arrange them in logical PTY replay order.
///
/// `Data` records define one contiguous byte stream. Point events that do not
/// carry an explicit PTY position (`Resize` and `AgentEvent`) remain at the
/// stream position implied by their source order. Snapshots instead use their
/// `pty_byte_offset`, allowing an asynchronously appended snapshot to be
/// replayed at its original terminal position. A data record is split when a
/// snapshot falls inside it; concatenating all returned data still yields the
/// exact source PTY stream.
pub fn replay_ahr_events(events: Vec<crate::AhrEvent>) -> io::Result<ReplayResult> {
    let source_event_count = events.len();
    let mut data_records = Vec::new();
    let mut point_events: BTreeMap<u64, Vec<crate::AhrEvent>> = BTreeMap::new();
    let mut furthest_snapshot_anchor = None;
    let mut total_bytes = 0u64;
    let mut initial_cols = 80u16;
    let mut initial_rows = 24u16;

    for (source_index, event) in events.into_iter().enumerate() {
        match event {
            crate::AhrEvent::Data {
                ts_ns,
                start_byte_off,
                data,
            } => {
                if start_byte_off != total_bytes {
                    let defect = if start_byte_off > total_bytes {
                        "gap"
                    } else {
                        "overlap"
                    };
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "non-contiguous PTY data at source event {source_index}: \
                             {defect}, expected offset {total_bytes}, got {start_byte_off}"
                        ),
                    ));
                }

                let data_len = u64::try_from(data.len()).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("PTY data length does not fit u64 at source event {source_index}"),
                    )
                })?;
                total_bytes = total_bytes.checked_add(data_len).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("PTY byte offset overflow at source event {source_index}"),
                    )
                })?;

                let event = crate::AhrEvent::Data {
                    ts_ns,
                    start_byte_off,
                    data,
                };
                if data_len == 0 {
                    // Empty data has no interval, so retain its source ordering
                    // alongside the other point events at this byte position.
                    point_events.entry(start_byte_off).or_default().push(event);
                } else {
                    data_records.push(event);
                }
            }
            crate::AhrEvent::Snapshot(snapshot) => {
                let anchor = snapshot.pty_byte_offset.ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("snapshot at source event {source_index} has no PTY byte anchor"),
                    )
                })?;
                if furthest_snapshot_anchor
                    .is_none_or(|(_, furthest_anchor)| anchor > furthest_anchor)
                {
                    furthest_snapshot_anchor = Some((source_index, anchor));
                }
                point_events
                    .entry(anchor)
                    .or_default()
                    .push(crate::AhrEvent::Snapshot(snapshot));
            }
            crate::AhrEvent::Resize { ts_ns, cols, rows } => {
                // Preserve the established metadata behavior: the last resize
                // supplies the dimensions used to initialize replay terminals.
                initial_cols = cols;
                initial_rows = rows;
                point_events.entry(total_bytes).or_default().push(crate::AhrEvent::Resize {
                    ts_ns,
                    cols,
                    rows,
                });
            }
            event @ crate::AhrEvent::AgentEvent { .. } => {
                point_events.entry(total_bytes).or_default().push(event);
            }
        }
    }

    if let Some((source_index, anchor)) =
        furthest_snapshot_anchor.filter(|(_, anchor)| *anchor > total_bytes)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "snapshot at source event {source_index} has PTY byte anchor {anchor} \
                 beyond stream length {total_bytes}"
            ),
        ));
    }

    let events = interleave_point_events(data_records, point_events, source_event_count);

    Ok(ReplayResult {
        events,
        initial_cols,
        initial_rows,
        total_bytes,
    })
}

/// Merge validated data intervals with byte-positioned point events.
fn interleave_point_events(
    data_records: Vec<crate::AhrEvent>,
    point_events: BTreeMap<u64, Vec<crate::AhrEvent>>,
    source_event_count: usize,
) -> Vec<crate::AhrEvent> {
    let mut events = Vec::with_capacity(source_event_count);
    let mut points = point_events.into_iter().peekable();

    for data_event in data_records {
        let crate::AhrEvent::Data {
            ts_ns,
            start_byte_off,
            data,
        } = data_event
        else {
            unreachable!("data_records contains only validated data events");
        };
        let end_byte_off = start_byte_off + data.len() as u64;

        // A point at the interval's start is observed before its first byte.
        if points.peek().map(|(offset, _)| *offset) == Some(start_byte_off) {
            let (_, at_start) = points.next().expect("peeked point group exists");
            events.extend(at_start);
        }

        let mut segment_start = 0usize;
        while let Some(anchor) = points.peek().map(|(offset, _)| *offset) {
            if anchor >= end_byte_off {
                break;
            }
            debug_assert!(anchor > start_byte_off);
            let segment_end = (anchor - start_byte_off) as usize;
            events.push(crate::AhrEvent::Data {
                ts_ns,
                start_byte_off: start_byte_off + segment_start as u64,
                data: data[segment_start..segment_end].to_vec(),
            });

            let (_, at_anchor) = points.next().expect("peeked point group exists");
            events.extend(at_anchor);
            segment_start = segment_end;
        }

        if segment_start == 0 {
            // Keep the allocation and record boundary unchanged when no point
            // falls inside this data record.
            events.push(crate::AhrEvent::Data {
                ts_ns,
                start_byte_off,
                data,
            });
        } else if segment_start < data.len() {
            events.push(crate::AhrEvent::Data {
                ts_ns,
                start_byte_off: start_byte_off + segment_start as u64,
                data: data[segment_start..].to_vec(),
            });
        }
    }

    // Includes end-of-stream snapshots and all point events in an empty stream.
    for (_, at_offset) in points {
        events.extend(at_offset);
    }

    events
}

/// Create branch points by interleaving snapshots with terminal lines
pub fn create_branch_points<P: AsRef<Path>>(
    ahr_path: P,
    _snapshots_path: Option<P>,
) -> std::io::Result<BranchPointsResult> {
    // TODO:
    // The call to the replay_ahr_file function below doesn't need to exist.
    // Every AHR file must start with a Resize event as its very first record.
    // We can add a helper function to obtain this first event from the file, so
    // we can obtain the size of the terminal and set up our replay terminal with
    // the same dimentions.
    // We can directly use an iterator that will read the AHR events from the file
    // in the loop below. This would work better for very large files, since we won't
    // need to read the entire file into memory.

    // Replay the AHR file through TerminalState to get accurate line-to-snapshot associations
    let replay_result = replay_ahr_file(&ahr_path)?;

    // Create a TerminalState with the same dimensions as the PTY that was recorded
    // During recording, snapshots are taken at cursor positions in the PTY output,
    // so we need to replay with the exact same PTY dimensions to get identical scrolling behavior
    let recording_terminal_cols = replay_result.initial_cols;
    let recording_terminal_rows = replay_result.initial_rows;
    let mut terminal_state = crate::TerminalState::new_with_scrollback(
        recording_terminal_rows,
        recording_terminal_cols, // Use the same height as recording to get identical scrolling
        1_000_000,               // Large scrollback to capture all content
    );

    for event in &replay_result.events {
        match event {
            crate::AhrEvent::Data { data, .. } => {
                terminal_state.process_data(data);
            }
            crate::AhrEvent::Snapshot(ahr_snapshot) => {
                terminal_state.record_snapshot(ahr_snapshot.clone());
            }
            crate::AhrEvent::Resize { cols, rows, .. } => {
                terminal_state.resize(*cols, *rows);
            }
            crate::AhrEvent::AgentEvent { .. } => {
                // Agent events are not relevant for terminal replay
            }
        }
    }

    // Interleave lines and snapshots using TerminalState-based positioning
    let result = interleave_with_terminal_state(&terminal_state, replay_result.total_bytes);

    Ok(result)
}

/// Interleave terminal lines and snapshots using TerminalState-based positioning
///
/// This uses position-based interleaving: snapshots at column 0 are placed before
/// the line, while snapshots at other columns are placed after the line.
/// This provides accurate positioning that reflects the actual cursor position
/// at snapshot time, not just the line.
pub fn interleave_with_terminal_state(
    terminal_state: &crate::TerminalState,
    total_bytes: u64,
) -> BranchPointsResult {
    let mut items = Vec::new();

    // Get the total number of lines including scrollback
    // Use total_output_lines_in_memory() which properly includes scrollback buffer
    let total_lines = terminal_state.total_output_lines_in_memory();

    // Iterate through all lines in the terminal (including scrollback)
    for line_idx in 0..total_lines {
        // Get snapshots for this line, grouped by column position
        let snapshots_at_start = terminal_state.get_snapshots_for_line(LineIndex(line_idx));

        // Add snapshots that are at column 0 (before the line)
        for snapshot in snapshots_at_start {
            items.push(InterleavedItem::Snapshot(snapshot.clone()));
        }

        // Add the line content
        let line_content = terminal_state.line_content(InMemoryLineIndex(line_idx));
        items.push(InterleavedItem::Line(line_content));
    }

    BranchPointsResult { items, total_bytes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AhrEvent, AhrSnapshot};
    use tempfile::NamedTempFile;

    fn data_event(start_byte_off: u64, data: &[u8]) -> AhrEvent {
        AhrEvent::Data {
            ts_ns: start_byte_off + 1,
            start_byte_off,
            data: data.to_vec(),
        }
    }

    fn snapshot_event(anchor: u64, label: &str) -> AhrEvent {
        AhrEvent::Snapshot(
            AhrSnapshot::new(anchor + 100)
                .with_pty_byte_offset(anchor)
                .with_label(label.to_string()),
        )
    }

    fn snapshot_labels(events: &[AhrEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                AhrEvent::Snapshot(snapshot) => snapshot.label.as_deref(),
                _ => None,
            })
            .collect()
    }

    fn concatenated_data(events: &[AhrEvent]) -> Vec<u8> {
        events
            .iter()
            .filter_map(|event| match event {
                AhrEvent::Data { data, .. } => Some(data.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    /// A snapshot appended after its containing data record is replayed at the
    /// exact interior byte boundary without changing the PTY byte stream.
    #[test]
    fn late_snapshot_splits_data_at_its_logical_anchor() {
        let source_data = b"first\r\nsecond\r\n";
        let anchor = b"first\r\n".len() as u64;
        let replay = replay_ahr_events(vec![
            AhrEvent::Resize {
                ts_ns: 1,
                cols: 80,
                rows: 24,
            },
            data_event(0, source_data),
            snapshot_event(anchor, "inside"),
        ])
        .expect("valid replay timeline");

        assert_eq!(replay.total_bytes, source_data.len() as u64);
        assert_eq!(concatenated_data(&replay.events), source_data);
        assert!(matches!(
            &replay.events[1],
            AhrEvent::Data { ts_ns: 1, start_byte_off: 0, data } if data == b"first\r\n"
        ));
        assert!(matches!(
            &replay.events[2],
            AhrEvent::Snapshot(snapshot) if snapshot.label.as_deref() == Some("inside")
        ));
        assert!(matches!(
            &replay.events[3],
            AhrEvent::Data { ts_ns: 1, start_byte_off, data }
                if *start_byte_off == anchor && data == b"second\r\n"
        ));
    }

    /// Stable point grouping preserves physical source order for snapshots that
    /// share an anchor, even when another record was written between them.
    #[test]
    fn same_anchor_snapshots_preserve_source_order() {
        let replay = replay_ahr_events(vec![
            data_event(0, b"ab"),
            snapshot_event(2, "first"),
            AhrEvent::AgentEvent {
                ts_ns: 3,
                event_idx: 1,
                event_kind_tag: 0,
                payload: Vec::new(),
            },
            snapshot_event(2, "second"),
            data_event(2, b"cd"),
        ])
        .expect("valid replay timeline");

        assert_eq!(snapshot_labels(&replay.events), ["first", "second"]);
        assert!(matches!(
            &replay.events[0],
            AhrEvent::Data { data, .. } if data == b"ab"
        ));
        assert!(matches!(&replay.events[1], AhrEvent::Snapshot(_)));
        assert!(matches!(&replay.events[2], AhrEvent::AgentEvent { .. }));
        assert!(matches!(&replay.events[3], AhrEvent::Snapshot(_)));
        assert!(matches!(
            &replay.events[4],
            AhrEvent::Data { data, .. } if data == b"cd"
        ));
    }

    /// Byte-zero snapshots precede the first data byte and EOS snapshots follow
    /// the last byte, independent of where their records were appended.
    #[test]
    fn snapshots_at_zero_and_end_of_stream_are_replayed_at_boundaries() {
        let replay = replay_ahr_events(vec![
            AhrEvent::Resize {
                ts_ns: 1,
                cols: 100,
                rows: 30,
            },
            data_event(0, b"xy"),
            snapshot_event(2, "eos"),
            snapshot_event(0, "zero"),
        ])
        .expect("valid boundary anchors");

        assert!(matches!(&replay.events[0], AhrEvent::Resize { .. }));
        assert!(matches!(
            &replay.events[1],
            AhrEvent::Snapshot(snapshot) if snapshot.label.as_deref() == Some("zero")
        ));
        assert!(matches!(
            &replay.events[2],
            AhrEvent::Data { start_byte_off: 0, data, .. } if data == b"xy"
        ));
        assert!(matches!(
            &replay.events[3],
            AhrEvent::Snapshot(snapshot) if snapshot.label.as_deref() == Some("eos")
        ));

        let empty = replay_ahr_events(vec![snapshot_event(0, "empty")])
            .expect("offset zero is valid for an empty PTY stream");
        assert_eq!(empty.total_bytes, 0);
        assert!(matches!(
            empty.events.as_slice(),
            [AhrEvent::Snapshot(snapshot)] if snapshot.label.as_deref() == Some("empty")
        ));
    }

    /// Gaps and overlaps both violate the single contiguous PTY coordinate
    /// space required for unambiguous snapshot placement.
    #[test]
    fn replay_rejects_non_contiguous_data_offsets() {
        for (expected_defect, events) in [
            ("gap", vec![data_event(0, b"ab"), data_event(3, b"c")]),
            ("overlap", vec![data_event(0, b"ab"), data_event(1, b"c")]),
        ] {
            let error = replay_ahr_events(events).expect_err("malformed offsets must fail");
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(
                error.to_string().contains(expected_defect),
                "expected {expected_defect} diagnostic, got {error}"
            );
        }
    }

    /// A snapshot cannot name a byte position that does not exist in the PTY
    /// stream, including when the stream is empty.
    #[test]
    fn replay_rejects_snapshot_anchor_beyond_stream() {
        for (events, stream_length) in [
            (vec![data_event(0, b"abc"), snapshot_event(4, "beyond")], 3),
            (vec![snapshot_event(1, "beyond-empty")], 0),
        ] {
            let error = replay_ahr_events(events).expect_err("out-of-range anchor must fail");

            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert!(
                error.to_string().contains(&format!("beyond stream length {stream_length}")),
                "unexpected range diagnostic: {error}"
            );
        }
    }

    /// Every on-disk snapshot has an anchor; reject an unanchored in-memory
    /// event rather than silently assigning it a misleading terminal position.
    #[test]
    fn replay_rejects_snapshot_without_anchor() {
        let error = replay_ahr_events(vec![
            data_event(0, b"abc"),
            AhrEvent::Snapshot(AhrSnapshot::new(2).with_label("missing".to_string())),
        ])
        .expect_err("missing anchor must fail");

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("has no PTY byte anchor"));
    }

    /// Verifies replay_ahr_file handles empty files without errors.
    #[test]
    fn test_replay_empty_file() {
        let temp_file = NamedTempFile::new().unwrap();
        let result = replay_ahr_file(temp_file.path());

        // Empty file should not error but have empty results
        assert!(result.is_ok());
        let replay = result.unwrap();
        assert_eq!(replay.events.len(), 0);
        assert_eq!(replay.total_bytes, 0);
    }

    /// Verifies replay_ahr_file returns error for non-existent files.
    #[test]
    fn test_replay_invalid_file() {
        // Try to replay a non-existent file
        let result = replay_ahr_file("/non/existent/file.ahr");
        assert!(result.is_err());
    }
}
