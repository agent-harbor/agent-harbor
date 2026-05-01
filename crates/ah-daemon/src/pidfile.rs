// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! PID file shape and helpers shared between the daemon (`ah daemon serve`)
//! and CLI clients (`ah_daemon::client::ensure_daemon_running`).
//!
//! The on-disk shape is the M2 subset of the schema documented in
//! `Auto-Daemonization.md` §_PID file_; later milestones extend it with
//! `rest`, `task_manager_sock`, and `acp_sock` fields.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonPidFile {
    pub pid: u32,
    pub version: String,
    pub started_at: String,
    pub control_sock: PathBuf,
}

/// Atomically write the PID file via `write <path>.tmp` + `rename`.
pub fn write_pid_file_atomic(path: &Path, contents: &DaemonPidFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating PID file parent {}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(contents).context("serializing PID file")?;
    let tmp = path.with_extension("pid.tmp");
    fs::write(&tmp, json.as_bytes())
        .with_context(|| format!("writing temporary PID file {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("renaming PID file into place {}", path.display()))?;
    Ok(())
}

/// Read and parse the PID file. Returns an error when the file exists but
/// cannot be parsed; returns `Ok(None)` when the file does not exist.
pub fn read_pid_file_opt(path: &Path) -> Result<Option<DaemonPidFile>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let parsed: DaemonPidFile = serde_json::from_str(&s)
                .with_context(|| format!("parsing PID file {}", path.display()))?;
            Ok(Some(parsed))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading PID file {}", path.display())),
    }
}

/// Strict variant: errors when the file is missing.
pub fn read_pid_file(path: &Path) -> Result<DaemonPidFile> {
    read_pid_file_opt(path)?.ok_or_else(|| anyhow!("PID file does not exist: {}", path.display()))
}

/// Liveness check via `kill(pid, 0)` on Unix. Treats `EPERM` as alive
/// (the process exists; we just lack permission to signal it). On
/// Windows, returns `true` unconditionally for now — the proper
/// `OpenProcess`/`GetExitCodeProcess` check lands when Windows daemon
/// support arrives.
pub fn is_pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if pid == 0 {
            return false;
        }
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        errno == libc::EPERM
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_file_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.pid");
        let contents = DaemonPidFile {
            pid: 4242,
            version: "0.0.0-test".into(),
            started_at: "2026-05-01T00:00:00Z".into(),
            control_sock: PathBuf::from("/tmp/test.sock"),
        };
        write_pid_file_atomic(&path, &contents).unwrap();
        assert!(path.exists());
        let parsed = read_pid_file(&path).unwrap();
        assert_eq!(parsed, contents);
    }

    #[test]
    fn read_missing_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.pid");
        assert!(read_pid_file_opt(&path).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn is_pid_alive_for_self() {
        assert!(is_pid_alive(std::process::id()));
    }

    #[cfg(unix)]
    #[test]
    fn is_pid_alive_rejects_invalid_pid() {
        assert!(!is_pid_alive(u32::MAX - 1));
    }
}
