// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the terminals and shells that a test starts inherit from it.
//!
//! Compiled by path into `ah-mux`'s unit tests and integration tests.

// No includer uses every helper.
#![allow(dead_code)]

use std::ffi::OsString;

const NAMES: [&str; 13] = [
    // Where skipped tests are recorded.
    "CI_SKIP_TRACKER_WORKSPACE_ROOT",
    "HOME",
    "LANG",
    "LC_ALL",
    "LOCALE_ARCHIVE",
    "LOGNAME",
    "PATH",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "SHELL",
    "TERM",
    "TMPDIR",
    "USER",
];
/// What nextest and the test harness tell a test.
const PREFIXES: [&str; 2] = ["AH_TEST_", "NEXTEST"];

fn is_basic(name: &str) -> bool {
    NAMES.contains(&name) || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Remove every other variable from this process, so that no program it
/// starts inherits one.
pub fn keep_only_basic_variables() {
    for (name, _) in std::env::vars_os() {
        if !name.to_str().is_some_and(is_basic) {
            unsafe { std::env::remove_var(&name) };
        }
    }
}

/// Set a variable that no program may inherit, before a test starts any.
pub fn set_canary() {
    unsafe { std::env::set_var("AH_CANARY", "made-up") };
}

/// The variables for a program started with a cleared environment.
pub fn basic_variables() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(is_basic))
}
