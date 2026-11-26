// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only abort points in session-subset preparation (WA3) and in the
//! preparation of a named starting point (NSP3).
//!
//! A crash between cloning an instance and publishing it must never publish a
//! partial instance (`specs/Workspace-Repositories.md` § "Full workspace
//! starting points and session subsets": "a crash before publication discards
//! the instance"). A real crash cannot be placed at a chosen stage
//! reproducibly, so preparation calls [`abort_point`] at each stage and a test
//! names one stage in [`ABORT_AT_ENV`]: the process then dies there, as a
//! `SIGKILL` would leave it, without unwinding or running destructors.
//!
//! The hook exists only in builds with debug assertions (development and test
//! builds). A release build compiles [`abort_point`] to an empty function: it
//! contains neither the hook nor the name of its control variable, and ignores
//! the variable. `tests/wa3_abort_points_release.rs` compiles this file with
//! `rustc` in both configurations and checks both claims on the binaries.
//!
//! This module depends on `std` only, so that test can compile it standalone
//! (`#[path]`) exactly as the preparer includes it.

/// The stages preparation passes, in order. A test may name any of them.
pub const STAGES: &[&str] = &[STAGE_CLONED, STAGE_PARKED, STAGE_VERIFIED];

/// The stages the preparation of a named starting point adds
/// (`ah_named_starting_points::prepare`; `specs/Named-Starting-Points.md`
/// § "Preparation" → "Crash recovery"), in the order it passes them. They
/// use the same control and the same release-build guarantee as [`STAGES`].
pub const PREPARATION_STAGES: &[&str] = &[
    STAGE_PRODUCED,
    STAGE_BEFORE_RECORD,
    STAGE_RECORDED,
    STAGE_BEFORE_PUBLICATION,
];

/// The instance exists (cloned from the baseline, or the fallback closure
/// materialized) and nothing is parked yet.
pub const STAGE_CLONED: &str = "cloned";
/// Every excluded repository is parked; the layout is not verified yet.
pub const STAGE_PARKED: &str = "parked";
/// The layout is verified; the instance is not published yet.
pub const STAGE_VERIFIED: &str = "verified";

/// The backend's `produce` returned the selection's artifact (for a
/// composable backend: every member's); nothing is combined or recorded yet.
pub const STAGE_PRODUCED: &str = "produced";
/// The artifact is complete (combined, checked against the descriptor); its
/// artifact records are not written yet.
pub const STAGE_BEFORE_RECORD: &str = "before-record";
/// The artifact records are written; the baseline is not captured yet.
pub const STAGE_RECORDED: &str = "recorded";
/// The baseline is captured and recorded; the starting point's publication
/// still names the previous one.
pub const STAGE_BEFORE_PUBLICATION: &str = "before-publication";

/// Names the stage at which a debug build's preparation dies.
#[cfg(debug_assertions)]
pub const ABORT_AT_ENV: &str = "AH_SESSION_VIEW_TEST_ABORT_AT";

/// Die here when [`ABORT_AT_ENV`] names `stage` (debug builds only).
#[cfg(debug_assertions)]
pub fn abort_point(stage: &str) {
    if std::env::var(ABORT_AT_ENV).is_ok_and(|requested| requested == stage) {
        // `abort` ends the process at once with SIGABRT: no destructor runs,
        // no buffered state is flushed, as in a crash.
        std::process::abort();
    }
}

/// A build without debug assertions has no abort points.
#[cfg(not(debug_assertions))]
#[inline(always)]
pub fn abort_point(_stage: &str) {}
