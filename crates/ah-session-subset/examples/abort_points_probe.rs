// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A program linking the preparer crate (`ah-session-subset`) that passes every
//! preparation abort point (WA3's session-subset stages, then the named
//! starting-point stages NSP3 added) and then prints `SURVIVED`.
//!
//! `tests/wa3_abort_points_release.rs` and
//! `tests/nsp3_abort_points_release.rs` scan and run it as built in the
//! `release-check` profile (the release configuration: no debug assertions,
//! release `cfg` and features) and in the dev profile (the test build), so
//! the claim "a release build of the preparer has no abort points" is
//! checked on a real build of the crate, not on the module compiled alone.
//! `scripts/build-abort-points-probe-for-tests.sh` builds both.

use std::io::Write as _;

fn main() {
    let stages = ah_session_subset::abort_points::STAGES
        .iter()
        .chain(ah_session_subset::abort_points::PREPARATION_STAGES);
    for stage in stages {
        ah_session_subset::abort_points::abort_point(stage);
    }
    // The probe's result, read by the test: program output, not a log line
    // (`specs/Logging-Guidelines.md`). A failed write fails the probe, which
    // the test then reports as not having survived.
    if writeln!(std::io::stdout(), "SURVIVED").is_err() {
        std::process::exit(1);
    }
}
