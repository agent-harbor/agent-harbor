// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4 hit-test tests: the shared span-under-cursor logic (across scroll) and the
//! cross-language Rust/TypeScript conformance suite
//! (`specs/Clickable-Identifiers.md`).

use ah_process_output::ReliableOutput;
use ah_rest_api_contract::link_map::{
    LinkSpan, LinkTarget, abs_line, hit_test_activity, hit_test_terminal,
};
use serde::Deserialize;
use std::path::PathBuf;
use std::process::Command;

#[derive(Debug, Deserialize)]
struct FixtureSpan {
    kind: u8,
    start: u32,
    end: u32,
    line: Option<u32>,
    #[serde(default)]
    anchor_byte: u64,
    targets: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FixtureQuery {
    mode: String,
    #[serde(default)]
    scroll_top: u32,
    #[serde(default)]
    screen_row: u32,
    #[serde(default)]
    col: u32,
    #[serde(default)]
    char: u32,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct ExpectedResult {
    hit: bool,
    targets: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Fixture {
    spans: Vec<FixtureSpan>,
    queries: Vec<FixtureQuery>,
    expected: Vec<ExpectedResult>,
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture_path() -> PathBuf {
    manifest_dir().join("tests/fixtures/hit_test_conformance.json")
}

fn build_spans(fixture: &Fixture) -> Vec<LinkSpan> {
    fixture
        .spans
        .iter()
        .map(|s| {
            let targets: Vec<LinkTarget> =
                s.targets.iter().map(|p| LinkTarget::new(p.clone(), true)).collect();
            if s.kind == ah_rest_api_contract::SPAN_TERMINAL {
                LinkSpan::terminal(s.line.unwrap_or(0), s.start, s.end, s.anchor_byte, targets)
            } else {
                LinkSpan::activity(s.start, s.end, targets)
            }
        })
        .collect()
}

/// Run the Rust hit-test over the fixture queries, returning per-query results.
fn run_rust(fixture: &Fixture, spans: &[LinkSpan]) -> Vec<ExpectedResult> {
    fixture
        .queries
        .iter()
        .map(|q| {
            let span = if q.mode == "terminal" {
                hit_test_terminal(spans, abs_line(q.scroll_top, q.screen_row), q.col)
            } else {
                hit_test_activity(spans, q.char)
            };
            match span {
                Some(s) => ExpectedResult {
                    hit: true,
                    targets: s.targets.iter().map(|t| t.path_str()).collect(),
                },
                None => ExpectedResult {
                    hit: false,
                    targets: Vec::new(),
                },
            }
        })
        .collect()
}

fn load_fixture() -> Fixture {
    let data = std::fs::read_to_string(fixture_path()).expect("read conformance fixture");
    serde_json::from_str(&data).expect("parse conformance fixture")
}

/// Each hit-test implementation returns the correct span (and all candidates)
/// for a cursor position across scroll offsets.
#[test]
fn test_shared_hit_test_span_under_cursor_across_scroll() {
    // A terminal span on absolute line 12, and a multi-candidate span on line 3.
    let spans = vec![
        LinkSpan::terminal(12, 5, 15, 40, vec![LinkTarget::new("src/foo.rs", true)]),
        LinkSpan::terminal(
            3,
            0,
            9,
            0,
            vec![
                LinkTarget::new("a/foo.rs", true),
                LinkTarget::new("b/foo.rs", true),
            ],
        ),
        LinkSpan::activity(4, 14, vec![LinkTarget::new("lib/bar.rs", true)]),
    ];

    // The same span is found under the cursor regardless of the scroll offset,
    // as long as scroll_top + screen_row lands on the span's absolute line.
    for (scroll_top, screen_row) in [(10u32, 2u32), (0, 12), (7, 5), (12, 0)] {
        let line = abs_line(scroll_top, screen_row);
        let hit = hit_test_terminal(&spans, line, 6).expect("span under cursor");
        assert_eq!(hit.targets.len(), 1);
        assert_eq!(hit.targets[0].path_str(), "src/foo.rs");
    }

    // A scroll offset that lands off the span misses.
    assert!(hit_test_terminal(&spans, abs_line(5, 2), 6).is_none());

    // Multi-candidate span reports ALL candidates, across scroll offsets.
    for (scroll_top, screen_row) in [(0u32, 3u32), (1, 2), (3, 0)] {
        let hit = hit_test_terminal(&spans, abs_line(scroll_top, screen_row), 3)
            .expect("multi-candidate span under cursor");
        let paths: Vec<String> = hit.targets.iter().map(|t| t.path_str()).collect();
        assert_eq!(paths, vec!["a/foo.rs".to_string(), "b/foo.rs".to_string()]);
    }

    // Activity spans hit-test by char position independent of terminal scroll.
    assert_eq!(
        hit_test_activity(&spans, 9).unwrap().targets[0].path_str(),
        "lib/bar.rs"
    );
    assert!(hit_test_activity(&spans, 14).is_none());
}

/// The cross-language conformance suite feeds shared fixtures to the Rust and
/// TypeScript hit-test implementations and asserts identical results.
///
/// This test genuinely runs BOTH languages: it evaluates the Rust hit-test
/// in-process AND shells out to Node (which type-strips and runs the real
/// `webui/shared/src/lib/hit-test.ts`) over the same fixture file, then asserts
/// the two result sets are identical to each other and to the fixture's
/// expected column.
#[test]
fn test_hit_test_rust_and_ts_conformance_agree() {
    let fixture = load_fixture();
    let spans = build_spans(&fixture);

    // Rust side.
    let rust_results = run_rust(&fixture, &spans);
    assert_eq!(
        rust_results, fixture.expected,
        "Rust hit-test must match the fixture's expected results"
    );

    // TypeScript side: run the real WebUI implementation via Node.
    let runner = manifest_dir().join("tests/hit_test_conformance_runner.mts");
    let output = Command::new("node")
        .arg(&runner)
        .arg(fixture_path())
        .reliable_output()
        .unwrap_or_else(|e| {
            panic!(
                "failed to spawn `node` for the TS conformance runner ({}): {e}",
                runner.display()
            )
        });
    assert!(
        output.status.success(),
        "TS conformance runner failed: status={:?}\nstdout={}\nstderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let ts_results: Vec<ExpectedResult> =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "parse TS runner output as JSON: {e}\nstdout={}",
                String::from_utf8_lossy(&output.stdout)
            )
        });

    assert_eq!(
        ts_results, fixture.expected,
        "TypeScript hit-test must match the fixture's expected results"
    );
    assert_eq!(
        ts_results, rust_results,
        "Rust and TypeScript hit-test implementations must agree exactly"
    );
}
