// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared helpers for this crate's tests: a per-test log file, and spawning
//! the `ah-hang-diag-fixtures` binaries in their stuck state.
//!
//! Fixture binaries are built by `just build-rust-test-binaries` (which
//! `just test-rust-package` runs first). A missing binary **fails** the test
//! with the build hint — a hang classifier test that silently skipped would
//! pass having checked nothing.

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use ah_hang_diag_fixtures::{FixtureCommand, FixtureProcess, FixtureStdin};

/// How long a fixture may take to reach its stuck state.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a `sample(1)` run may take in a test, where production's L2
/// allows it 3 s.
///
/// CAREFUL: the reason for the difference, and the run that paid for it, are
/// in `engine::tests_macos`'s `TEST_L2_BUDGET`. In short: `sample` spends one
/// second sampling and the rest symbolicating, and on a Mac carrying 14 CI
/// runners the rest is unbounded. A test that wants to see a real sample has
/// to wait for one; a test that cannot get one must say so rather than fail
/// opaquely, which is why every caller below also handles
/// [`SampleToolError::Timeout`].
///
/// [`SampleToolError::Timeout`]: crate::stack::macos::SampleToolError::Timeout
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const SAMPLE_BUDGET: Duration = Duration::from_secs(30);

/// Per-test log file; its path and size are named in assertion messages.
pub(crate) struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    pub(crate) fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-hang-diag-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    pub(crate) fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// Spawn `name` with `stdin` and wait until it is stuck; panics (fails the
/// test) when the binary is missing or never becomes ready.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn fixture(name: &str, stdin: FixtureStdin) -> FixtureProcess {
    FixtureCommand::new(name)
        .stdin(stdin)
        .spawn_ready(READY_TIMEOUT)
        .unwrap_or_else(|error| panic!("fixture {name}: {error}"))
}
