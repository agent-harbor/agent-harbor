// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the process environment and working directory are shared by
//! every unit test of this crate, which a plain `cargo test` runs as threads
//! of one process.
//!
//! The rule the tests follow:
//!
//! * A test that changes the environment, the working directory or the
//!   process's signal handling (or signals the test process itself), itself or
//!   through a fixture, is `#[serial_test::serial(env)]` (with any further
//!   keys after `env`), so it runs alone, and holds an [`EnvSnapshot`], so it
//!   leaves the process as it found it even when it fails half way. Without
//!   the snapshot, a test that pointed `HOME` or `AH_HOME` at a temporary
//!   directory left every later test in the process a home that no longer
//!   existed.
//! * Every other test is `#[serial_test::parallel(env)]`: tests that only
//!   read the environment (resolve a home, a config file, `PATH`) still run
//!   in parallel with each other, but never beside a test that is changing
//!   it. (A C library reader racing `setenv` on another thread can also crash
//!   the process outright on macOS.)
//!
//! Production code that needs a directory takes it as an argument or sets it
//! on the `Command` it spawns; tests do the same rather than
//! `std::env::set_current_dir`.

use std::ffi::OsString;
use std::path::PathBuf;

/// The whole process environment and working directory at
/// [`EnvSnapshot::take`], put back when dropped: variables the test added are
/// removed, changed or removed ones restored, and the working directory
/// changed back.
///
/// Only meaningful in a `#[serial_test::serial(env)]` test, where no other
/// test changes the environment between the snapshot and its restoration.
pub(crate) struct EnvSnapshot {
    vars: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
}

impl EnvSnapshot {
    /// Remember the current environment and working directory.
    pub(crate) fn take() -> Self {
        Self {
            vars: std::env::vars_os().collect(),
            cwd: std::env::current_dir().ok(),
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
        if let Some(cwd) = &self.cwd {
            if std::env::current_dir().ok().as_ref() != Some(cwd) {
                let _ = std::env::set_current_dir(cwd);
            }
        }
    }
}
