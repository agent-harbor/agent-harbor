// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A per-test log file (the repository's test-writing guidelines: each test
//! creates a unique log file with its full output, prints almost nothing when
//! it passes, and names the file and its size when it fails).

use std::io::Write as _;
use std::path::PathBuf;

/// The unique log file of one test.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// Create the log of test `name` under the system temp directory.
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-llm-cost-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{name}-{}-{nanos}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    /// Append a line.
    pub fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    // Test code may print the path of its log when the test panics (Logging
    // Guidelines: the log is the only record of a failing test).
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}
