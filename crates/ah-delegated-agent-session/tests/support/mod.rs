// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-log plumbing shared by the integration tests that run real
//! native sandboxes (`sandbox_boundary_integration.rs`,
//! `native_session_restart_integration.rs`).
//!
//! Each test writes its full output (every sandboxed command's status,
//! stdout and stderr) to a unique log under
//! `target/test-logs/ah-delegated-agent-session/`; a failed assertion
//! names that file and its size instead of dumping the output inline.

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_delegated_agent_session::SandboxOutput;

/// A per-test log file; assertion failures name it.
pub struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    /// Create `<test_name>-<unique token>.log`; never reuses a file.
    pub fn new(test_name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-delegated-agent-session");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let path = directory.join(format!("{test_name}-{}.log", unique_token()));
        let file = std::fs::File::options()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create unique test log");
        Self { file, path }
    }

    /// Append a line.
    pub fn note(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    /// Append everything a sandboxed command reported.
    pub fn record(&mut self, label: &str, output: &SandboxOutput) {
        self.note(format!(
            "== {label}\nstatus={:?} timed_out={}\n-- stdout\n{}\n-- stderr\n{}",
            output.status,
            output.timed_out,
            output.stdout_lossy(),
            output.stderr_lossy()
        ));
    }

    /// Where the full output is, for a failure message.
    pub fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        format!("full output in {} ({size} bytes)", self.path.display())
    }
}

/// Assert, pointing at the test log on failure.
macro_rules! check {
    ($log:expr, $cond:expr, $($fmt:tt)+) => {
        if !$cond {
            panic!("{}; {}", format!($($fmt)+), $log.hint());
        }
    };
}

/// A token unique to this process and moment, for log and marker names.
pub fn unique_token() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
    )
}
