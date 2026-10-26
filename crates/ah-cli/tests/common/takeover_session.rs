// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shared live-recorder anti-halting harness, as `live_anti_halting_record.rs`
//! and `background_proc_cli.rs` reach it.
//!
//! The harness itself is a crate — `tests/anti-halting-recorded-harness` —
//! because the stuck-command suites
//! (`tests/e2e-tests/acp-client-runs-scenario`, `tests/agent-matrix/stuck-commands`)
//! drive the same recorder, shim and relay and must not carry a second
//! definition of what each surveyed harness's tool call does. This file
//! stays so those two test binaries keep their `#[path]`-included module.

#![allow(unused_imports)]

pub use anti_halting_recorded_harness::*;
