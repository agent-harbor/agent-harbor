// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-test log files, as the repository's test guidelines require: each
//! test writes its full output to its own file and prints only the path on
//! failure.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

pub struct TestLog {
    pub path: PathBuf,
    file: File,
}

impl TestLog {
    pub fn new(test_name: &str) -> Self {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("repo root")
            .to_path_buf();
        let dir = root.join("target/test-logs/ah-reproos-protocol");
        fs::create_dir_all(&dir).expect("create log dir");
        // Unique per run, not just per process: the wall-clock stamp
        // separates runs that reuse a PID; the nonce keeps logs distinct
        // inside one process.
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "{test_name}-{}-{stamp}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("create test log {}: {e}", path.display()));
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
    }

    /// Appended to every assertion message, so a failure names the log.
    pub fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("full test log: {} ({size} bytes)", self.path.display())
    }
}
