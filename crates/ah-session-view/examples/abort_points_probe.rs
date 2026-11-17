// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A program linking the preparer crate (`ah-session-view`) that passes every
//! preparation abort point and then prints `SURVIVED`.
//!
//! `tests/wa3_abort_points_release.rs` scans and runs it as built in the
//! `release-check` profile (the release configuration: no debug assertions,
//! release `cfg` and features) and in the dev profile (the test build), so
//! the claim "a release build of the preparer has no abort points" is
//! checked on a real build of the crate, not on the module compiled alone.
//! `scripts/build-abort-points-probe-for-tests.sh` builds both.

use std::io::Write as _;

fn main() {
    for stage in ah_session_view::abort_points::STAGES {
        ah_session_view::abort_points::abort_point(stage);
    }
    // The probe's result, read by the test: program output, not a log line
    // (`specs/Logging-Guidelines.md`). A failed write fails the probe, which
    // the test then reports as not having survived.
    if writeln!(std::io::stdout(), "SURVIVED").is_err() {
        std::process::exit(1);
    }
}
