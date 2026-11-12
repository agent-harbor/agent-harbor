// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `test_reproos_conformance_harness_passes_agent_v1`: the real ReproOS
//! conformance harness judges Agent Harbor's provider binary and passes it.
//!
//! The harness (`repro-agent-conformance`) is a reprobuild program: it runs
//! a real integration host with a fixture backend, starts the provider
//! binary as a separate process, plays the user at the consent surface,
//! and decides PASS or FAIL only from what the host recorded. Nothing is
//! mocked on either side.
//!
//! Opt-in, because the harness is built from another repository and is not
//! part of this workspace's toolchain. Run it with
//!
//! ```text
//! AH_REPROOS_CONFORMANCE_HARNESS=/path/to/repro-agent-conformance \
//!   just test-rust-package-focused ah-reproos-protocol \
//!   test_reproos_conformance_harness_passes_agent_v1
//! ```
//!
//! (build the harness in reprobuild with
//! `nim c -o:<out> apps/repro-agent-conformance/repro_agent_conformance.nim`).
//! Without the variable the test is skipped and recorded by
//! `ci-skip-tracker`, so the skip is visible rather than a silent pass.

mod support;

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::Command;

use ci_skip_tracker::skip_void;
use support::TestLog;

#[test]
fn test_reproos_conformance_harness_passes_agent_v1() {
    let Some(harness) = std::env::var_os("AH_REPROOS_CONFORMANCE_HARNESS").map(PathBuf::from)
    else {
        skip_void!("set AH_REPROOS_CONFORMANCE_HARNESS to the repro-agent-conformance binary");
    };
    let mut log = TestLog::new("test_reproos_conformance_harness_passes_agent_v1");
    let provider = env!("CARGO_BIN_EXE_ah-reproos-conformance-provider");
    log.line(format!("harness={} provider={provider}", harness.display()));
    // The harness puts its sockets under the working directory; keep that
    // path short (Unix socket paths are bounded) and private to this run.
    let work = tempfile_dir();
    let out = Command::new(&harness)
        .arg("--")
        .arg(provider)
        .current_dir(&work)
        .reliable_output()
        .unwrap_or_else(|e| panic!("run {}: {e}; {}", harness.display(), log.hint()));
    let stdout = String::from_utf8_lossy(&out.stdout);
    log.line(format!("status={:?}", out.status));
    log.line(stdout.as_ref());
    log.line(String::from_utf8_lossy(&out.stderr).as_ref());
    let _ = std::fs::remove_dir_all(&work);
    assert!(
        out.status.success() && stdout.lines().any(|l| l == "PASS agent-v1"),
        "harness did not pass the provider; {}",
        log.hint()
    );
}

fn tempfile_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ahrc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create harness work directory");
    dir
}
