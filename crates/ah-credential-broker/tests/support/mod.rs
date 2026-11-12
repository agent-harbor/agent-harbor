// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared harness for the two TPWI M18 tests whose subject is the **operating
//! system**: `t_broker_not_colocated_with_agent` and
//! `t_credential_sentinel_never_escapes_broker`.
//!
//! # Most of this moved into the library (TPWI M20)
//!
//! The capability detection, the two uids, the runtime sentinel, the `KEY=VALUE`
//! parsing and the traversable-scratch rule now live in
//! [`ah_credential_broker::uid_isolation`], because M20's named test needs the same
//! harness from **`llm-api-proxy`** — and a second copy of a capability probe is a
//! second thing that can drift from the probe binary it is supposed to drive. See
//! that module for the `unshare -U --map-users=auto` mechanism, for why
//! `std::env::temp_dir()` is the wrong base, and for why no Rust process in this
//! harness ever calls `unshare` itself.
//!
//! What stays here is what cannot move: the `env!("CARGO_BIN_EXE_…")` lookup of the
//! probe binary (resolvable only inside this package's own test targets), the
//! `ci_skip_tracker` skip recording (a dev-dependency), and the per-test log file.

// Unix only, like the two test targets that `mod` this in: it imports
// `ah_credential_broker::REQUIRE_UID_ISOLATION_ENV`, which exists only on unix because
// the library is `#![cfg(unix)]`, and it drives the unix-only isolation probe binary
// through `unshare -U` (a Linux user namespace).
#![cfg(unix)]
#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

use ah_credential_broker::REQUIRE_UID_ISOLATION_ENV;
use ah_credential_broker::uid_isolation::{
    MissingCapability, UNSHARE_ARGS, fresh_sentinel, traversable_temp_base,
    uid_isolation_capability,
};

pub use ah_credential_broker::uid_isolation::{AGENT_UID, BROKER_UID, ProbeReport};

/// The capability, or a recorded skip — **or a panic** when the require-gate is set.
///
/// The three outcomes are deliberately not two: a skip that cannot be turned into a
/// failure is a gate that silently disappears, and a hard failure everywhere makes the
/// suite unrunnable on a developer's macOS laptop. The gate variable is what lets CI
/// have the strict behaviour and a laptop have the honest one.
pub fn require_uid_isolation(test: &str) -> Option<PathBuf> {
    match uid_isolation_capability() {
        Ok(unshare) => Some(unshare),
        Err(MissingCapability { reason }) => {
            if std::env::var(REQUIRE_UID_ISOLATION_ENV).as_deref() == Ok("1") {
                panic!("{REQUIRE_UID_ISOLATION_ENV}=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, &reason);
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!(
                    "SKIP {test}: {reason}\n  set {REQUIRE_UID_ISOLATION_ENV}=1 (or run \
                     `just test-tpwi-m18-credential-isolation`) to make this a failure."
                );
            }
            None
        }
    }
}

/// Run the two-UID probe once and parse its observations.
///
/// The sentinel is generated here rather than passed in, so no caller can accidentally
/// hand it a value that is compiled into a binary — see
/// [`ah_credential_broker::uid_isolation::fresh_sentinel`].
pub fn run_probe(unshare: &std::path::Path) -> ProbeReport {
    let sentinel = fresh_sentinel("m18");
    let sentinel = sentinel.as_str();
    let scratch = traversable_scratch();
    let probe_bin = env!("CARGO_BIN_EXE_ah-credential-broker-isolation-probe");
    let out = Command::new(unshare)
        .args(UNSHARE_ARGS)
        .arg(probe_bin)
        .arg("orchestrate")
        .arg("--scratch")
        .arg(scratch.path())
        .arg("--sentinel")
        .arg(sentinel)
        .arg("--broker-uid")
        .arg(BROKER_UID.to_string())
        .arg("--agent-uid")
        .arg(AGENT_UID.to_string())
        .reliable_output()
        .expect("run the isolation probe");
    ProbeReport::parse(&out, sentinel)
}

/// A scratch directory on a path **every uid can traverse**.
///
/// See [`ah_credential_broker::uid_isolation::traversable_temp_base`] for why this
/// cannot be `tempfile::tempdir()`: `Command::uid()` calls `setuid` before `exec`,
/// and this repository's harness points `TMPDIR` at a mode-0700 directory under
/// `$HOME`.
pub fn traversable_scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ah-m18-probe-")
        .tempdir_in(traversable_temp_base())
        .expect("probe scratch dir on a traversable path")
}

/// Per-test log file (AGENTS.md: every test writes a unique log; on failure the path
/// and size are printed rather than the contents).
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    /// Create the log for `test`.
    pub fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-m18-broker-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    /// Append a line.
    pub fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// Append a whole probe report.
    pub fn report(&mut self, report: &ProbeReport) {
        self.line(format!("probe exit {}", report.exit));
        self.line("--- probe stdout ---");
        self.line(&report.stdout);
        self.line("--- probe stderr ---");
        self.line(&report.stderr);
    }

    /// Print the path and size, never the contents.
    pub fn announce(&self) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}
