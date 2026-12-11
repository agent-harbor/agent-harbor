// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helpers shared by the contract modules.

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A unique per-test log file under
/// `target/test-logs/ah-starting-point-contracts/`.
///
/// Tests that drive a lifecycle record what they observed here instead of
/// printing it. On failure, `Drop` prints only the log's path and size, so
/// the console stays small while the full record stays on disk.
pub struct ContractLog {
    path: PathBuf,
    file: std::fs::File,
}

impl ContractLog {
    /// Create the log for the test named `name`; the file name also carries
    /// a unique suffix, so parallel and repeated runs never share a file.
    pub fn new(name: &str) -> Self {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-starting-point-contracts");
        std::fs::create_dir_all(&directory).expect("create contract test log directory");
        let path = directory.join(format!(
            "{name}-{}.log",
            ah_fs_snapshots_traits::generate_unique_id()
        ));
        let file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create unique contract test log");
        let mut log = Self { path, file };
        log.record(format!("test={name}"));
        log
    }

    /// Append one line to the log and flush it, so the record survives a
    /// panic later in the test.
    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write contract test log");
        self.file.flush().expect("flush contract test log");
    }
}

impl Drop for ContractLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}
