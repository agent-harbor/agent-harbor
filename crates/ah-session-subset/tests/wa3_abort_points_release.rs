// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3 `test_preparation_abort_points_absent_from_release_builds`.
//!
//! The preparer's abort points (`src/abort_points.rs`) exist only in builds
//! with debug assertions. This test judges real builds of the preparer crate:
//! `examples/abort_points_probe.rs`, a program linking `ah-session-subset` that
//! passes every stage's abort point and then prints `SURVIVED`, as built by
//! the nextest setup script `scripts/build-abort-points-probe-for-tests.sh`
//! in two configurations, each checked against the profile Cargo reports:
//!
//! - the release configuration (`release-check` profile: the release
//!   profile's `debug-assertions = false`, `opt-level = 3`, `cfg` and
//!   features, with LTO off; root `Cargo.toml`): the binary contains neither
//!   the hook nor the name of its control variable, and with the control set
//!   to every stage it survives;
//! - the test build (dev profile; vacuity guard and negative control): the
//!   same scan finds the control's name in it, and it dies with SIGABRT at
//!   the requested stage.
//!
//! No mocks: real Cargo builds of the crate and real processes.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use ah_process_output::ReliableOutput as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const CONTROL: &str = "AH_SESSION_VIEW_TEST_ABORT_AT";
/// `SIGABRT`, which `std::process::abort` raises (6 on every Unix this runs on).
const SIGABRT: i32 = 6;

/// The probe the setup script built and exported in `var`.
fn probe(var: &str) -> PathBuf {
    let path = std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "{var} is not set: this test runs the probe built by the nextest setup script \
             `build-abort-points-probe` (.config/nextest.toml). For a plain `cargo test`, run \
             `bash scripts/build-abort-points-probe-for-tests.sh` and export what it prints."
        )
    });
    assert!(
        path.is_file(),
        "{var} names {}, which is not a file",
        path.display()
    );
    path
}

/// Whether `binary`'s bytes contain `needle`.
fn contains(binary: &Path, needle: &str) -> bool {
    let bytes = std::fs::read(binary).unwrap();
    bytes.windows(needle.len()).any(|window| window == needle.as_bytes())
}

#[test]
fn test_preparation_abort_points_absent_from_release_builds() {
    // Kept in step with the crate's own list by the assertion below.
    let stages = ["cloned", "parked", "verified"];
    assert_eq!(ah_session_subset::abort_points::STAGES, stages);
    // The control's name, as the test build defines it: the scan looks for
    // exactly what the hook reads.
    #[cfg(debug_assertions)]
    assert_eq!(ah_session_subset::abort_points::ABORT_AT_ENV, CONTROL);

    let release = probe("AH_WA3_ABORT_PROBE_RELEASE");
    assert!(
        !contains(&release, CONTROL),
        "a release build of the preparer must not name the abort-point control: {}",
        release.display()
    );
    for stage in stages {
        let output = Command::new(&release).env(CONTROL, stage).reliable_output().unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("SURVIVED"),
            "release build stopped at {stage}: {:?}",
            output.status
        );
    }

    // Vacuity guard and negative control: the same scan finds the control in
    // the test build of the same program, which stops where asked.
    let dev = probe("AH_WA3_ABORT_PROBE_DEV");
    assert!(
        contains(&dev, CONTROL),
        "the scan must find the control in a test build: {}",
        dev.display()
    );
    for stage in stages {
        let output = Command::new(&dev).env(CONTROL, stage).reliable_output().unwrap();
        assert_eq!(
            output.status.signal(),
            Some(SIGABRT),
            "test build at {stage}: {:?}",
            output.status
        );
        assert!(!String::from_utf8_lossy(&output.stdout).contains("SURVIVED"));
    }
    let output = Command::new(&dev).reliable_output().unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("SURVIVED"),
        "no control: no abort ({:?})",
        output.status
    );
}
