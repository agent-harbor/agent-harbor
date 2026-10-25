// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-only: put environment variables back the way a test found them.
//!
//! The environment is process-wide and a plain `cargo test` runs every unit
//! test of this crate in one process. A test that points `HOME` at a
//! temporary directory and leaves it set hands every later test a home that
//! no longer exists (`TempDir` deletes it on drop). A test that changes the
//! environment therefore takes `#[serial_test::serial(env)]`, so no other
//! `env` test runs beside it, and holds an [`EnvRestore`] over every variable
//! it touches, so the next one starts from the environment the process began
//! with. A test that reads one of those variables and must not see another
//! test's value takes `#[serial_test::parallel(env)]`.

use std::ffi::OsString;

/// The variables a home-redirecting test touches: the ambient homes, the
/// test-only override, and the config locations derived from them.
pub(crate) const HOME_VARS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    crate::user_home::AH_TEST_HOME_ENV,
    "AH_HOME",
    "XDG_CONFIG_HOME",
    "AH_USER_CONFIG_LOCATION",
];

/// Restores each captured variable to its value at [`EnvRestore::capture`]
/// (or removes it, if it was unset) when dropped.
pub(crate) struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvRestore {
    /// Remember the current values of `keys`.
    pub(crate) fn capture(keys: &[&'static str]) -> Self {
        Self {
            saved: keys.iter().map(|key| (*key, std::env::var_os(key))).collect(),
        }
    }

    /// [`Self::capture`] of [`HOME_VARS`].
    pub(crate) fn home() -> Self {
        Self::capture(HOME_VARS)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}
