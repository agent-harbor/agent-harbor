// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// AHR file replay functionality
//
// Replays AHR recordings to reconstruct the final terminal state
// using vt100 terminal emulation.

use crate::reader::AhrReader;
use crate::terminal_state::LineIndex;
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
                // Events a reader parsed were checked as it parsed them; events
                // built in memory were not, and replay sizes its terminals
                // from these (specs/ah-agent-record.md §5.1.4).
                crate::format::check_terminal_size(cols, rows)?;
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

    Ok(branch_points_from_replay(
        &replay_result,
        BRANCH_POINTS_SCROLLBACK,
    ))
}

/// The widest the terminal of `replay` gets: its first width or any width a
/// resize gives it. A replay sizes its scrollback for it, since vt100 keeps
/// each scrollback line at the width it had and cannot shorten its scrollback
/// later (`TerminalState::new_with_scrollback`).
fn widest_cols(replay: &ReplayResult) -> u16 {
    replay
        .events
        .iter()
        .filter_map(|event| match event {
            crate::AhrEvent::Resize { cols, .. } => Some(*cols),
            _ => None,
        })
        .fold(replay.initial_cols, u16::max)
}

/// Scrollback held while replaying a recording for branch points: the replay
/// cap, so every moment of a long session is printed next to its own line
/// (specs/ah-agent-record.md section 7.7).
const BRANCH_POINTS_SCROLLBACK: usize = crate::REPLAY_SCROLLBACK_LINES;

/// Replay `replay_result` through a `TerminalState` that holds `scrollback`
/// lines above the screen, and interleave its lines with the recorded moments.
///
/// The cap is a parameter so tests can pass it with a short recording;
/// production always uses [`BRANCH_POINTS_SCROLLBACK`].
fn branch_points_from_replay(
    replay_result: &ReplayResult,
    scrollback: usize,
) -> BranchPointsResult {
    // Create a TerminalState with the same dimensions as the PTY that was recorded
    // During recording, snapshots are taken at cursor positions in the PTY output,
    // so we need to replay with the exact same PTY dimensions to get identical scrolling behavior
    let recording_terminal_cols = replay_result.initial_cols;
    let recording_terminal_rows = replay_result.initial_rows;
    let mut terminal_state = crate::TerminalState::new_with_scrollback(
        recording_terminal_rows,
        recording_terminal_cols, // Use the same height as recording to get identical scrolling
        crate::terminal_state::scrollback_lines_within_cells(
            scrollback,
            widest_cols(replay_result),
        ),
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
    interleave_with_terminal_state(&terminal_state, replay_result.total_bytes)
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

    // Moments are anchored to absolute line numbers, so walk the held lines in
    // that numbering and let TerminalState convert to its in-memory index
    // (specs/ah-agent-record.md section 7.7). Below the scrollback cap the two
    // coincide; past it the oldest held line is no longer line 0.
    let first_held = terminal_state.first_line_index_in_memory();
    let end_held = terminal_state.total_output_lines();

    // A moment whose line has dropped off the top keeps its place in the
    // output, ahead of the oldest held line, rather than vanishing.
    for snapshot in terminal_state.all_snapshots() {
        if snapshot.effective_indicator_line() < first_held {
            items.push(InterleavedItem::Snapshot(snapshot.clone()));
        }
    }

    for line_idx in (first_held.as_usize()..end_held).map(LineIndex) {
        for snapshot in terminal_state.get_snapshots_for_line(line_idx) {
            items.push(InterleavedItem::Snapshot(snapshot.clone()));
        }

        // Every index in the held range has content; the fallback only guards
        // against the range and the accessor ever disagreeing.
        let line_content = terminal_state.line_content_by_line_index(line_idx).unwrap_or_default();
        items.push(InterleavedItem::Line(line_content));
    }

    BranchPointsResult { items, total_bytes }
}

/// The terminal as a recording left it at one moment, and its size then.
pub struct TerminalMoment {
    /// The terminal, with every `Data` and `Resize` event up to the moment
    /// applied.
    pub state: crate::TerminalState,
    /// Its width then.
    pub cols: u16,
    /// Its height then.
    pub rows: u16,
}

/// The terminal as it was at `until_ts_ns` (AHR record time: Unix
/// nanoseconds), or at the end of the recording when `None`: every `Data` and
/// `Resize` event with `ts_ns <= until_ts_ns` applied, in logical replay
/// order. Used by `ah agent replay --at` and by the LLM traffic view's
/// Terminal tab (`specs/LLM-Traffic-Visualizer.md` § "Terminal at an
/// exchange").
pub fn terminal_state_at(replay: &ReplayResult, until_ts_ns: Option<u64>) -> TerminalMoment {
    let (mut cols, mut rows) = (replay.initial_cols, replay.initial_rows);
    let mut state = crate::TerminalState::new_with_scrollback(
        rows,
        cols,
        crate::terminal_state::scrollback_lines_within_cells(
            crate::REPLAY_SCROLLBACK_LINES,
            widest_cols(replay),
        ),
    );
    let past = |ts_ns: u64| until_ts_ns.is_some_and(|until| ts_ns > until);
    for event in &replay.events {
        // The replay stops at the first record later than the moment, as the
        // follower seek RPC does (`render_up_to` in the REST server), so a
        // clock that stepped back mid-recording cannot apply later output
        // after a gap, and both give the same screen.
        match event {
            crate::AhrEvent::Data { ts_ns, .. } | crate::AhrEvent::Resize { ts_ns, .. }
                if past(*ts_ns) =>
            {
                break;
            }
            crate::AhrEvent::Data { data, .. } => state.process_data(data),
            crate::AhrEvent::Resize {
                cols: new_cols,
                rows: new_rows,
                ..
            } => {
                (cols, rows) = (*new_cols, *new_rows);
                state.resize(cols, rows);
            }
            _ => {}
        }
    }
    TerminalMoment { state, cols, rows }
}

/// Every line `state` holds (scrollback, then screen), as plain text.
pub fn terminal_lines(state: &crate::TerminalState) -> Vec<String> {
    let first = state.first_line_index_in_memory().as_usize();
    (first..state.total_output_lines())
        .map(|index| state.line_content_by_line_index(crate::LineIndex(index)).unwrap_or_default())
        .collect()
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

    /// Past the scrollback cap, a moment is printed against the line it was
    /// recorded at, and moments whose lines have dropped off are still
    /// printed, in recording order, before the oldest held line. Every moment
    /// keeps the absolute `line` that `ah agent branch-points` prints in its
    /// JSON, Markdown and CSV output (specs/ah-agent-record.md section 7.7).
    #[test]
    fn branch_points_stay_on_their_recorded_lines_past_the_scrollback_cap() {
        const SCROLLBACK: usize = 5;
        const ROWS: u16 = 4;
        const LINES: usize = 30;

        let mut stream = Vec::new();
        let mut line_start = Vec::new();
        for line in 0..LINES {
            line_start.push(stream.len() as u64);
            stream.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        let moments = [
            ("dropped-first", 1),
            ("dropped-second", 3),
            ("after-cap", LINES - 3),
        ];
        let mut events = vec![
            AhrEvent::Resize {
                ts_ns: 1,
                cols: 20,
                rows: ROWS,
            },
            data_event(0, &stream),
        ];
        for (label, line) in moments {
            events.push(snapshot_event(line_start[line], label));
        }
        let replay = replay_ahr_events(events).expect("valid replay timeline");

        let result = branch_points_from_replay(&replay, SCROLLBACK);

        let rendered: Vec<String> = result
            .items
            .iter()
            .map(|item| match item {
                InterleavedItem::Line(text) => text.trim_end().to_string(),
                InterleavedItem::Snapshot(snapshot) => {
                    format!("@{}", snapshot.label.as_deref().unwrap_or(""))
                }
            })
            .collect();

        // The stream ends with a newline, so the cursor sits on an empty line
        // 30. Of lines 0..=30 the replay holds only the last SCROLLBACK + ROWS
        // (22..=30): the cap was passed and 22 lines dropped off the top.
        let total_lines = LINES + 1;
        let first_held = total_lines - (SCROLLBACK + usize::from(ROWS));
        let mut expected = vec!["@dropped-first".to_string(), "@dropped-second".to_string()];
        for line in first_held..total_lines {
            if line == LINES - 3 {
                expected.push("@after-cap".to_string());
            }
            expected.push(if line < LINES {
                format!("line {line}")
            } else {
                String::new()
            });
        }
        assert_eq!(rendered, expected);

        let recorded_lines: Vec<(Option<&str>, usize)> = result
            .items
            .iter()
            .filter_map(|item| match item {
                InterleavedItem::Snapshot(snapshot) => {
                    Some((snapshot.label.as_deref(), snapshot.line.as_usize()))
                }
                InterleavedItem::Line(_) => None,
            })
            .collect();
        let expected_lines: Vec<(Option<&str>, usize)> =
            moments.iter().map(|(label, line)| (Some(*label), *line)).collect();
        assert_eq!(
            recorded_lines, expected_lines,
            "every moment keeps the absolute line it was recorded at"
        );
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

#[cfg(test)]
mod terminal_at_tests {
    use super::*;
    use crate::AhrEvent;

    fn replay(events: Vec<AhrEvent>) -> ReplayResult {
        ReplayResult {
            events,
            initial_cols: 40,
            initial_rows: 5,
            total_bytes: 0,
        }
    }

    fn data(ts_ns: u64, start: u64, text: &str) -> AhrEvent {
        AhrEvent::Data {
            ts_ns,
            start_byte_off: start,
            data: text.as_bytes().to_vec(),
        }
    }

    /// The terminal as it was at a moment holds only the output written by
    /// then (`specs/LLM-Traffic-Visualizer.md` § "Terminal at an exchange").
    #[test]
    fn the_terminal_at_a_moment_holds_only_what_was_written_by_then() {
        let result = replay(vec![
            data(1_000, 0, "first line\r\n"),
            data(2_000, 12, "second line\r\n"),
            AhrEvent::Resize {
                ts_ns: 2_500,
                cols: 60,
                rows: 6,
            },
            data(3_000, 25, "third line\r\n"),
        ]);
        let at = |ts| terminal_lines(&terminal_state_at(&result, ts).state);
        let early = at(Some(1_500));
        assert!(
            early.iter().any(|line| line.contains("first line")),
            "{early:?}"
        );
        assert!(
            !early.iter().any(|line| line.contains("second line")),
            "{early:?}"
        );
        let middle = at(Some(2_000));
        assert!(
            middle.iter().any(|line| line.contains("second line")),
            "inclusive: {middle:?}"
        );
        assert!(
            !middle.iter().any(|line| line.contains("third line")),
            "{middle:?}"
        );
        let whole = at(None);
        assert!(
            whole.iter().any(|line| line.contains("third line")),
            "{whole:?}"
        );
        assert_eq!(
            terminal_state_at(&result, Some(2_600)).cols,
            60,
            "the resize applied by then"
        );
        assert_eq!(
            terminal_state_at(&result, Some(2_000)).cols,
            40,
            "not before it"
        );
        assert!(
            at(Some(10)).iter().all(|line| line.trim().is_empty()),
            "nothing written yet"
        );
    }
}

#[cfg(test)]
mod terminal_at_order_tests {
    use super::*;
    use crate::AhrEvent;

    /// The replay stops at the first record later than the moment, as the
    /// follower seek RPC does, so a clock that stepped back mid-recording
    /// gives both the same screen.
    #[test]
    fn the_replay_stops_at_the_first_record_later_than_the_moment() {
        let data = |ts_ns, start, text: &str| AhrEvent::Data {
            ts_ns,
            start_byte_off: start,
            data: text.as_bytes().to_vec(),
        };
        let result = ReplayResult {
            events: vec![
                data(1_000, 0, "one\r\n"),
                data(3_000, 5, "three\r\n"),
                data(2_000, 12, "two\r\n"),
            ],
            initial_cols: 40,
            initial_rows: 5,
            total_bytes: 0,
        };
        let lines = terminal_lines(&terminal_state_at(&result, Some(2_500)).state);
        assert!(lines.iter().any(|line| line.contains("one")), "{lines:?}");
        assert!(
            !lines.iter().any(|line| line.contains("two")),
            "after the stop: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("three")),
            "{lines:?}"
        );
    }
}
