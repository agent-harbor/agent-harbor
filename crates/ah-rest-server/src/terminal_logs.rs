// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session's terminal output as log lines, which `GET
//! /api/v1/sessions/{id}/logs` merges with the session's log entries
//! (`specs/REST-Service/API.md` § Logs and Events; `specs/CLI/session.md`
//! `ah session logs`).
//!
//! An interactive agent — `ah claude` started from a terminal, `ai --ah-lite
//! claude` — talks to its user through its terminal only. Its session's events
//! carry no `log` entry of its own (once it ended, only the daemon's `[exit]`
//! lines), so a logs reader that looked only at those printed nothing for a
//! session whose screen was full. Its terminal is in the
//! session's `recording.ahr`; this module replays that recording through the
//! same [`TerminalState`] the session viewer and the recording RPCs render with
//! (alternate-screen output and full-screen redraws included) and returns the
//! rendered text, one entry per non-blank line.
//!
//! Each line is stamped with the time it was first seen painted on the screen,
//! sampled at most every [`SAMPLE_INTERVAL_NS`] of recording time, so the
//! entries are in time order and `since`/`--follow` advance over them. A
//! recording the recorder is still writing ends at its last whole block.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;

use ah_recorder::reader::AhrReader;
use ah_recorder::{AhrEvent, InMemoryLineIndex, TerminalState};
use ah_rest_api_contract::{LogEntry, LogLevel};
use chrono::{DateTime, Utc};

/// The scrollback the replay keeps: the replay cap, so the logs carry the
/// output of a long session from its start (specs/ah-agent-record.md
/// section 7.7).
const SCROLLBACK_LINES: usize = ah_recorder::REPLAY_SCROLLBACK_LINES;

/// How often (in recording time) the screen is sampled for newly painted
/// lines. Recorders write one record per PTY read, often a few bytes; sampling
/// each would cost a screen scan per record.
const SAMPLE_INTERVAL_NS: u64 = 200_000_000;

/// The terminal output recorded at `path`, one log entry per non-blank
/// rendered line, in order. Empty when the recording holds no output.
pub fn terminal_log_entries(path: &Path) -> std::io::Result<Vec<LogEntry>> {
    let mut reader = AhrReader::new(path)?;
    let mut terminal = TerminalState::new_with_scrollback(24, 80, SCROLLBACK_LINES);
    let mut first_painted: HashMap<usize, u64> = HashMap::new();
    let mut last_ts: Option<u64> = None;
    let mut last_sample: Option<u64> = None;
    let mut unsampled = false;
    loop {
        let block = match reader.read_next_block() {
            Ok(Some(block)) => block,
            Ok(None) => break,
            // A torn tail: the recorder has not finished writing it.
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        };
        for event in block {
            match event {
                AhrEvent::Data { ts_ns, data, .. } => {
                    terminal.process_data(&data);
                    last_ts = Some(ts_ns);
                    unsampled = true;
                    if last_sample.is_none_or(|at| ts_ns.saturating_sub(at) >= SAMPLE_INTERVAL_NS) {
                        sample_screen(&terminal, &mut first_painted, ts_ns);
                        last_sample = Some(ts_ns);
                        unsampled = false;
                    }
                }
                AhrEvent::Resize { cols, rows, .. } => terminal.resize(cols, rows),
                AhrEvent::Snapshot(_) | AhrEvent::AgentEvent { .. } => {}
            }
        }
    }
    let Some(end_ts) = last_ts else {
        return Ok(Vec::new());
    };
    if unsampled {
        sample_screen(&terminal, &mut first_painted, end_ts);
    }

    let in_memory = terminal.total_output_lines_in_memory();
    let dropped = terminal.total_output_lines().saturating_sub(in_memory);
    let mut entries = Vec::new();
    let mut floor = 0u64;
    for index in 0..in_memory {
        let line = terminal.line_content(InMemoryLineIndex(index));
        let text = line.trim_end();
        if text.is_empty() {
            continue;
        }
        // Stamps never go backwards: a line repainted in place keeps the time
        // of whatever first occupied its row, which can precede the line
        // above it.
        let ts = first_painted.get(&(dropped + index)).copied().unwrap_or(end_ts).max(floor);
        floor = ts;
        entries.push(LogEntry {
            level: LogLevel::Info,
            message: text.to_string(),
            ts: timestamp(ts),
        });
    }
    Ok(entries)
}

/// Record, for every visible row painted for the first time, when it was.
fn sample_screen(terminal: &TerminalState, first_painted: &mut HashMap<usize, u64>, ts_ns: u64) {
    let in_memory = terminal.total_output_lines_in_memory();
    let dropped = terminal.total_output_lines().saturating_sub(in_memory);
    let rows = terminal.line_count().min(in_memory);
    for index in in_memory - rows..in_memory {
        let absolute = dropped + index;
        if first_painted.contains_key(&absolute) {
            continue;
        }
        if !terminal.line_content(InMemoryLineIndex(index)).trim_end().is_empty() {
            first_painted.insert(absolute, ts_ns);
        }
    }
}

fn timestamp(ts_ns: u64) -> DateTime<Utc> {
    let nanos = i64::try_from(ts_ns).unwrap_or(i64::MAX);
    DateTime::<Utc>::from_timestamp_nanos(nanos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_recorder::{AhrWriter, RecData, RecResize, Record, WriterConfig};

    const T0: u64 = 1_800_000_000_000_000_000;

    fn write_recording(path: &Path, chunks: &[(u64, &[u8])]) {
        let mut writer = AhrWriter::create(path, WriterConfig::default()).expect("writer");
        writer
            .append_record(Record::Resize(RecResize::new(T0, 80, 24)))
            .expect("resize");
        let mut offset = 0u64;
        for (ts, bytes) in chunks {
            writer
                .append_record(Record::Data(RecData::new(*ts, offset, bytes.to_vec())))
                .expect("data");
            offset += bytes.len() as u64;
        }
        writer.finalize().expect("finalize");
    }

    #[test]
    fn an_interactive_agents_screen_is_its_log() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recording.ahr");
        // A banner and a prompt drawn with colours and cursor moves, an error
        // a second later, and an alternate-screen redraw: what a TUI agent
        // paints, not plain lines.
        write_recording(
            &path,
            &[
                (T0, b"\x1b[1;36mWelcome to Agent\x1b[0m banner-4b1e\r\n"),
                (T0 + 10, b"\x1b[2;1H> prompt\x1b[K"),
                (T0 + 1_000_000_000, b"\r\n\x1b[31mAPI Error: 401\x1b[0m\r\n"),
            ],
        );
        let entries = terminal_log_entries(&path).expect("entries");
        let messages: Vec<&str> = entries.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(
            messages,
            ["Welcome to Agent banner-4b1e", "> prompt", "API Error: 401"],
            "{entries:#?}"
        );
        assert_eq!(entries[0].ts, timestamp(T0));
        assert_eq!(entries[2].ts, timestamp(T0 + 1_000_000_000));
        assert!(entries.windows(2).all(|pair| pair[0].ts <= pair[1].ts));
    }

    #[test]
    fn a_recording_without_output_has_no_lines() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("recording.ahr");
        write_recording(&path, &[]);
        assert!(terminal_log_entries(&path).expect("entries").is_empty());
    }
}
