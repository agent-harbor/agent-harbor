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
/// Until then the root of the launches' capture directories is a temporary
/// one: a launch removes closed sessions' directories under it, and a test
/// that builds a launch must not do that to the developer's own captures.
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
        let snapshot = Self {
            vars: std::env::vars_os().collect(),
            cwd: std::env::current_dir().ok(),
        };
        std::env::set_var(
            ah_domain_types::capture_dir::CAPTURE_ROOT_ENV,
            std::env::temp_dir().join(format!("ah-test-request-capture-{}", std::process::id())),
        );
        snapshot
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

/// A temporary directory standing in for the per-user locations that the
/// code under test, and every process it starts, resolves by itself when
/// nothing names them: Agent Harbor's state root (`AH_HOME`, and the daemon
/// database in it), its caches (`AH_CACHE_HOME`: Git worktrees and shadows),
/// its log (`AH_LOG_FILE`), its browser profiles
/// (`AGENT_BROWSER_PROFILES_DIR`), the platform per-user roots (`LOCALAPPDATA`,
/// `APPDATA`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`) and the
/// runtime directory (`XDG_RUNTIME_DIR`). A plain `cargo test` otherwise
/// runs with the developer's real profile, which tests wrote into.
///
/// Only for a `#[serial_test::serial(env)]` test that holds an
/// [`EnvSnapshot`] taken first: the snapshot puts the variables back. The
/// directory is removed when this is dropped, so declare it after the
/// snapshot.
pub(crate) struct TestUserProfile {
    dir: tempfile::TempDir,
}

impl TestUserProfile {
    /// Point the per-user locations above into a new temporary directory.
    /// `HOME` and `USERPROFILE` stay: Git reads the developer's
    /// configuration there.
    pub(crate) fn enter() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("ah-test-profile-")
            .tempdir()
            .expect("create the test's user-profile directory");
        let root = dir.path();
        let ah_home = root.join("ah-home");
        for (key, path) in [
            ("AH_HOME", ah_home.clone()),
            ("AH_CACHE_HOME", root.join("ah-cache")),
            ("LOCALAPPDATA", root.join("localappdata")),
            ("APPDATA", root.join("appdata")),
            ("XDG_CACHE_HOME", root.join("xdg-cache")),
            ("XDG_DATA_HOME", root.join("xdg-data")),
            ("XDG_STATE_HOME", root.join("xdg-state")),
            ("XDG_RUNTIME_DIR", root.join("xdg-runtime")),
            ("AH_LOG_FILE", root.join("logs").join("agent-harbor.log")),
            (
                agent_browser_profiles::ENV_BASE_DIR,
                root.join("agent-browser-profiles"),
            ),
        ] {
            let dir = if key == "AH_LOG_FILE" {
                path.parent().expect("the log has a directory").to_path_buf()
            } else {
                path.clone()
            };
            std::fs::create_dir_all(&dir).expect("create a test user-profile directory");
            std::env::set_var(key, path);
        }
        std::env::set_var("AH_DAEMON_DB_PATH", ah_home.join("daemon.sqlite"));
        Self { dir }
    }

    /// [`Self::enter`], and `HOME` and `USERPROFILE` too, for code that
    /// starts tools keeping their state under the home directory (the agent
    /// CLIs' `~/.gemini`, `~/.grok`; QEMU's `~/.ah-vm`). Git then no longer
    /// sees the developer's configuration.
    pub(crate) fn enter_with_home() -> Self {
        let profile = Self::enter();
        let home = profile.path().join("home");
        std::fs::create_dir_all(&home).expect("create the test's home directory");
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        profile
    }

    /// The directory holding every location above.
    pub(crate) fn path(&self) -> &std::path::Path {
        self.dir.path()
    }
}
