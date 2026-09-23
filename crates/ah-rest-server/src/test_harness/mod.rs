// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-support harness for driving a REAL bound `ah-rest-server`.
//!
//! This lives in the crate rather than under `tests/` because two crates need
//! it. `ah-rest-server`'s own integration tests use it, and so does
//! `ah-cli`'s Fleet-Connect end-to-end suite, which needs a real server AND
//! the real `ah` binary (for a recorded PTY) in the same test — a combination
//! only reachable from the crate that owns the binary.
//!
//! Duplicating the `AppState` literal into a second crate was the alternative,
//! and it would have meant every new field had to be added in two places, with
//! a silent divergence the first time someone forgot.
//!
//! Gated on `test-support`, which is on by default and strippable from a
//! production build with `--no-default-features`.

pub mod rest_harness;
pub mod test_controller;
