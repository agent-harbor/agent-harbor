// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-specific default paths for the unified daemon's PID file and
//! control socket. Mirrors the discovery locations documented in
//! `specs/Public/Auto-Daemonization.md` §_Daemon identity, sockets, and
//! discovery_.

use std::path::{Path, PathBuf};

/// Returns the default path for the unified daemon/server PID file.
///
/// Honors the `AH_HOME` override (placing the file at
/// `$AH_HOME/server.pid`); otherwise falls back to the documented
/// platform-specific location.
///
/// SC2 (B): renamed from `daemon.pid` to `server.pid` to reflect
/// that the long-lived process is now spawned by `ah server start`.
/// `legacy_default_pid_file_path` returns the old `daemon.pid` path so
/// consumers (reader-side helpers in `ah-cli`) can fall through to the
/// pre-SC2 location during the migration window. The unified server
/// also creates a symlink at the legacy path → the new path so old
/// clients keep working unchanged.
pub fn default_pid_file_path() -> PathBuf {
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("server.pid");
    }

    platform_default_pid_path()
}

/// Returns the pre-SC2 default PID file path (`<state>/daemon.pid`).
///
/// SC2 (B) renamed the PID file to `server.pid`; this helper exists so
/// reader-side consumers can fall back to the old location while old
/// daemons may still be running. New writers should NOT use this path.
pub fn legacy_default_pid_file_path() -> PathBuf {
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("daemon.pid");
    }
    legacy_platform_default_pid_path()
}

/// Returns the daemon PID file path requested by the client environment.
///
/// `AH_DAEMON_PID_FILE` is the client-side discovery override used when a
/// daemon is launched with a non-default `--pid-file`. If it is unset, this
/// falls back to the platform default, which itself honors `AH_HOME`.
pub fn pid_file_path_from_env_or_default() -> PathBuf {
    std::env::var("AH_DAEMON_PID_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_pid_file_path())
}

#[cfg(target_os = "linux")]
fn platform_default_pid_path() -> PathBuf {
    // ${XDG_STATE_HOME:-~/.local/state}/agent-harbor/server.pid
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    base.join("agent-harbor").join("server.pid")
}

#[cfg(target_os = "macos")]
fn platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support");
    base.join("agent-harbor").join("server.pid")
}

#[cfg(target_os = "windows")]
fn platform_default_pid_path() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\\tmp"));
    base.join("agent-harbor").join("server.pid")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join(".agent-harbor").join("server.pid")
}

#[cfg(target_os = "linux")]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    base.join("agent-harbor").join("daemon.pid")
}

#[cfg(target_os = "macos")]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support");
    base.join("agent-harbor").join("daemon.pid")
}

#[cfg(target_os = "windows")]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(r"C:\\tmp"));
    base.join("agent-harbor").join("daemon.pid")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join(".agent-harbor").join("daemon.pid")
}

/// Returns the default path for the unified daemon control socket.
///
/// Honors the `AH_HOME` override by placing the socket at
/// `$AH_HOME/daemon.sock`. This keeps isolated daemon identities from sharing
/// the normal per-user socket namespace.
///
/// Linux prefers `${XDG_RUNTIME_DIR}/agentharbor/daemon.sock`, with
/// `dirs::data_local_dir()` as fallback. macOS uses
/// `~/Library/Caches/io.agentharbor/daemon.sock`. Windows uses
/// `%LOCALAPPDATA%/AgentHarbor/daemon.sock`.
pub fn default_control_socket_path() -> PathBuf {
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("daemon.sock");
    }

    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("Caches")
            .join("io.agentharbor")
            .join("daemon.sock")
    }
    #[cfg(target_os = "windows")]
    {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from(r"C:\\tmp"))
            .join("AgentHarbor")
            .join("daemon.sock")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        dirs::runtime_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("agentharbor")
            .join("daemon.sock")
    }
}

/// Returns the daemon control socket path requested by the client environment.
///
/// `AH_DAEMON_CONTROL_SOCK` keeps clients in the same discovery namespace as
/// daemons launched with a non-default `--control-sock`.
pub fn control_socket_path_from_env_or_default() -> PathBuf {
    std::env::var("AH_DAEMON_CONTROL_SOCK")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_control_socket_path())
}

/// Ensure the parent directory of `path` exists with `0o700` permissions on
/// Unix. Mirrors `ah_acp_bridge::ensure_uds_parent`. Errors are returned for
/// directory creation failures; permission tightening is best-effort.
pub fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AH_HOME override resolves to `$AH_HOME/server.pid` on every
    /// platform (SC2 (B): renamed from `daemon.pid`).
    #[test]
    #[serial_test::serial]
    fn ah_home_overrides_pid_path() {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("AH_HOME").ok();
        let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
        std::env::remove_var("AH_DAEMON_PID_FILE");
        std::env::set_var("AH_HOME", dir.path());
        let p = default_pid_file_path();
        assert_eq!(p, dir.path().join("server.pid"));
        let legacy = legacy_default_pid_file_path();
        assert_eq!(legacy, dir.path().join("daemon.pid"));
        match prev {
            Some(v) => std::env::set_var("AH_HOME", v),
            None => std::env::remove_var("AH_HOME"),
        }
        match prev_pid {
            Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
            None => std::env::remove_var("AH_DAEMON_PID_FILE"),
        }
    }

    /// AH_HOME isolates the daemon socket namespace as well as the PID file.
    #[test]
    #[serial_test::serial]
    fn ah_home_overrides_control_socket_path() {
        let dir = tempfile::tempdir().unwrap();
        let prev_home = std::env::var("AH_HOME").ok();
        let prev_control = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();
        std::env::remove_var("AH_DAEMON_CONTROL_SOCK");
        std::env::set_var("AH_HOME", dir.path());

        assert_eq!(
            default_control_socket_path(),
            dir.path().join("daemon.sock")
        );
        assert_eq!(
            control_socket_path_from_env_or_default(),
            dir.path().join("daemon.sock")
        );

        match prev_home {
            Some(v) => std::env::set_var("AH_HOME", v),
            None => std::env::remove_var("AH_HOME"),
        }
        match prev_control {
            Some(v) => std::env::set_var("AH_DAEMON_CONTROL_SOCK", v),
            None => std::env::remove_var("AH_DAEMON_CONTROL_SOCK"),
        }
    }

    /// Client discovery honors the explicit PID and control socket overrides.
    #[test]
    #[serial_test::serial]
    fn client_discovery_paths_honor_daemon_env_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let pid = dir.path().join("custom-daemon.pid");
        let control_sock = dir.path().join("custom-daemon.sock");
        let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
        let prev_control = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();

        std::env::set_var("AH_DAEMON_PID_FILE", &pid);
        std::env::set_var("AH_DAEMON_CONTROL_SOCK", &control_sock);

        assert_eq!(pid_file_path_from_env_or_default(), pid);
        assert_eq!(control_socket_path_from_env_or_default(), control_sock);

        match prev_pid {
            Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
            None => std::env::remove_var("AH_DAEMON_PID_FILE"),
        }
        match prev_control {
            Some(v) => std::env::set_var("AH_DAEMON_CONTROL_SOCK", v),
            None => std::env::remove_var("AH_DAEMON_CONTROL_SOCK"),
        }
    }

    /// `ensure_parent_dir` creates the parent directory and tolerates
    /// repeated calls.
    #[test]
    fn ensure_parent_dir_creates_missing() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("deep").join("file.sock");
        ensure_parent_dir(&target).unwrap();
        assert!(target.parent().unwrap().is_dir());
        // Idempotent.
        ensure_parent_dir(&target).unwrap();
    }
}
