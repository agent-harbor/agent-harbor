// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A unique log file per test under the Cargo target directory. A test
//! records what it did there; when it fails, the path and size are printed so
//! the full output can be opened without flooding the console.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

/// One test's log.
pub struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    /// A new log for the test `name`.
    pub fn new(name: &str) -> Self {
        let root = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
            .join("test-logs/ah-rest-server");
        std::fs::create_dir_all(&root).expect("create the test log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&root)
            .expect("create a unique test log")
            .keep()
            .expect("keep the test log");
        Self { path, file }
    }

    /// Append one line.
    pub fn record(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}
