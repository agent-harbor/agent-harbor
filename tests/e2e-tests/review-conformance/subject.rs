// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which implementation of `ah review` the suite is pointed at.
//!
//! The suite exists to be run twice: against the Rust loop body that ships
//! today (M1's baseline), and — unchanged — against the ah-lib loop that M2 of
//! `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
//! replaces it with. Everything a case does goes through the `ah` binary named
//! here and the environment added here, and nothing else; so pointing the suite
//! at the migrated command is a new constructor on this type, never an edit to
//! a case.
//!
//! The seams a case is allowed to depend on are therefore exactly the CLI
//! surface: `ah review changes|codebase|cleanup` and `ah session report`, their
//! flags and exit statuses, the files the run puts under `--output-dir`, and the
//! caller's git repository. A case must not read `parallel-reviewers.json`, a
//! status file, or anything else that is one implementation's bookkeeping.
//!
//! The scripted reviewer agent is reached through `AH_CLAUDE_BINARY`, the
//! production override for the agent binary. That seam sits *below* the loop
//! body — it is how `ah` resolves the agent to launch, whichever loop asks — so
//! it holds for both implementations.

use std::ffi::OsString;
use std::path::PathBuf;

/// One implementation of `ah review`, as the suite invokes it.
#[derive(Clone, Debug)]
pub struct ReviewImplementation {
    /// Names the implementation in failure messages and log file names.
    pub name: &'static str,
    /// The `ah` binary every command in a case is run with.
    pub ah_binary: PathBuf,
    /// Added to every command's environment, after the suite's own fencing.
    ///
    /// Empty for the Rust implementation. Reserved for whatever selects the
    /// ah-lib loop while both exist side by side in M2.
    pub env: Vec<(OsString, OsString)>,
}

impl ReviewImplementation {
    /// The Rust loop body in `crates/ah-cli/src/review.rs`, which is what
    /// `ah review` runs today.
    pub fn rust() -> Self {
        Self {
            name: "rust",
            ah_binary: review_harness::ah_binary_path(),
            env: Vec::new(),
        }
    }
}
