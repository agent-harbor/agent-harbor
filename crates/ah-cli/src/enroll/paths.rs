// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path resolution for the enrollment-daemon state directory and the
//! shared control socket. Honours XDG conventions, with explicit CLI
//! overrides taking precedence.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

const STATE_SUBPATH: &str = "agent-harbor/enrollment-daemon";
const RUNTIME_SUBPATH: &str = "agent-harbor/enrollment-daemon.ctl.sock";

#[derive(Debug, Clone)]
pub struct EnrollmentPaths {
    pub state_dir: PathBuf,
    pub control_socket: PathBuf,
}

impl EnrollmentPaths {
    pub fn resolve(state_override: Option<&Path>, control_override: Option<&Path>) -> Result<Self> {
        let state_dir = match state_override {
            Some(p) => p.to_path_buf(),
            None => default_state_dir().context("resolve $XDG_STATE_HOME for enrollment-daemon")?,
        };
        let control_socket = match control_override {
            Some(p) => p.to_path_buf(),
            None => default_control_socket()
                .context("resolve $XDG_RUNTIME_DIR for enrollment-daemon control socket")?,
        };
        Ok(Self {
            state_dir,
            control_socket,
        })
    }

    pub fn registry_path(&self) -> PathBuf {
        self.state_dir.join("enrollments.toml")
    }

    /// LR1: per-host daemon config (`ah enroll daemon set --idle-shutdown`
    /// writes here). The daemon reads this at startup to decide whether
    /// the idle-shutdown ticker should be armed.
    pub fn daemon_config_path(&self) -> PathBuf {
        self.state_dir.join("config.toml")
    }

    pub fn per_enrollment_dir(&self, name: &str) -> PathBuf {
        self.state_dir.join(name)
    }
}

fn default_state_dir() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_STATE_HOME") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir).join(STATE_SUBPATH));
        }
    }
    // The redirectable home: everything under this directory is state Agent
    // Harbor itself writes (`enrollments.toml`, `config.toml`, per-enrollment
    // subdirectories), so an isolated caller must be able to move it. The
    // `XDG_STATE_HOME` branch above already follows the environment; going
    // through `dirs::home_dir()` here made the fallback branch ignore it on
    // Windows, where that call is `SHGetKnownFolderPath(FOLDERID_Profile)`.
    if let Some(home) = ah_core::resolve_effective_user_home() {
        return Ok(home.join(".local/state").join(STATE_SUBPATH));
    }
    anyhow::bail!("cannot determine $XDG_STATE_HOME or a user home for enrollment-daemon state dir")
}

fn default_control_socket() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return Ok(PathBuf::from(dir).join(RUNTIME_SUBPATH));
        }
    }
    // Fallback: per-user tmpdir. Not ideal for production but avoids
    // hard-failing on macOS where XDG_RUNTIME_DIR isn't set by default.
    let mut tmp = std::env::temp_dir();
    let uid = unix_uid();
    tmp.push(format!("agent-harbor-{uid}"));
    tmp.push("enrollment-daemon.ctl.sock");
    Ok(tmp)
}

#[cfg(unix)]
fn unix_uid() -> u32 {
    // SAFETY: getuid is always safe.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn unix_uid() -> u32 {
    0
}

#[cfg(test)]
mod tests {
    /// Regression: the enrollment-daemon state directory must stay inside the
    /// home this process was told to use.
    ///
    /// Everything under it is state Agent Harbor writes — `enrollments.toml`,
    /// the per-host `config.toml`, and a subdirectory per enrollment. The
    /// `XDG_STATE_HOME` branch already followed the environment, but the
    /// fallback went through `dirs::home_dir()`, which on Windows is
    /// `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores `HOME` and
    /// `USERPROFILE` completely. An isolated run therefore wrote its enrollment
    /// registry into the developer's real profile.
    ///
    /// The `assert_ne!` keeps the fixture honest on both platform families: with
    /// `_AH_TEST_HOME` and the ambient variables pointing at *different*
    /// directories, the old resolver returns the decoy on unix and the real
    /// profile on Windows — never the isolated home.
    #[test]
    fn default_state_dir_stays_inside_an_isolated_home() {
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        std::env::remove_var("XDG_STATE_HOME");
        std::env::set_var("HOME", decoy.path());
        std::env::set_var("USERPROFILE", decoy.path());
        std::env::set_var(ah_core::AH_TEST_HOME_ENV, isolated.path());

        let unredirected = dirs::home_dir();
        assert_ne!(
            unredirected.as_deref(),
            Some(isolated.path()),
            "fixture is meaningless: dirs::home_dir() already returns the \
             isolated home ({unredirected:?}), so this would pass on the old code"
        );

        let resolved = super::default_state_dir().expect("an isolated home must resolve");
        assert!(
            resolved.starts_with(isolated.path()),
            "enrollment state resolved to {} — outside the isolated home {}",
            resolved.display(),
            isolated.path().display()
        );

        std::env::remove_var(ah_core::AH_TEST_HOME_ENV);
    }
}
