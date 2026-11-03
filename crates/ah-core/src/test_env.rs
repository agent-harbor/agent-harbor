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
//! with.
//!
//! Every other test — one that changes neither the environment, the working
//! directory nor the process's signal handling, itself or through a fixture —
//! takes `#[serial_test::parallel(env)]`. Those tests still run in parallel
//! with each other but never beside a `serial(env)` writer, whether or not
//! they read the environment knowingly: much of this crate resolves a home,
//! a config file or `PATH` somewhere below the call a test makes, and on
//! macOS a C library `getenv` racing `setenv` on another thread can crash the
//! process outright. The rule is the one `ah-cli` and `ah-rest-server` follow;
//! a new test picks one of the two attributes, never neither.

use std::ffi::OsString;

/// The variables a home-redirecting test touches: the ambient homes, the
/// test-only override, and the config, data, state and cache locations
/// derived from them.
///
/// The XDG entries are not decoration. `scripts/run-test-suite.sh` exports
/// `XDG_DATA_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` for the whole run
/// (`0da9ac5ea4`, keeping tests off the real ones), and anything that resolves
/// a data or state directory honours them ahead of `$HOME`. A test that
/// redirects only `HOME` therefore does not redirect every home this process
/// writes through, which is the promise `point_ambient_home_env_at` makes --
/// `effective_local_data_dir_stays_inside_the_isolated_home` caught that by
/// resolving to `$AH_TEST_TMPDIR/xdg-data`, outside the isolated home it had
/// just created.
pub(crate) const HOME_VARS: &[&str] = &[
    "HOME",
    "USERPROFILE",
    crate::user_home::AH_TEST_HOME_ENV,
    "AH_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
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
