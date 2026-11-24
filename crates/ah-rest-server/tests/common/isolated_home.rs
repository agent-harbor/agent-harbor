// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An in-process test's own home, for a test that drives production code
//! which resolves the user's home itself — the real CLI onboarding backend
//! (`ah_cli::onboard::backend::CliOnboardingBackend::reloading`) above all.
//!
//! That backend loads the configuration from the environment and switches
//! the resident modes through `ah server autostart` / `remote-tasks`, which
//! write the user configuration file and the per-user login registration. The
//! registration is resolved from the REAL user home on purpose
//! (`ah_core::resident::AutostartPaths::from_env`): the desktop session and
//! launchd never see a test's `$HOME`. So redirecting `HOME` and `AH_HOME` is
//! not enough; `_AH_TEST_HOME` is what moves the registration, and a test that
//! omitted it once left an enabled `agent-harbor-daemon.service` naming its own
//! test executable in the developer's `~/.config/systemd/user`.
//!
//! [`IsolatedHome::enter`] points every one of those at a per-test temporary
//! directory and restores the previous values when dropped. On Unix it also
//! puts record-only stand-ins for the per-user supervisor commands the
//! registration runs (`systemctl --user daemon-reload`, `launchctl enable`, …)
//! first on `PATH`, so the developer's own service manager is not reloaded or
//! told about a test's unit either; [`IsolatedHome::supervisor_calls`] reads
//! back what they were asked. The environment
//! is process-wide, so a test holding one takes `#[serial(ah_home)]`, the
//! group the other home-redirecting tests of this crate use.

#![allow(dead_code)] // each test binary uses the part it needs

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The per-user supervisor commands the autostart engine runs
/// (`ah_core::resident::autostart`).
const SUPERVISOR_COMMANDS: &[&str] = &["systemctl", "loginctl", "launchctl"];

/// The variables [`IsolatedHome::enter`] sets.
const SET: &[&str] = &[
    "PATH",
    "AH_HOME",
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    ah_core::user_home::AH_TEST_HOME_ENV,
];

/// The variables it clears: a user-config location switch would outrank
/// nothing here (`AH_HOME` wins), but an inherited one has no business in an
/// isolated test either.
const CLEARED: &[&str] = &["AH_USER_CONFIG_LOCATION"];

/// A per-test home, in force while it lives.
pub struct IsolatedHome {
    /// The previous values, restored by `Drop` (which runs before the
    /// directory is removed).
    saved: Vec<(&'static str, Option<OsString>)>,
    root: tempfile::TempDir,
}

impl IsolatedHome {
    /// Create the directories and point the environment at them.
    pub fn enter() -> std::io::Result<Self> {
        let root = tempfile::Builder::new().prefix("ah-isolated-home-").tempdir()?;
        let home = root.path().join("home");
        let ah_home = root.path().join("ah-home");
        let xdg_config = home.join(".config");
        std::fs::create_dir_all(&xdg_config)?;
        std::fs::create_dir_all(&ah_home)?;

        let saved = SET.iter().chain(CLEARED).map(|key| (*key, std::env::var_os(key))).collect();
        for (key, value) in [
            ("AH_HOME", ah_home.as_os_str()),
            ("HOME", home.as_os_str()),
            ("USERPROFILE", home.as_os_str()),
            ("XDG_CONFIG_HOME", xdg_config.as_os_str()),
            (ah_core::user_home::AH_TEST_HOME_ENV, home.as_os_str()),
        ] {
            std::env::set_var(key, value);
        }
        for key in CLEARED {
            std::env::remove_var(key);
        }
        let this = Self { saved, root };
        this.install_supervisor_stand_ins()?;
        Ok(this)
    }

    /// Put record-only stand-ins for [`SUPERVISOR_COMMANDS`] first on `PATH`.
    #[cfg(unix)]
    fn install_supervisor_stand_ins(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let bin = self.root().join("bin");
        std::fs::create_dir_all(&bin)?;
        for command in SUPERVISOR_COMMANDS {
            let path = bin.join(command);
            std::fs::write(
                &path,
                format!(
                    "#!/bin/sh\nprintf '{command} %s\\n' \"$*\" >> \"{}\"\nexit 0\n",
                    self.supervisor_log().display()
                ),
            )?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&inherited)))
                .map_err(std::io::Error::other)?;
        std::env::set_var("PATH", path);
        Ok(())
    }

    /// Windows registers through the per-user Run key, which has no command
    /// to stand in for; `PATH` stays as inherited.
    #[cfg(not(unix))]
    fn install_supervisor_stand_ins(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn supervisor_log(&self) -> PathBuf {
        self.root().join("supervisor-calls.log")
    }

    /// Every supervisor command the stand-ins were asked to run, one per line.
    pub fn supervisor_calls(&self) -> String {
        std::fs::read_to_string(self.supervisor_log()).unwrap_or_default()
    }

    /// The scratch root holding `home/` and `ah-home/`.
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// The redirected user home (`HOME`, `_AH_TEST_HOME`).
    pub fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    /// The redirected `AH_HOME`, which holds the user configuration file.
    pub fn ah_home(&self) -> PathBuf {
        self.root.path().join("ah-home")
    }
}

impl Drop for IsolatedHome {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}
