// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::fmt::Arguments;
use std::io::Write;
use std::path::PathBuf;

/// Persistent full-output log that stays quiet unless its test fails.
pub struct FailureLog {
    file: std::fs::File,
    path: PathBuf,
}

impl FailureLog {
    pub fn new(suite: &str, name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs").join(suite);
        std::fs::create_dir_all(&directory)
            .expect("create scheduler integration-test log directory");
        let named = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&directory)
            .expect("create unique scheduler integration-test log");
        let (file, path) = named.keep().expect("persist scheduler integration-test log");
        Self { file, path }
    }

    pub fn record(&mut self, args: Arguments<'_>) {
        self.file.write_fmt(args).expect("write scheduler integration-test log");
        self.file
            .write_all(b"\n")
            .expect("terminate scheduler integration-test log line");
        self.file.flush().expect("flush scheduler integration-test log");
    }
}

impl Drop for FailureLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}
