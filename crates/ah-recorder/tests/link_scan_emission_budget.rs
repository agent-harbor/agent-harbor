// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What one emission of the terminal link scanner holds is bounded
//! (audit-mgr #680; specs/Process-Memory-Bounds.md, "Terminal output
//! scanners").
//!
//! The recorder and the daemon's executor store each [`LineSpans`] emission
//! as a session event. #343 bounded the line a scanner keeps, its re-scans and
//! the number of its emissions; nothing bounded what one emission held. A
//! path token resolved to a target for every indexed file with its basename
//! (a million `mod.rs` made one span of a million targets), and a line held a
//! span for every path in it. These tests drive a real scanner over an
//! in-memory workspace index with a million targets for one token, hundreds
//! of spans on one line, spans too large together for one emission, and
//! seeded random lines of nested escapes and deeply nested paths. Each
//! emission must stay within [`LINK_TARGET_BUDGET`] and [`LINK_LINE_BUDGET`],
//! counted as the recorder stores it (JSON), and carry a truncation marker
//! for what it left out. A control line, within budget, is emitted exactly as
//! before.
//!
//! @tag ah-recorder
//! @spec specs/Process-Memory-Bounds.md

use std::io::Write;

use ah_core::scan_budget::Truncation;
use ah_recorder::link_resolver::{
    LINK_LINE_BUDGET, LINK_TARGET_BUDGET, LineSpans, LinkResolver, TerminalLinkScanner,
    WorkspaceIndex,
};
use ah_rest_api_contract::{SPAN_TERMINAL, SessionEvent};

/// The bytes the recorder stores for an emission: the JSON event
/// `RecordingSession::scan_link_spans` writes.
fn stored_bytes(line: &LineSpans) -> usize {
    let event = SessionEvent::link_spans(SPAN_TERMINAL, line.spans.clone(), 0);
    serde_json::to_vec(&event).expect("serialize the link-span event").len()
}

/// What an emission may store: the line budget's bytes, and the event's own
/// envelope.
const STORED_MAX: usize = LINK_LINE_BUDGET.max_emission_bytes + 256;

/// A per-test log file, named after the test, that failures point at.
struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_recorder_logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{name}_{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the log file");
        Self { file, path }
    }
}

/// Check every invariant of one emission, logging it.
fn assert_within_budget(log: &mut TestLog, what: &str, line: &LineSpans) {
    let stored = stored_bytes(line);
    let _ = writeln!(
        log.file,
        "{what}: {} spans, {} targets, {stored} bytes stored, truncation {:?}",
        line.spans.len(),
        line.spans.iter().map(|span| span.targets.len()).sum::<usize>(),
        line.truncation
    );
    assert!(
        line.spans.len() <= LINK_LINE_BUDGET.max_items,
        "{what}: {} spans in one emission (log: {})",
        line.spans.len(),
        log.path.display()
    );
    for span in &line.spans {
        assert!(
            !span.targets.is_empty() && span.targets.len() <= LINK_TARGET_BUDGET.max_items,
            "{what}: a span of {} targets (log: {})",
            span.targets.len(),
            log.path.display()
        );
    }
    assert!(
        stored <= STORED_MAX,
        "{what}: one emission stores {stored} bytes, over {STORED_MAX} (log: {})",
        log.path.display()
    );
}

/// The workspace files sharing the basename `mod.rs`.
const SHARED_BASENAME_FILES: usize = 1_000_000;

#[test]
fn a_million_targets_for_one_token_are_capped_to_the_best_ranked_and_marked() {
    let mut log = TestLog::new("a_million_targets_for_one_token");
    let index = WorkspaceIndex::from_paths(
        "/ws",
        (0..SHARED_BASENAME_FILES).map(|i| format!("d{i}/mod.rs")),
    );
    let mut scanner = TerminalLinkScanner::new(LinkResolver::new(index, None, Default::default()));
    let emissions = scanner.push(b"edit mod.rs now\n");
    assert_eq!(emissions.len(), 1, "log: {}", log.path.display());
    let line = &emissions[0];
    assert_within_budget(&mut log, "a million targets", line);
    assert_eq!(line.spans.len(), 1);

    // The best ranked are kept: the shortest paths, then lexicographic.
    let kept: Vec<String> = line.spans[0].targets.iter().map(|t| t.path_str()).collect();
    let expected: Vec<String> =
        (0..LINK_TARGET_BUDGET.max_items).map(|i| format!("d{i}/mod.rs")).collect();
    assert_eq!(kept, expected);

    // The marker counts every target left out.
    assert_eq!(
        line.truncation.dropped_items,
        (SHARED_BASENAME_FILES - kept.len()) as u64,
        "the emission's truncation marker: {:?} (log: {})",
        line.truncation,
        log.path.display()
    );
}

#[test]
fn the_spans_of_one_line_are_capped_to_the_leftmost_and_marked() {
    let mut log = TestLog::new("the_spans_of_one_line");
    // 450 resolvable paths on one line, within its 4096-character cap.
    let paths: Vec<String> = (0..450).map(|i| format!("f{i}.rs")).collect();
    let index = WorkspaceIndex::from_paths("/ws", paths.iter());
    let mut scanner = TerminalLinkScanner::new(LinkResolver::new(index, None, Default::default()));
    let mut text = paths.join(" ");
    assert!(
        text.chars().count() < 4096,
        "the line fits the scanner's line cap"
    );
    text.push('\n');
    let emissions = scanner.push(text.as_bytes());
    assert_eq!(emissions.len(), 1, "log: {}", log.path.display());
    let line = &emissions[0];
    assert_within_budget(&mut log, "450 spans", line);
    assert_eq!(line.spans.len(), LINK_LINE_BUDGET.max_items);
    for (span, path) in line.spans.iter().zip(&paths) {
        assert_eq!(
            span.targets[0].path_str(),
            *path,
            "the leftmost spans are kept, in order"
        );
    }
    assert_eq!(
        line.truncation.dropped_items,
        (paths.len() - LINK_LINE_BUDGET.max_items) as u64,
        "the emission's truncation marker: {:?} (log: {})",
        line.truncation,
        log.path.display()
    );
}

#[test]
fn spans_too_large_together_are_cut_at_the_emission_bytes_and_marked() {
    let mut log = TestLog::new("spans_too_large_together");
    // 40 basenames, each in 40 directories nested 8 deep: every token
    // resolves to 40 targets of about 100 bytes, its 32 best fit a span, and
    // 40 such spans are four times what one emission may store.
    let deep = "nested-dir/".repeat(8);
    let index = WorkspaceIndex::from_paths(
        "/ws",
        (0..40)
            .flat_map(|b| (0..40).map(move |d| (b, d)))
            .map(|(b, d)| format!("{deep}c{d}/b{b}.rs")),
    );
    let mut scanner = TerminalLinkScanner::new(LinkResolver::new(index, None, Default::default()));
    let mut text = (0..40).map(|b| format!("b{b}.rs")).collect::<Vec<_>>().join(" ");
    text.push('\n');
    let emissions = scanner.push(text.as_bytes());
    assert_eq!(emissions.len(), 1, "log: {}", log.path.display());
    let line = &emissions[0];
    assert_within_budget(&mut log, "40 large spans", line);
    assert!(
        line.spans.len() < 40,
        "all 40 spans fit one emission: {} bytes stored (log: {})",
        stored_bytes(line),
        log.path.display()
    );
    assert!(
        line.truncation.is_truncated(),
        "no truncation marker (log: {})",
        log.path.display()
    );
}

#[test]
fn fuzzed_lines_with_nested_escapes_and_deep_paths_stay_within_budget() {
    let mut log = TestLog::new("fuzzed_lines_with_nested_escapes");
    // Ten basenames, each in 100 directories, some nested 300 deep.
    let index = WorkspaceIndex::from_paths(
        "/ws",
        (0..10).flat_map(|b| {
            (0..100).map(move |d| {
                let nest = if d % 10 == 0 {
                    "n/".repeat(300)
                } else {
                    String::new()
                };
                format!("{nest}dir{d}/x{b}.rs")
            })
        }),
    );
    let mut scanner = TerminalLinkScanner::new(LinkResolver::new(index, None, Default::default()));
    let mut state: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut emitted = 0usize;
    for round in 0..200 {
        let mut chunk = Vec::new();
        for _ in 0..2000 {
            match next() % 10 {
                0..=3 => chunk.extend_from_slice(format!("x{}.rs ", next() % 10).as_bytes()),
                4 => chunk.extend_from_slice(b"\x1b[\x1b]\x1b[\x1b[1;31m"),
                5 => {
                    let depth = (next() % 300) as usize;
                    let path = format!(
                        "{}dir{}/x{}.rs:{}",
                        "n/".repeat(depth),
                        next() % 100,
                        next() % 10,
                        next() % 99
                    );
                    chunk.extend_from_slice(format!("(({path})) ").as_bytes());
                }
                6 => chunk.push(b'\r'),
                7 => chunk.push(if next() % 4 == 0 { b'\n' } else { b' ' }),
                _ => chunk.extend_from_slice(b"word "),
            }
        }
        for line in scanner.push(&chunk) {
            emitted += 1;
            assert_within_budget(&mut log, &format!("round {round}"), &line);
        }
    }
    if let Some(line) = scanner.flush() {
        assert_within_budget(&mut log, "flush", &line);
    }
    let _ = writeln!(log.file, "emissions: {emitted}");
    assert!(
        emitted > 0,
        "the fuzzed output resolved no link (log: {})",
        log.path.display()
    );
}

#[test]
fn a_line_within_budget_is_emitted_unchanged() {
    // The control: a normal line, and activity text, are emitted as before
    // and carry no truncation marker.
    let index =
        WorkspaceIndex::from_paths("/ws", ["src/lib.rs", "crates/a/src/lib.rs", "README.md"]);
    let resolver = LinkResolver::new(index, Some("crates/a".to_string()), Default::default());
    let mut scanner = TerminalLinkScanner::new(resolver.clone());
    let emissions = scanner.push(b"see lib.rs:3 and README.md\n");
    assert_eq!(emissions.len(), 1);
    let line = &emissions[0];
    assert_eq!(line.truncation, Truncation::default());
    assert_eq!((line.line_index, line.anchor_byte), (0, 0));
    assert_eq!(line.spans.len(), 2);
    let first: Vec<String> = line.spans[0].targets.iter().map(|t| t.path_str()).collect();
    assert_eq!(
        first,
        ["crates/a/src/lib.rs", "src/lib.rs"],
        "cwd first, then shortest"
    );
    assert_eq!(line.spans[0].targets[0].line, 3);
    assert_eq!((line.spans[0].start, line.spans[0].end), (4, 12));
    assert_eq!((line.spans[1].start, line.spans[1].end), (17, 26));
    assert_eq!(line.spans[1].targets.len(), 1);
    assert_eq!(line.spans[1].targets[0].path_str(), "README.md");

    let (spans, truncation) =
        resolver.resolve_activity_text_bounded("\x1b[1mbuilt\x1b[0m README.md");
    assert_eq!(truncation, Truncation::default());
    assert_eq!(spans.len(), 1);
    assert_eq!((spans[0].start, spans[0].end), (6, 15));
    assert_eq!(
        resolver.resolve_activity_text("\x1b[1mbuilt\x1b[0m README.md"),
        spans
    );
}
