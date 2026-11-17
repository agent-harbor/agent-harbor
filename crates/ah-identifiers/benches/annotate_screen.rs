// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLK-AREQ5: scanning a full screen is cheap enough to do on every change.
//!
//! `bench_annotate_full_screen_within_budget` annotates a full 200x60 screen
//! of realistic agent output (`fixtures::realistic_screen`) line by line with
//! the one annotation routine, against a registry of the realistic full size
//! (100 000 paths, 10 000 milestone, issue and requirement ids, 1 000 000
//! commits, 10 000 sessions), and fails when the best of [`RUNS`] scans
//! exceeds [`FULL_SCREEN_BUDGET`], the soft budget recorded in CLK-AREQ5 of
//! `specs/Clickable-Identifiers.md`.
//!
//! Vacuity guards: the screen must yield marks of every kind, and none of its
//! near-misses (`deadbeef`, `M99`, `CLK-AREQ99`, a missing path, a scheme
//! inside a word, an unknown handle) may be marked, so the budget is met by
//! doing the real work.
//!
//! Run:
//!
//! ```text
//! just test-rust-package ah-identifiers          # with the crate's other tests
//! just test-rust-package-focused ah-identifiers --bench annotate_screen
//! scripts/run-test-suite.sh cargo nextest run -p ah-identifiers \
//!     --cargo-profile release --profile single --bench annotate_screen   # optimized
//! ```
//!
//! The measurement is written to a log under `CARGO_TARGET_TMPDIR`, named in
//! the failure message.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use ah_identifiers::fixtures::{self, RegistrySizes, realistic_screen};
use ah_identifiers::{Kind, LookupContext, Mark, Scratch, annotate_line};
use common::{BenchLog, best_of, fmt_ns};

/// The soft budget for annotating a full 200x60 screen against the
/// full-size registry (CLK-AREQ5, set by measurement: see the spec).
const FULL_SCREEN_BUDGET: Duration = Duration::from_millis(1);

const COLS: usize = 200;
const ROWS: usize = 60;
const SEED: u64 = 0xC1C1;
const RUNS: usize = 50;

/// Texts on the fixture screen that look like identifiers and are not.
const NEAR_MISSES: &[&str] = &[
    "deadbeef",
    "cafe1234",
    "0123456789abcdef",
    "M99",
    "CLK-AREQ99",
    "src/missing/file.rs",
    "missing.rs:12",
    "2026-01-01-no-such-issue",
    "nixos-ci-bare-004:no-such-session",
    "@nobody",
    "localhost:3000",
];

fn annotate_screen(
    registry: &ah_identifiers::Registry,
    lines: &[String],
    scratch: &mut Scratch,
    marks: &mut [Vec<Mark>],
) {
    let ctx = LookupContext::default();
    for (line, out) in lines.iter().zip(marks.iter_mut()) {
        out.clear();
        annotate_line(registry, &ctx, line, scratch, out);
    }
}

#[test]
fn bench_annotate_full_screen_within_budget() {
    let mut log = BenchLog::create("bench_annotate_full_screen_within_budget");
    let (lines, ids) = realistic_screen(COLS, ROWS, SEED);
    assert_eq!(lines.len(), ROWS);
    assert!(lines.iter().all(|l| l.chars().count() <= COLS));
    let chars: usize = lines.iter().map(|l| l.chars().count()).sum();

    let sizes = RegistrySizes::FULL;
    let registry = fixtures::build_registry(sizes, &ids, SEED);
    log.line(format!(
        "registry: {} files, {} docs, {} commits, {} sessions; screen {COLS}x{ROWS}, {chars} chars",
        sizes.files, sizes.docs, sizes.commits, sizes.sessions
    ));

    let mut scratch = Scratch::default();
    let mut marks: Vec<Vec<Mark>> = vec![Vec::new(); lines.len()];
    annotate_screen(&registry, &lines, &mut scratch, &mut marks);

    // Vacuity guards.
    let mut kinds = BTreeSet::new();
    let mut marked_texts = Vec::new();
    for (line, line_marks) in lines.iter().zip(&marks) {
        let line_chars: Vec<char> = line.chars().collect();
        for mark in line_marks {
            kinds.insert(mark.kind);
            marked_texts
                .push(line_chars[mark.char_start..mark.char_end].iter().collect::<String>());
        }
    }
    log.line(format!("{} marks, kinds {kinds:?}", marked_texts.len()));
    assert_eq!(
        kinds.len(),
        Kind::ALL.len(),
        "kinds marked: {kinds:?}; {}",
        log.describe()
    );
    for near_miss in NEAR_MISSES {
        assert!(
            !marked_texts.iter().any(|t| t == near_miss),
            "near-miss {near_miss:?} was marked; {}",
            log.describe()
        );
    }
    assert!(
        lines.iter().any(|l| NEAR_MISSES.iter().any(|n| l.contains(n))),
        "the screen holds no near-miss, so the negative check proves nothing; {}",
        log.describe()
    );

    let best = best_of(RUNS, || {
        annotate_screen(
            &registry,
            std::hint::black_box(&lines),
            &mut scratch,
            &mut marks,
        );
    });
    log.line(format!(
        "full screen: best of {RUNS} = {} ({} per row, {} per char); budget {}",
        fmt_ns(best.as_nanos() as f64),
        fmt_ns(best.as_nanos() as f64 / ROWS as f64),
        fmt_ns(best.as_nanos() as f64 / chars as f64),
        fmt_ns(FULL_SCREEN_BUDGET.as_nanos() as f64)
    ));
    assert!(
        best <= FULL_SCREEN_BUDGET,
        "annotating a {COLS}x{ROWS} screen took {} (best of {RUNS}), over the CLK-AREQ5 budget of {}; {}",
        fmt_ns(best.as_nanos() as f64),
        fmt_ns(FULL_SCREEN_BUDGET.as_nanos() as f64),
        log.describe()
    );
}
