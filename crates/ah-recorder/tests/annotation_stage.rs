// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's annotation stage (`specs/Clickable-Identifiers.md` § "The
//! annotation stage", § "Registry sources", § "Source-map format").
//!
//! Each test drives the real stage over a real workspace directory (walked by
//! its file-index source) and, for terminal text, a real vt100 grid
//! (`TerminalState`) fed the bytes an agent prints. No mocks: the clock the
//! coalescing reads is passed in, which is the stage's own interface, so the
//! frame interval is exercised without sleeping.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_identifiers::sources::SourceUpdate;
use ah_identifiers::{DocTarget, Kind};
use ah_recorder::{AnnotationStage, StageConfig, TerminalState};
use ah_rest_api_contract::link_map::{IdentifierSpan, batches_to_show};
use ah_rest_api_contract::{SPAN_ACTIVITY, SPAN_TERMINAL, SessionEvent, UNKNOWN_ANCHOR_BYTE};

/// One log file per test; its path is printed only when an assertion fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-recorder");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

fn workspace(dir: &Path, paths: &[&str]) {
    for path in paths {
        let full = dir.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, b"x").unwrap();
    }
}

fn identifier_batches(
    events: &[SessionEvent],
) -> Vec<&ah_rest_api_contract::SessionIdentifierSpansEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::IdentifierSpans(batch) => Some(batch),
            _ => None,
        })
        .collect()
}

/// What a mark is, independent of the source it was made in: its kind, its
/// range relative to the cited text, and its targets.
fn relative(spans: &[IdentifierSpan], text_start: u32) -> Vec<(String, u32, u32, Vec<String>)> {
    spans
        .iter()
        .map(|span| {
            (
                span.id_kind_str(),
                span.start - text_start,
                span.end - text_start,
                span.targets.iter().map(|t| t.key_str()).collect(),
            )
        })
        .collect()
}

#[test]
fn test_annotation_stage_marks_grid_rows_and_event_text_identically() {
    let mut log = TestLog::new("test_annotation_stage_marks_grid_rows_and_event_text_identically");
    let dir = tempfile::tempdir().unwrap();
    workspace(
        dir.path(),
        &[
            "crates/a/src/lib.rs",
            "crates/b/src/lib.rs",
            "docs/guide.md",
        ],
    );
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir.path())).unwrap();
    // A requirement and a commit, as their sources push them.
    stage.apply_update(&SourceUpdate::AddDoc(
        Kind::Requirement,
        DocTarget {
            id: "CLK-AREQ9".into(),
            file: "specs/Clickable-Identifiers.md".into(),
            line: 130,
        },
    ));
    let commit: Vec<u8> = (0..20u8).map(|i| i.wrapping_mul(37).wrapping_add(0x5a)).collect();
    let commit_hex: String = commit.iter().map(|b| format!("{b:02x}")).collect();
    stage.apply_update(&SourceUpdate::AddCommit(commit));

    let text = format!(
        "Fixed CLK-AREQ9 in crates/a/src/lib.rs:12:3 and lib.rs (commit {}); see docs/guide.md, https://example.com/x, not missing.rs or CLK-AREQ99.",
        &commit_hex[..7]
    );
    log.line(format!("text={text}"));

    // Once as event text.
    let event_batches = stage.annotate_event(&SessionEvent::thought(
        text.clone(),
        None,
        1_700_000_000_000,
    ));
    let event = identifier_batches(&event_batches);
    assert_eq!(
        event.len(),
        1,
        "one batch for the thought: {event_batches:?} {}",
        log.hint()
    );
    assert_eq!(event[0].source, SPAN_ACTIVITY, "{}", log.hint());
    assert_eq!(
        event[0].event_timestamp,
        1_700_000_000_000,
        "{}",
        log.hint()
    );

    // Once as PTY output, indented so the grid offsets differ from the
    // event's: the marks must agree relative to the cited text.
    let mut grid = TerminalState::new(10, 220);
    let bytes = format!("\x1b[1;32m⏺\x1b[0m  {text}\r\n");
    grid.process_data(bytes.as_bytes());
    let grid_batches = stage.on_pty_output(bytes.as_bytes(), &grid, Instant::now());
    let terminal = identifier_batches(&grid_batches);
    assert_eq!(
        terminal.len(),
        1,
        "one batch for the line: {grid_batches:?} {}",
        log.hint()
    );
    assert_eq!(terminal[0].source, SPAN_TERMINAL, "{}", log.hint());
    let line_text = terminal[0].line_text_str();
    let offset = line_text
        .find(&text)
        .map(|byte| line_text[..byte].chars().count() as u32)
        .unwrap_or_else(|| panic!("the line holds the text: {line_text:?} {}", log.hint()));
    assert_eq!(
        offset,
        3,
        "glyph and two spaces precede the text: {}",
        log.hint()
    );

    let from_event = relative(&event[0].spans, 0);
    let from_grid = relative(&terminal[0].spans, offset);
    log.line(format!("event={from_event:#?}\ngrid={from_grid:#?}"));
    assert_eq!(from_event, from_grid, "{}", log.hint());

    // The marks are the identifiers, every kind the registry holds, and
    // nothing of the same shape that it does not hold.
    let kinds: Vec<&str> = from_event.iter().map(|(kind, ..)| kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["requirement", "file", "file", "commit", "file", "url"],
        "{}",
        log.hint()
    );
    let chars: Vec<char> = text.chars().collect();
    let marked: Vec<String> = from_event
        .iter()
        .map(|(_, start, end, _)| chars[*start as usize..*end as usize].iter().collect())
        .collect();
    assert_eq!(
        marked,
        vec![
            "CLK-AREQ9".to_string(),
            "crates/a/src/lib.rs:12:3".to_string(),
            "lib.rs".to_string(),
            commit_hex[..7].to_string(),
            "docs/guide.md".to_string(),
            "https://example.com/x".to_string(),
        ],
        "{}",
        log.hint()
    );
    // `lib.rs` names both files: a choice.
    assert_eq!(from_event[2].3.len(), 2, "{}", log.hint());

    // Both sources write the file marks as `LinkSpans` too, with the batch's
    // timestamp, and a reader that knows both shows each mark once.
    for batches in [&event_batches, &grid_batches] {
        let (links, identifiers) = batches_to_show(batches.iter());
        assert!(
            links.is_empty(),
            "every LinkSpans batch is superseded: {}",
            log.hint()
        );
        assert_eq!(identifiers.len(), 1, "{}", log.hint());
        let SessionEvent::LinkSpans(link) = &batches[0] else {
            panic!("LinkSpans first: {batches:?} {}", log.hint());
        };
        assert_eq!(link.timestamp, identifiers[0].timestamp, "{}", log.hint());
        assert_eq!(link.spans.len(), 3, "the three file marks: {}", log.hint());
    }
    let SessionEvent::LinkSpans(grid_links) = &grid_batches[0] else {
        unreachable!("checked above");
    };
    assert!(
        grid_links.spans.iter().all(|s| s.line == 0 && s.anchor_byte == 0),
        "{}",
        log.hint()
    );
}

/// The stage runs at most once per frame interval; the run a burst of output
/// owes happens at its deadline.
#[test]
fn test_stage_coalesces_runs_within_a_frame_interval() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["a.rs", "b.rs"]);
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir.path())).unwrap();
    let mut grid = TerminalState::new(5, 40);
    let t0 = Instant::now();

    grid.process_data(b"see a.rs\r\n");
    assert_eq!(
        identifier_batches(&stage.on_pty_output(b"see a.rs\r\n", &grid, t0)).len(),
        1
    );
    // Within the interval: nothing now, a run owed at the deadline.
    grid.process_data(b"see b.rs\r\n");
    let now = t0 + Duration::from_millis(5);
    assert!(stage.on_pty_output(b"see b.rs\r\n", &grid, now).is_empty());
    let deadline = stage.deadline().expect("a run is owed");
    assert_eq!(
        deadline,
        t0 + ah_recorder::annotation_stage::COALESCE_INTERVAL
    );
    assert!(stage.run_if_due(&grid, deadline - Duration::from_millis(1)).is_empty());
    let late = stage.run_if_due(&grid, deadline);
    let batches = identifier_batches(&late);
    assert_eq!(batches.len(), 1, "only the new line: {late:?}");
    assert_eq!(batches[0].line_text_str(), "see b.rs");
    assert!(stage.deadline().is_none(), "nothing owed after the run");
}

/// A line that only scrolled is not annotated or emitted again (the line
/// cache and the per-row record); the cache's size is bounded.
#[test]
fn test_line_cache_skips_scrolled_lines_and_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["src/lib.rs"]);
    let mut config = StageConfig::for_workspace(dir.path());
    config.line_cache_bytes = 4096;
    let mut stage = AnnotationStage::new(config).unwrap();
    let mut grid = TerminalState::new(4, 60);
    let mut now = Instant::now();
    let mut emitted_texts = Vec::new();
    for n in 0..200 {
        let chunk = format!("line {n} cites src/lib.rs\r\n");
        grid.process_data(chunk.as_bytes());
        now += Duration::from_millis(20);
        for batch in identifier_batches(&stage.on_pty_output(chunk.as_bytes(), &grid, now)) {
            emitted_texts.push(batch.line_text_str());
        }
    }
    // Each line is emitted once, when it appears, however often it scrolls.
    let expected: Vec<String> = (0..200).map(|n| format!("line {n} cites src/lib.rs")).collect();
    assert_eq!(emitted_texts, expected);
    assert!(
        stage.cached_lines() < 200,
        "the cache keeps within its byte bound: {} lines",
        stage.cached_lines()
    );
}

/// A file named before it exists is marked once a source adds it: in the
/// event that named it, and in a line that has left the screen; a removed
/// file is retracted.
#[test]
fn test_late_addition_reaches_events_and_lines_through_the_miss_table() {
    let mut log =
        TestLog::new("test_late_addition_reaches_events_and_lines_through_the_miss_table");
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["README.md"]);
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir.path())).unwrap();

    let thought =
        SessionEvent::thought("I will create src/new_module.rs next".to_string(), None, 42);
    assert!(identifier_batches(&stage.annotate_event(&thought)).is_empty());

    let mut grid = TerminalState::new(3, 60);
    let mut now = Instant::now();
    for chunk in [
        "planning src/new_module.rs\r\n",
        "a\r\n",
        "b\r\n",
        "c\r\n",
        "d\r\n",
    ] {
        grid.process_data(chunk.as_bytes());
        now += Duration::from_millis(20);
        stage.on_pty_output(chunk.as_bytes(), &grid, now);
    }
    assert!(stage.miss_table_len() > 0, "{}", log.hint());

    // The agent creates the file; the recorder sees its edit.
    workspace(dir.path(), &["src/new_module.rs"]);
    let edit = SessionEvent::FileEdit(ah_rest_api_contract::SessionFileEditEvent {
        file_path: b"src/new_module.rs".to_vec(),
        lines_added: 1,
        lines_removed: 0,
        description: None,
        timestamp: 43,
    });
    let gained = stage.annotate_event(&edit);
    log.line(format!("gained={gained:#?}"));
    let batches = identifier_batches(&gained);
    let line = batches.iter().find(|b| b.source == SPAN_TERMINAL).unwrap_or_else(|| {
        panic!(
            "the line that left the screen gains its mark: {}",
            log.hint()
        )
    });
    assert_eq!(
        line.line_text_str(),
        "planning src/new_module.rs",
        "{}",
        log.hint()
    );
    assert_eq!(line.spans.len(), 1, "{}", log.hint());
    assert_eq!(
        line.spans[0].targets[0].key_str(),
        "file:src/new_module.rs",
        "{}",
        log.hint()
    );
    let event = batches
        .iter()
        .find(|b| b.source == SPAN_ACTIVITY)
        .unwrap_or_else(|| panic!("the thought gains its mark: {}", log.hint()));
    assert_eq!(event.event_timestamp, 42, "{}", log.hint());
    assert_eq!(
        (event.spans[0].start, event.spans[0].end),
        (14, 31),
        "{}",
        log.hint()
    );
    // Late batches are placed by text or by event, never by row.
    assert!(
        !gained.iter().any(|e| matches!(e, SessionEvent::LinkSpans(_))),
        "{}",
        log.hint()
    );

    // The file is deleted: its target is retracted.
    std::fs::remove_file(dir.path().join("src/new_module.rs")).unwrap();
    let removal = SessionEvent::FileEdit(ah_rest_api_contract::SessionFileEditEvent {
        file_path: b"src/new_module.rs".to_vec(),
        lines_added: 0,
        lines_removed: 1,
        description: None,
        timestamp: 44,
    });
    let retracted = stage.annotate_event(&removal);
    assert!(
        identifier_batches(&retracted)
            .iter()
            .any(|b| b.retracted == vec![b"file:src/new_module.rs".to_vec()]),
        "{retracted:?} {}",
        log.hint()
    );
}

/// A token the full miss table dropped is not marked when its identifier is
/// registered later; one it kept is.
#[test]
fn test_entry_dropped_from_the_full_miss_table_is_not_marked() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["README.md"]);
    let mut config = StageConfig::for_workspace(dir.path());
    config.miss_table_bytes = 2048;
    let mut stage = AnnotationStage::new(config).unwrap();
    for n in 0..100u64 {
        let thought = SessionEvent::thought(format!("todo: write file_{n:03}.rs"), None, 1000 + n);
        stage.annotate_event(&thought);
    }
    assert!(stage.miss_table_bytes() <= 2048);
    let add = |stage: &mut AnnotationStage, name: &str| {
        identifier_batches(&stage.apply_update(&SourceUpdate::AddFile(name.to_string())))
            .iter()
            .map(|b| b.event_timestamp)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        add(&mut stage, "file_000.rs"),
        Vec::<u64>::new(),
        "dropped first"
    );
    assert_eq!(add(&mut stage, "file_099.rs"), vec![1099], "kept");
}

/// The `LinkSpans` span the stage wrote for the first file mark of `bytes`
/// printed to a fresh grid of `rows` x 60.
fn first_terminal_link(dir: &Path, rows: u16, bytes: &[u8]) -> ah_rest_api_contract::LinkSpan {
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir)).unwrap();
    let mut grid = TerminalState::new(rows, 60);
    grid.process_data(bytes);
    let events = stage.on_pty_output(bytes, &grid, Instant::now());
    events
        .iter()
        .find_map(|e| match e {
            SessionEvent::LinkSpans(batch) => batch.spans.first().cloned(),
            _ => None,
        })
        .expect("a LinkSpans batch")
}

/// A line the stream printed is anchored at the PTY byte its text starts at.
/// A line a program wrote over (a TUI redrawing a row by cursor addressing)
/// is shown with text no newline of the stream printed there, so it has no
/// anchor and is placed by its row: the WebUI terminal would otherwise place
/// the mark on whatever line the guessed offset names.
#[test]
fn test_anchor_names_the_line_the_stream_printed_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["src/lib.rs"]);

    // Control: the lines are printed in order; the second starts at byte 7.
    let printed = first_terminal_link(
        dir.path(),
        6,
        b"first\r\nsee \x1b[1msrc/lib.rs\x1b[0m here\r\n",
    );
    assert_eq!(printed.line, 1);
    assert_eq!(printed.anchor_byte, 7, "a printed line is anchored");

    // The same two newlines, but the marked row was drawn over by cursor
    // addressing: the first newline-line printed other text.
    let redrawn = first_terminal_link(
        dir.path(),
        6,
        b"decoy line\r\nsecond\r\n\x1b[1;1H\x1b[2Ksee src/lib.rs\x1b[3;1H",
    );
    assert_eq!(redrawn.line, 0);
    assert_eq!(
        redrawn.anchor_byte, UNKNOWN_ANCHOR_BYTE,
        "a redrawn line has no anchor"
    );

    // A carriage return rewrites the line in place: the text the grid shows
    // is the text printed after the return, so the line is the stream's own
    // and keeps its anchor (a progress line, an agent's status redraw).
    let rewritten = first_terminal_link(dir.path(), 6, b"decoy\rsee src/lib.rs\r\n");
    assert_eq!(rewritten.line, 0);
    assert_eq!(
        rewritten.anchor_byte, 0,
        "a line rewritten after a carriage return is anchored"
    );
}

/// A terminal line below the cursor (a TUI's status row) has no newline
/// anchor; its `LinkSpans` span is placed by its row.
#[test]
fn test_rows_without_a_newline_anchor_are_placed_by_row() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["src/lib.rs"]);
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir.path())).unwrap();
    let mut grid = TerminalState::new(6, 60);
    // Draw a status row at row 5 by cursor addressing, then return the cursor
    // to the top.
    let bytes = b"\x1b[6;1Hstatus: src/lib.rs\x1b[1;1H";
    grid.process_data(bytes);
    let events = stage.on_pty_output(bytes, &grid, Instant::now());
    let link = events
        .iter()
        .find_map(|e| match e {
            SessionEvent::LinkSpans(batch) => Some(batch),
            _ => None,
        })
        .expect("a LinkSpans batch for the status row");
    assert_eq!(link.spans[0].line, 5);
    assert_eq!(link.spans[0].anchor_byte, UNKNOWN_ANCHOR_BYTE);
    assert_eq!((link.spans[0].start, link.spans[0].end), (8, 18));
}

/// The command output `ah serve` logs from its command-trace bridge is
/// annotated like every event text: the recorder makes the same `Log` event
/// from the same traced chunk (`ah_core::command_trace_log_event`) and the
/// stage marks it. Its batch carries the text, because a `Log` event's
/// millisecond timestamp is shared by the chunks a quick command prints
/// (`specs/Clickable-Identifiers.md` § "Source-map format"); a thought's batch
/// does not.
#[test]
fn test_log_event_batch_carries_its_text() {
    let dir = tempfile::tempdir().unwrap();
    workspace(dir.path(), &["src/parser.rs"]);
    let mut stage = AnnotationStage::new(StageConfig::for_workspace(dir.path())).unwrap();
    let text = "error: unused variable at src/parser.rs:3";
    let log = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Error,
        text.to_string(),
        Some("42".to_string()),
        1_700_000_000_123,
    );
    let batches = stage.annotate_event(&log);
    let batch = identifier_batches(&batches);
    assert_eq!(batch.len(), 1, "{batches:?}");
    assert_eq!(batch[0].event_timestamp, 1_700_000_000_123);
    assert_eq!(batch[0].line_text, text.as_bytes());
    let start = text.find("src/parser.rs").unwrap() as u32;
    assert_eq!(
        relative(&batch[0].spans, start),
        vec![(
            "file".to_string(),
            0,
            "src/parser.rs:3".len() as u32,
            vec!["file:src/parser.rs".to_string()]
        )]
    );
    // A `Log` batch is never written as `LinkSpans`, which a reader would
    // attach to another card.
    assert!(!batches.iter().any(|e| matches!(e, SessionEvent::LinkSpans(_))));

    let thought = stage.annotate_event(&SessionEvent::thought(
        text.to_string(),
        None,
        1_700_000_000_124,
    ));
    let thought = identifier_batches(&thought);
    assert!(thought[0].line_text.is_empty());
}
