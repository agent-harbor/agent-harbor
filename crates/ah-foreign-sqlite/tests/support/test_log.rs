// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-test log file: every test writes its full output to a unique file and
//! prints nothing on success; on failure the path and size are printed so the
//! log can be opened without flooding the console.

#![allow(dead_code)]

use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};

pub struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-foreign-sqlite-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log file");
        Self { path, file }
    }

    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }

    /// Directory the log lives in, for tests that want to drop large sidecar
    /// artifacts (schema snapshots, for example) next to it.
    pub fn dir(&self) -> &Path {
        self.path.parent().expect("test log has a parent directory")
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}
