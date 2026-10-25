// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::Write;
use std::path::PathBuf;
use std::process::Output;

/// Persistent full-output log that stays quiet unless its test fails.
pub struct FailureLog {
    file: std::fs::File,
    path: PathBuf,
}

impl FailureLog {
    pub fn new(suite: &str, name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs").join(suite);
        std::fs::create_dir_all(&dir).expect("create integration-test log directory");
        let named = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&dir)
            .expect("create unique integration-test log");
        let (file, path) = named.keep().expect("persist integration-test log");
        Self { file, path }
    }

    /// Included into several test binaries through `#[path]`, each using a
    /// different subset, so an unused one here is the module being shared
    /// rather than dead code -- in `notification_drain_endpoint` the only
    /// callers are its `#[cfg(target_os = "linux")]` tests.
    #[allow(dead_code)]
    pub fn output(&mut self, label: &str, output: &Output) {
        writeln!(
            self.file,
            "[{label}] status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .expect("write integration-test log");
        self.file.flush().expect("flush integration-test log");
    }

    /// Where the log is, for a failure reported as an error rather than a
    /// panic (which [`Drop`] does not see).
    #[allow(dead_code)] // not every suite that includes this module uses it
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// A free-form line: what a test measured that is not a process's output.
    #[allow(dead_code)] // not every suite that includes this module uses it
    pub fn note(&mut self, text: &str) {
        writeln!(self.file, "[note] {text}\n").expect("write integration-test log");
        self.file.flush().expect("flush integration-test log");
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
