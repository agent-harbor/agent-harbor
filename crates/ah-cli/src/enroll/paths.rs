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
    if let Some(home) = dirs::home_dir() {
        return Ok(home.join(".local/state").join(STATE_SUBPATH));
    }
    anyhow::bail!("cannot determine $XDG_STATE_HOME or $HOME for enrollment-daemon state dir")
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
