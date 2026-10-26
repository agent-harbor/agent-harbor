// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the process environment and working directory are shared by
//! every unit test of this crate, which a plain `cargo test` runs as threads
//! of one process.
//!
//! The rule the tests follow (the one `ah-cli`, `ah-core` and
//! `ah-rest-server` follow too):
//!
//! * A test that changes the environment, the working directory or the
//!   process's signal handling, itself or through a fixture, is
//!   `#[serial_test::serial(env)]` (with any further keys after `env`), so it
//!   runs alone, and restores every variable it sets even when it fails half
//!   way — [`crate::test_support::EnvVarGuard`] does that for one variable.
//! * Every other test is `#[serial_test::parallel(env)]`: tests that only
//!   read the environment — knowingly or somewhere below the call they make
//!   (a home, a config file, `PATH`) — still run in parallel with each other,
//!   but never beside a test that is changing it. On macOS a C library
//!   `getenv` racing `setenv` on another thread can crash the process
//!   outright, so a test with neither attribute is a hazard to the whole run.
//!
//! A new test picks one of the two attributes, never neither. This module
//! holds no code; it is where the rule is written down.
