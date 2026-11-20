// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Redirect process environment variables for a `#[serial_test::serial(env)]`
//! test and put them back on drop, panic included. Used by the tests that
//! point the configuration and credential locations at a temporary directory.

use std::ffi::OsString;
use std::path::Path;

/// Environment variables the configuration and credential locations read; set
/// for the test and put back (or removed) on drop, even on a panic.
pub struct EnvRestore(Vec<(&'static str, Option<OsString>)>);

impl EnvRestore {
    pub fn redirect(vars: &[(&'static str, Option<&Path>)]) -> Self {
        let saved = vars.iter().map(|(name, _)| (*name, std::env::var_os(name))).collect();
        for (name, value) in vars {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        Self(saved)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (name, value) in &self.0 {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}
