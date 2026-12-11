// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared support of the plain Git adapter's behaviour tests
//! (`membership_and_configuration_rules.rs`, `git_operations_and_adapter.rs`):
//! the per-test log the repository's test guidelines ask for (`AGENTS.md`
//! § "Test writing guidelines").

use std::io::Write as _;
use std::path::PathBuf;

/// A per-test log under the target directory: everything a test wants to say
/// goes here, and its path and size are printed only when the test fails.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// The log of test `name`, in the directory of `suite`. The process ID
    /// keeps the runs of one test apart.
    pub fn new(suite: &str, name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join(suite);
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    /// Append one line.
    pub fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}
