// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Measurement (not a test): what the annotation stage of
//! `specs/Clickable-Identifiers.md` costs on the recorder, relative to the
//! work the recorder already does per PTY chunk.
//!
//! The recorder feeds every PTY chunk to its vt100 model
//! (`TerminalState::process_data`). The stage adds, after each chunk: reading
//! the visible rows, finding the rows that changed, joining soft-wrapped rows
//! into logical lines, and annotating the changed logical lines against the
//! registry (`ah_identifiers::annotate_line`). It also annotates the text of
//! each outgoing session event. This program measures each part on three PTY
//! workloads built from realistic agent output (`ah_identifiers::fixtures`)
//! against a registry of the realistic full size (100 000 paths, 10 000
//! milestone, issue and requirement ids, 1 000 000 commits, 10 000 sessions):
//!
//! - `scroll`: 4 KiB chunks of colored line output that scroll the screen,
//!   as a line-mode agent or a build log produces;
//! - `redraw`: small chunks that rewrite one to three rows in place with
//!   cursor addressing, as a full-screen TUI's spinner and status rows do;
//! - `repaint`: one chunk that clears and repaints all rows, as a TUI does
//!   on a view switch.
//!
//! Each workload runs twice: annotating every changed logical line, and
//! (`+linecache`) skipping a line whose exact text was already annotated,
//! which is what keying marks by line text allows (a scrolled line keeps its
//! text, so its marks are already known).
//!
//! The numbers recorded in the spec's "Measurements" section come from:
//!
//! ```text
//! cargo bench -p ah-recorder --bench annotation_cost
//! ```
//!
//! It asserts nothing about time (the asserting benchmarks of CLK-AREQ5 are
//! in `crates/ah-identifiers/benches/`); it only checks that each workload
//! changed rows and produced marks, so the numbers are not of an idle stage.

use std::collections::HashSet;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use ah_identifiers::fixtures::{self, RegistrySizes, realistic_screen};
use ah_identifiers::{LookupContext, Mark, Registry, Scratch, annotate_line};
use ah_recorder::TerminalState;

const COLS: u16 = 200;
const ROWS: u16 = 60;
const SEED: u64 = 0xC1C1;
/// Passes over each workload; the best pass is reported.
const PASSES: usize = 15;

/// The stage's state between chunks: the text of each visible row as last
/// annotated.
struct Stage {
    rows: Vec<String>,
    scratch: Scratch,
    marks: Vec<Mark>,
    /// Logical-line texts already annotated (in this registry generation),
    /// when the stage keys marks by line text: a line that only moved
    /// (scrolled) is not annotated again. `None` measures the stage without
    /// it.
    annotated: Option<HashSet<String>>,
}

/// Time spent per part of one pass over a workload.
#[derive(Default, Clone, Copy)]
struct Cost {
    process: Duration,
    detect: Duration,
    annotate: Duration,
    /// Logical lines annotated (changed and, with the cache, new).
    annotated_lines: usize,
    chunks: usize,
    bytes: usize,
    changed_lines: usize,
    marks: usize,
}

impl Stage {
    fn new(cache: bool) -> Self {
        Stage {
            rows: vec![String::new(); ROWS as usize],
            scratch: Scratch::default(),
            marks: Vec::new(),
            annotated: cache.then(HashSet::new),
        }
    }

    /// Find the changed visible rows, join each into its logical line, and
    /// annotate those lines. Returns (changed logical lines, marks) and adds
    /// the time of the two phases to `cost`.
    fn after_chunk(&mut self, terminal: &TerminalState, registry: &Registry, cost: &mut Cost) {
        let start = Instant::now();
        let screen = terminal.parser().screen();
        let mut changed: Vec<usize> = Vec::new();
        for (index, text) in screen.rows(0, COLS).enumerate() {
            if self.rows[index] != text {
                self.rows[index] = text;
                changed.push(index);
            }
        }
        // Logical lines: a changed row belongs to the line that starts at the
        // first row above it that the row before does not wrap into.
        let mut lines: Vec<String> = Vec::new();
        let mut last_start = usize::MAX;
        for &row in &changed {
            let mut first = row;
            while first > 0 && screen.row_wrapped(first as u16 - 1) {
                first -= 1;
            }
            if first == last_start {
                continue;
            }
            last_start = first;
            let mut line = self.rows[first].clone();
            let mut r = first;
            while screen.row_wrapped(r as u16) && r + 1 < ROWS as usize {
                r += 1;
                line.push_str(&self.rows[r]);
            }
            lines.push(line);
        }
        cost.detect += start.elapsed();

        let start = Instant::now();
        let ctx = LookupContext::default();
        cost.changed_lines += lines.len();
        for line in lines {
            if let Some(annotated) = self.annotated.as_mut() {
                if annotated.contains(&line) {
                    continue;
                }
                self.marks.clear();
                annotate_line(registry, &ctx, &line, &mut self.scratch, &mut self.marks);
                annotated.insert(line);
            } else {
                self.marks.clear();
                annotate_line(registry, &ctx, &line, &mut self.scratch, &mut self.marks);
            }
            cost.marks += self.marks.len();
            cost.annotated_lines += 1;
        }
        cost.annotate += start.elapsed();
    }
}

fn sgr_line(text: &str, n: usize) -> String {
    // Color the leading glyph and one word, as agents do.
    let color = [31, 32, 33, 34, 35, 36][n % 6];
    match text.split_once(' ') {
        Some((head, rest)) => format!("\x1b[1;{color}m{head}\x1b[0m {rest}\r\n"),
        None => format!("{text}\r\n"),
    }
}

/// `scroll`: the screen's lines over and over as colored output, cut into
/// 4 KiB chunks (cuts may fall inside a line or an escape sequence, as PTY
/// reads do).
fn scroll_workload(lines: &[String]) -> Vec<Vec<u8>> {
    let mut stream = Vec::new();
    for pass in 0..8 {
        for (n, line) in lines.iter().enumerate() {
            stream.extend_from_slice(sgr_line(line, n + pass).as_bytes());
        }
    }
    stream.chunks(4096).map(<[u8]>::to_vec).collect()
}

/// `redraw`: after a first full paint, chunks that rewrite one to three rows
/// in place (`CSI row;1H`, `CSI 2K`, text).
fn redraw_workload(lines: &[String]) -> Vec<Vec<u8>> {
    let mut rng = fixtures::Rng::new(SEED);
    let mut chunks = vec![repaint(lines)];
    for _ in 0..400 {
        let mut chunk = String::new();
        for _ in 0..=rng.below(3) {
            let row = rng.below(ROWS as usize);
            let text = rng.pick(lines);
            chunk.push_str(&format!("\x1b[{};1H\x1b[2K{text}", row + 1));
        }
        chunks.push(chunk.into_bytes());
    }
    chunks
}

/// A full clear and repaint of every row.
fn repaint(lines: &[String]) -> Vec<u8> {
    let mut chunk = String::from("\x1b[H\x1b[2J");
    for (row, text) in lines.iter().enumerate() {
        chunk.push_str(&format!("\x1b[{};1H{text}", row + 1));
    }
    chunk.into_bytes()
}

/// `repaint`: full repaints alternating between two screens, so every row
/// changes on every chunk.
fn repaint_workload(a: &[String], b: &[String]) -> Vec<Vec<u8>> {
    (0..40).map(|i| repaint(if i % 2 == 0 { a } else { b })).collect()
}

/// The best of [`PASSES`] passes over `chunks`, each on a fresh terminal.
fn run(chunks: &[Vec<u8>], registry: &Registry, cache: bool) -> Cost {
    let mut best: Option<Cost> = None;
    for _ in 0..PASSES {
        let mut terminal = TerminalState::new(ROWS, COLS);
        let mut stage = Stage::new(cache);
        let mut cost = Cost::default();
        for chunk in chunks {
            let start = Instant::now();
            terminal.process_data(chunk);
            cost.process += start.elapsed();
            stage.after_chunk(&terminal, registry, &mut cost);
            cost.chunks += 1;
            cost.bytes += chunk.len();
        }
        let total = |c: &Cost| c.process + c.detect + c.annotate;
        if best.as_ref().is_none_or(|b| total(&cost) < total(b)) {
            best = Some(cost);
        }
    }
    best.expect("PASSES > 0")
}

fn per(d: Duration, n: usize) -> String {
    let ns = d.as_nanos() as f64 / n.max(1) as f64;
    if ns >= 1e3 {
        format!("{:.1} µs", ns / 1e3)
    } else {
        format!("{ns:.0} ns")
    }
}

/// Prints the measurements to stdout. Output goes through a locked handle and
/// `writeln!`, so a closed or failing stdout ends the program with an error
/// instead of a panic (`specs/Logging-Guidelines.md`).
fn main() -> io::Result<()> {
    // `cargo bench` passes `--bench`; nothing else is accepted.
    if std::env::args().skip(1).any(|a| a != "--bench") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: cargo bench -p ah-recorder --bench annotation_cost",
        ));
    }
    let mut out = io::stdout().lock();
    let (lines, ids) = realistic_screen(COLS as usize, ROWS as usize, SEED);
    let (other, _) = realistic_screen(COLS as usize, ROWS as usize, SEED + 1);
    let registry = fixtures::build_registry(RegistrySizes::FULL, &ids, SEED);
    writeln!(
        out,
        "registry: {:?}; screen {COLS}x{ROWS}",
        RegistrySizes::FULL
    )?;
    writeln!(
        out,
        "{:<14} {:>6} {:>8} {:>11} {:>11} {:>12} {:>11} {:>9} {:>9}",
        "workload",
        "chunks",
        "bytes/ch",
        "process/ch",
        "detect/ch",
        "annotate/ch",
        "annot/line",
        "chg/ch",
        "annot/ch"
    )?;
    let workloads = [
        ("scroll", scroll_workload(&lines)),
        ("redraw", redraw_workload(&lines)),
        ("repaint", repaint_workload(&lines, &other)),
    ];
    for (name, chunks) in &workloads {
        for cache in [false, true] {
            let cost = run(chunks, &registry, cache);
            assert!(
                cost.changed_lines > 0 && cost.marks > 0,
                "{name}: the stage did no work"
            );
            let label = format!("{name}{}", if cache { "+linecache" } else { "" });
            writeln!(
                out,
                "{:<14} {:>6} {:>8} {:>11} {:>11} {:>12} {:>11} {:>9.1} {:>9.1}",
                label,
                cost.chunks,
                cost.bytes / cost.chunks,
                per(cost.process, cost.chunks),
                per(cost.detect, cost.chunks),
                per(cost.annotate, cost.chunks),
                per(cost.annotate, cost.annotated_lines),
                cost.changed_lines as f64 / cost.chunks as f64,
                cost.annotated_lines as f64 / cost.chunks as f64,
            )?;
        }
    }

    // Event text: a thought of ~2 KiB and a tool result of ~8 KiB, built from
    // the same realistic output, annotated as one text each.
    let thought: String = lines.iter().take(12).map(String::as_str).collect::<Vec<_>>().join(" ");
    let tool_result: String =
        lines.iter().take(48).map(String::as_str).collect::<Vec<_>>().join("\n");
    let ctx = LookupContext::default();
    let mut scratch = Scratch::default();
    let mut marks = Vec::new();
    for (name, text) in [("thought", &thought), ("tool result", &tool_result)] {
        let mut best = Duration::MAX;
        for _ in 0..200 {
            marks.clear();
            let start = Instant::now();
            // Event text is annotated line by line, like the grid.
            for line in text.lines() {
                annotate_line(&registry, &ctx, line, &mut scratch, &mut marks);
            }
            best = best.min(start.elapsed());
        }
        assert!(!marks.is_empty(), "{name}: no marks");
        writeln!(
            out,
            "event {name:<11}: {} bytes, {} marks, {} per event",
            text.len(),
            marks.len(),
            per(best, 1)
        )?;
    }
    Ok(())
}
