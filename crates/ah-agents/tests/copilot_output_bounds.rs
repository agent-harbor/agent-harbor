// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Copilot output detector keeps and emits a bounded amount whatever the
//! output (audit-mgr #681; specs/Process-Memory-Bounds.md, "Terminal output
//! scanners").
//!
//! `CopilotAgent::parse_output` turns a run's output, the agent's and whatever
//! it printed, into events. It copied every line whole into an event and
//! emitted an event for every line: a 100 MiB line became a 100 MiB event, a
//! million lines a million events. These tests feed it such output, nested
//! brackets and seeded random bytes, and require every event to keep at most
//! [`COPILOT_OUTPUT_BUDGET`]'s line bytes (marked when cut), and every output
//! to yield at most its events and bytes, the latest, after a marker event
//! that counts the lines left out. A control output, within budget, yields
//! exactly the events it did before.
//!
//! @tag ah-agents
//! @spec specs/Process-Memory-Bounds.md

use std::io::Write;

use ah_agents::copilot::{COPILOT_OUTPUT_BUDGET, CopilotAgent};
use ah_agents::{AgentEvent, AgentExecutor};
use ah_core::scan_budget::TRUNCATION_MARKER;

/// The longest event text: a line's kept bytes, a space and the marker.
const EVENT_TEXT_MAX: usize = COPILOT_OUTPUT_BUDGET.max_item_bytes + 1 + TRUNCATION_MARKER.len();

/// A per-test log file, named after the test, that failures point at.
struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_agents_logs");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let path = dir.join(format!("{name}_{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the log file");
        Self { file, path }
    }
}

/// An event's text, whichever kind it is.
fn text(event: &AgentEvent) -> String {
    match event {
        AgentEvent::Thinking { content } | AgentEvent::Output { content } => content.clone(),
        AgentEvent::Error { message } => message.clone(),
        AgentEvent::ToolUse { arguments, .. } => {
            arguments["line"].as_str().unwrap_or_default().to_string()
        }
        other => panic!("the detector emitted an unexpected event: {other:?}"),
    }
}

/// Parse `output` and check every invariant of the emission.
fn parse_within_budget(log: &mut TestLog, what: &str, output: &[u8]) -> Vec<AgentEvent> {
    let events = CopilotAgent::new().parse_output(output).expect("parse the output");
    let texts: Vec<String> = events.iter().map(text).collect();
    let bytes: usize = texts.iter().map(String::len).sum();
    let _ = writeln!(log.file, "{what}: {} events, {bytes} bytes", events.len());
    assert!(
        events.len() <= COPILOT_OUTPUT_BUDGET.max_items + 1,
        "{what}: {} events from one output (log: {})",
        events.len(),
        log.path.display()
    );
    if let Some(long) = texts.iter().find(|text| text.len() > EVENT_TEXT_MAX) {
        panic!(
            "{what}: an event of {} bytes (log: {})",
            long.len(),
            log.path.display()
        );
    }
    assert!(
        bytes <= COPILOT_OUTPUT_BUDGET.max_emission_bytes + 128,
        "{what}: {bytes} bytes of events from one output (log: {})",
        log.path.display()
    );
    events
}

#[test]
fn a_100_mib_line_is_cut_and_marked() {
    let mut log = TestLog::new("copilot_a_100_mib_line");
    let mut output = vec![b'a'; 100 * 1024 * 1024];
    output.extend_from_slice(b"\nThinking about the next step\n");
    let events = parse_within_budget(&mut log, "a 100 MiB line", &output);
    assert_eq!(events.len(), 2, "log: {}", log.path.display());
    let cut = text(&events[0]);
    assert!(cut.starts_with(&"a".repeat(COPILOT_OUTPUT_BUDGET.max_item_bytes)));
    assert!(
        cut.ends_with(TRUNCATION_MARKER),
        "the cut line carries no truncation marker (log: {})",
        log.path.display()
    );
    assert!(matches!(events[0], AgentEvent::Output { .. }));
    assert!(matches!(events[1], AgentEvent::Thinking { .. }));
}

#[test]
fn a_million_lines_are_capped_to_the_latest_and_marked() {
    let mut log = TestLog::new("copilot_a_million_lines");
    let mut output = Vec::new();
    for index in 0..1_000_000 {
        output.extend_from_slice(format!("line {index}\n").as_bytes());
    }
    let events = parse_within_budget(&mut log, "a million lines", &output);
    let first = text(&events[0]);
    assert!(
        first.starts_with(TRUNCATION_MARKER),
        "no truncation marker first: {first:?} (log: {})",
        log.path.display()
    );
    let kept = events.len() - 1;
    assert!(
        first.contains(&format!(" {} lines ", 1_000_000 - kept)),
        "the marker does not count the lines left out: {first:?}"
    );
    assert_eq!(text(&events[1]), format!("line {}", 1_000_000 - kept));
    assert_eq!(text(events.last().expect("events")), "line 999999");
}

#[test]
fn nested_and_fuzzed_output_stays_within_budget() {
    let mut log = TestLog::new("copilot_nested_and_fuzzed");
    // Deep nesting: a million brackets around a tool call, on one line.
    let mut nested = "(".repeat(1_000_000);
    nested.push_str("shell(ls)");
    nested.push_str(&")".repeat(1_000_000));
    nested.push('\n');
    let events = parse_within_budget(&mut log, "deep nesting", nested.as_bytes());
    assert_eq!(events.len(), 1);
    assert!(text(&events[0]).ends_with(TRUNCATION_MARKER));

    // Seeded random output: long runs, short lines, invalid UTF-8.
    let mut state: u64 = 0x5851_f42d_4c95_7f2d;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..32 {
        let mut output = Vec::new();
        while output.len() < 512 * 1024 {
            match next() % 6 {
                0 => output.extend(std::iter::repeat_n(b'x', (next() % 20_000) as usize)),
                1 => output.extend_from_slice(b"Running shell(cargo test)\n"),
                2 => output.extend_from_slice(&[0xe2, 0x82, b'\n', 0xff, 0xc3]),
                3 => output.push(b'\n'),
                _ => output.push((next() & 0xff) as u8),
            }
        }
        parse_within_budget(&mut log, &format!("round {round}"), &output);
    }
}

#[test]
fn an_output_within_budget_is_parsed_unchanged() {
    // The control: the events a normal output yielded before.
    let output = b"Thinking about the task\r\n  Running shell(ls)\n\nerror: build Failed\nDone.\n";
    let events = CopilotAgent::new().parse_output(output).expect("parse the output");
    assert_eq!(events.len(), 4, "{events:?}");
    assert!(
        matches!(&events[0], AgentEvent::Thinking { content } if content == "Thinking about the task")
    );
    assert!(matches!(
        &events[1],
        AgentEvent::ToolUse { tool_name, arguments }
            if tool_name == "shell" && arguments["line"] == "Running shell(ls)"
    ));
    assert!(
        matches!(&events[2], AgentEvent::Error { message } if message == "error: build Failed")
    );
    assert!(matches!(&events[3], AgentEvent::Output { content } if content == "Done."));
}
