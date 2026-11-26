// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP3 `test_new_abort_points_absent_from_release_builds`.
//!
//! Extends WA3's release-build guard (`tests/wa3_abort_points_release.rs`) to
//! the abort points the preparation of a named starting point adds
//! (`ah_session_subset::abort_points::PREPARATION_STAGES`: after `produce`,
//! before the artifact record, after the record, before publication). The
//! same probe (`examples/abort_points_probe.rs`, which passes WA3's stages
//! and then these), built by the same nextest setup script
//! (`scripts/build-abort-points-probe-for-tests.sh`) in two configurations:
//!
//! - the release configuration (`release-check` profile): the binary contains
//!   neither the hook nor the name of its control variable, and with the
//!   control set to each new stage it survives;
//! - the test build (dev profile; vacuity guard and negative control): the
//!   scan finds the control in it, and it dies with SIGABRT at each new stage
//!   it is asked to stop at.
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
fn test_new_abort_points_absent_from_release_builds() {
    // The stages NSP3 added, kept in step with the crate's list.
    let stages = [
        "produced",
        "before-record",
        "recorded",
        "before-publication",
    ];
    assert_eq!(ah_session_subset::abort_points::PREPARATION_STAGES, stages);
    // None of them shadows a WA3 stage, so stopping at one proves the probe
    // passed every WA3 stage first and reached it.
    for stage in stages {
        assert!(
            !ah_session_subset::abort_points::STAGES.contains(&stage),
            "{stage}"
        );
    }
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

    // Vacuity guard and negative control: the test build of the same program
    // names the control and stops at each new stage when asked.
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
}
