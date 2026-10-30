// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the process environment is shared by every unit test of this
//! crate, which a plain `cargo test` runs as threads of one process.
//!
//! The user-config resolver reads `AH_HOME`, `AH_USER_CONFIG_LOCATION`,
//! `HOME`, `XDG_CONFIG_HOME` and `APPDATA` on every call, and `load_all`
//! reads every `AH_*` variable. Without coordination, one test restoring the
//! environment can land between another test's isolation and its write, and
//! that write then goes to the developer's real user configuration: a
//! threaded probe found `ui = "tui"` in a sentinel profile's
//! `appdata\agent-harbor\config.toml` that way. nextest's process per test
//! only hid it.
//!
//! The rule the tests follow, the one `ah-cli` and `ah-core` follow:
//!
//! * A test that changes the environment, itself or through a fixture, is
//!   `#[serial_test::serial(env)]`, so it runs alone, and holds an
//!   [`EnvSnapshot`] taken before its first change, so it leaves the process
//!   as it found it even when it fails half way. A test that writes a file at
//!   a path resolved from the environment re-checks, right before each write,
//!   that the path is inside its own directory.
//! * Every other test is `#[serial_test::parallel(env)]`: tests that only
//!   read the environment still run in parallel with each other, but never
//!   beside a test that is changing it. A new test picks one of the two,
//!   never neither.

use std::ffi::OsString;

/// The whole process environment at [`EnvSnapshot::take`], put back when
/// dropped: variables the test added are removed, changed or removed ones
/// restored.
///
/// Only meaningful in a `#[serial_test::serial(env)]` test, where no other
/// test changes the environment between the snapshot and its restoration.
pub(crate) struct EnvSnapshot {
    vars: Vec<(OsString, OsString)>,
}

impl EnvSnapshot {
    /// Remember the current environment.
    pub(crate) fn take() -> Self {
        Self {
            vars: std::env::vars_os().collect(),
        }
    }
}

impl Drop for EnvSnapshot {
    fn drop(&mut self) {
        let saved: std::collections::HashMap<&OsString, &OsString> =
            self.vars.iter().map(|(key, value)| (key, value)).collect();
        for (key, _) in std::env::vars_os() {
            if !saved.contains_key(&key) {
                std::env::remove_var(&key);
            }
        }
        for (key, value) in &self.vars {
            if std::env::var_os(key).as_ref() != Some(value) {
                std::env::set_var(key, value);
            }
        }
    }
}
