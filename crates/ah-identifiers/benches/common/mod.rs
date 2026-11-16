// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by the asserting benchmarks: timing and the per-test log.
//!
//! Timing takes the **best** of several runs. Interference from other
//! processes (nextest runs tests in parallel, CI hosts are shared) only ever
//! adds time, so the minimum is the run closest to the code's own cost and
//! the most stable statistic to assert on.

#![allow(dead_code)] // each bench uses a subset

use std::fmt::Display;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The best wall time of `runs` calls of `f`.
pub fn best_of(runs: usize, mut f: impl FnMut()) -> Duration {
    let mut best = Duration::MAX;
    for _ in 0..runs {
        let start = Instant::now();
        f();
        best = best.min(start.elapsed());
    }
    best
}

/// A log file unique to one test run (`AGENTS.md`, "Test writing
/// guidelines": full output in a file, minimal output on success).
pub struct BenchLog {
    path: PathBuf,
    file: File,
}

impl BenchLog {
    /// Create `<CARGO_TARGET_TMPDIR>/<test>-<pid>-<nanos>.log`.
    pub fn create(test: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).unwrap_or_else(|e| panic!("create {}: {e}", path.display()));
        Self { path, file }
    }

    /// Append one line.
    pub fn line(&mut self, text: impl Display) {
        writeln!(self.file, "{text}")
            .unwrap_or_else(|e| panic!("write {}: {e}", self.path.display()));
    }

    /// Where the log is, with its size, for a failure message.
    pub fn describe(&mut self) -> String {
        let _ = self.file.flush();
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

/// Nanoseconds as a short human string.
pub fn fmt_ns(ns: f64) -> String {
    if ns >= 1e6 {
        format!("{:.2} ms", ns / 1e6)
    } else if ns >= 1e3 {
        format!("{:.1} µs", ns / 1e3)
    } else {
        format!("{ns:.1} ns")
    }
}
