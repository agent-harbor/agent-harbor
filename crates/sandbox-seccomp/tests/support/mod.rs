// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by this crate's kernel-enforcement tests
//! (`deny_risky_filter_enforcement.rs`, `dynamic_filter_enforcement.rs`).
//!
//! Each test writes its full output to a unique log under
//! `target/test-logs/sandbox-seccomp/` and names only that file (with its
//! size) when an assertion fails, so a failure does not flood the console.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// A per-test log file. Assertion failures name it instead of dumping output.
pub struct TestLog {
    /// The open log. A test may hand a clone of it to a child process as
    /// that process's output.
    pub file: File,
    path: PathBuf,
}

impl TestLog {
    /// Creates `target/test-logs/sandbox-seccomp/<test_name>-<pid>-<ns>.log`.
    pub fn new(test_name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox-seccomp");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = directory.join(format!(
            "{test_name}-{}-{timestamp}.log",
            std::process::id()
        ));
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    /// Appends one line to the log and flushes it.
    pub fn note(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    /// Names the log and its size, for an assertion message.
    pub fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}
