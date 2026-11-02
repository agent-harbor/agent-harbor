// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: the process environment is shared by every test of an
//! integration-test binary, which a plain `cargo test` runs as threads of one
//! process (nextest runs each in a process of its own, which hides races).
//!
//! The rule, the one the ah-cli unit tests follow (`src/test_env.rs`): a test
//! that changes the environment, itself or through a helper, is
//! `#[serial_test::serial(env)]` and holds an [`EnvSnapshot`] taken before its
//! first change, so it runs alone and leaves the process as it found it even
//! when it fails half way. Every other test of a binary that has such a test
//! is `#[serial_test::parallel(env)]`, so it never runs beside one: a test
//! that resolves a home, the daemon database or a config file would
//! otherwise see another test's half-applied environment, or its leftovers.

// Shared through `#[path]` by several test binaries, and each compiles the
// whole module whether or not it uses this helper -- so a binary that does
// not is where `-D warnings` turns `dead_code` into a build failure. Six
// binaries do use `EnvSnapshot`; `e2e_live_hard_recovery_m15` is one that
// does not, and that is what broke the clippy hook. Every other file under
// `tests/common/` already carries this for the same reason.
#![allow(dead_code)]

use std::ffi::OsString;

/// The whole process environment and working directory at
/// [`EnvSnapshot::take`], put back when dropped.
pub struct EnvSnapshot {
    vars: Vec<(OsString, OsString)>,
    cwd: Option<std::path::PathBuf>,
}

impl EnvSnapshot {
    /// Remember the current environment and working directory.
    pub fn take() -> Self {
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
