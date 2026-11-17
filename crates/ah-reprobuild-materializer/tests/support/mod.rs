// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test support of the WA2b adapter tests: the per-test log. The fixture
//! workspace is `ah_repo::test_helpers::reprobuild::ReprobuildWorkspace`,
//! shared with the server's workspace feed test.

use std::path::{Path, PathBuf};

/// A per-test log under the target directory, named on failure only.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        use std::io::Write as _;
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa2b");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let mut file = std::fs::File::create(&path).expect("log file");
        let _ = writeln!(file, "{name}");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}
