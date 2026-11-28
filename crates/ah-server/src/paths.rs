// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-specific default paths for the unified daemon's PID file and
//! control socket. Mirrors the discovery locations documented in
//! `specs/Auto-Daemonization.md` §_Daemon identity, sockets, and
//! discovery_.

use ah_domain_types::workspace::get_worktree_suffix;
use std::path::{Path, PathBuf};

/// Insert the dev-mode worktree-isolation subdirectory into an app-state dir.
///
/// In a `dev` build in dev mode (`AH_DEV_MODE=1`) inside a git worktree,
/// `get_worktree_suffix()` returns a per-worktree identifier (e.g.
/// `agent-harbor-a1b2c3d4`) and this yields `<app_dir>/<suffix>/`. That gives
/// each worktree its own daemon PID file and control socket instead of
/// contending on one shared path under `${XDG_STATE_HOME}/agent-harbor/` — the
/// contention that surfaced as stale PID locks and "daemon exited during
/// initialisation before signalling readiness" when multiple worktrees ran
/// daemons at once.
///
/// In a `release` build, in production (`AH_DEV_MODE` unset) or outside a
/// worktree it is a no-op, so the single well-known shared path is preserved.
/// Explicit overrides (`AH_HOME`, `AH_DAEMON_PID_FILE`,
/// `AH_DAEMON_CONTROL_SOCK`) still take precedence over this default and are
/// unaffected.
pub(crate) fn with_worktree_isolation(app_dir: PathBuf) -> PathBuf {
    match get_worktree_suffix() {
        Some(suffix) => app_dir.join(suffix),
        None => app_dir,
    }
}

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
    // ${XDG_STATE_HOME:-~/.local/state}/agent-harbor[/<worktree>]/server.pid
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    with_worktree_isolation(base.join("agent-harbor")).join("server.pid")
}

#[cfg(target_os = "macos")]
fn platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support");
    with_worktree_isolation(base.join("agent-harbor")).join("server.pid")
}

#[cfg(target_os = "windows")]
fn platform_default_pid_path() -> PathBuf {
    // `%LOCALAPPDATA%`, but falling back INSIDE the effective home rather than
    // to a fixed literal. `data_local_dir()` returns `None` when `AppData\Local`
    // is absent beneath the resolved profile — exactly the shape of an isolated
    // test home — and a literal fallback put this file back in a shared
    // location, escaping the isolation. See `resolve_effective_local_data_dir`.
    let base = ah_core::resolve_effective_local_data_dir()
        .expect("no resolvable local application-data directory for the daemon PID file");
    with_worktree_isolation(base.join("agent-harbor")).join("server.pid")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    with_worktree_isolation(base.join(".agent-harbor")).join("server.pid")
}

#[cfg(target_os = "linux")]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = std::env::var("XDG_STATE_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("state")
    });
    with_worktree_isolation(base.join("agent-harbor")).join("daemon.pid")
}

#[cfg(target_os = "macos")]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support");
    with_worktree_isolation(base.join("agent-harbor")).join("daemon.pid")
}

#[cfg(target_os = "windows")]
fn legacy_platform_default_pid_path() -> PathBuf {
    // `%LOCALAPPDATA%`, but falling back INSIDE the effective home rather than
    // to a fixed literal. `data_local_dir()` returns `None` when `AppData\Local`
    // is absent beneath the resolved profile — exactly the shape of an isolated
    // test home — and a literal fallback put this file back in a shared
    // location, escaping the isolation. See `resolve_effective_local_data_dir`.
    let base = ah_core::resolve_effective_local_data_dir()
        .expect("no resolvable local application-data directory for the daemon PID file");
    with_worktree_isolation(base.join("agent-harbor")).join("daemon.pid")
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn legacy_platform_default_pid_path() -> PathBuf {
    let base = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    with_worktree_isolation(base.join(".agent-harbor")).join("daemon.pid")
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
    if let Ok(sock_dir) = std::env::var("AH_SOCKET_DIR") {
        return PathBuf::from(sock_dir).join("daemon.sock");
    }
    if let Ok(ah_home) = std::env::var("AH_HOME") {
        return PathBuf::from(ah_home).join("daemon.sock");
    }

    #[cfg(target_os = "macos")]
    {
        let app_dir = dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library")
            .join("Caches")
            .join("io.agentharbor");
        let candidate = with_worktree_isolation(app_dir).join("daemon.sock");
        if candidate.as_os_str().len() < 104 {
            candidate
        } else {
            let fallback_dir = PathBuf::from("/tmp").join("io.agentharbor");
            match get_worktree_suffix() {
                Some(suffix) => fallback_dir.join(suffix).join("daemon.sock"),
                None => fallback_dir.join("daemon.sock"),
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        // See the PID-path arm: the fallback stays inside the effective home so
        // an isolated run's control socket cannot escape to a shared location.
        let app_dir = ah_core::resolve_effective_local_data_dir()
            .expect("no resolvable local application-data directory for the daemon socket")
            .join("AgentHarbor");
        with_worktree_isolation(app_dir).join("daemon.sock")
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let app_dir = dirs::runtime_dir()
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("agentharbor");
        let candidate = with_worktree_isolation(app_dir).join("daemon.sock");
        if candidate.as_os_str().len() < 108 {
            candidate
        } else {
            let fallback_dir = PathBuf::from("/tmp").join("io.agentharbor");
            match get_worktree_suffix() {
                Some(suffix) => fallback_dir.join(suffix).join("daemon.sock"),
                None => fallback_dir.join("daemon.sock"),
            }
        }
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

/// The Background Process's (`ah-background`) instance lock: the file whose
/// lock makes one process the resident launcher.
///
/// `AH_BACKGROUND_INSTANCE_LOCK` names it; otherwise it sits beside the
/// daemon's PID file (`AH_DAEMON_PID_FILE`, or the default), so a redirected
/// daemon state directory redirects the Background Process with it. One
/// definition for the process that takes the lock and the `ah` commands that
/// look for it.
pub fn background_instance_lock_path() -> PathBuf {
    non_empty_env_path("AH_BACKGROUND_INSTANCE_LOCK").unwrap_or_else(|| {
        non_empty_env_path("AH_DAEMON_PID_FILE")
            .unwrap_or_else(default_pid_file_path)
            .with_file_name("ah-background.lock")
    })
}

/// The Background Process's launcher control endpoint, which
/// `ah server show-launcher` connects to: `AH_BACKGROUND_LAUNCHER_SOCK`, or
/// `ah-background.sock` beside [`background_instance_lock_path`].
pub fn background_launcher_socket_path() -> PathBuf {
    non_empty_env_path("AH_BACKGROUND_LAUNCHER_SOCK")
        .unwrap_or_else(|| background_instance_lock_path().with_file_name("ah-background.sock"))
}

fn non_empty_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Ensure the parent directory of `path` exists with `0o700` permissions on
/// Unix. Mirrors `ah_acp_bridge::ensure_uds_parent`. Errors are returned for
/// directory creation failures; permission tightening is best-effort.
///
/// A Windows named-pipe endpoint (`\\.\pipe\<name>`, e.g. the value
/// `ah_core::task_manager_wire::task_manager_socket_path` returns there) is NOT
/// a filesystem path: its "parent" is the NPFS device root, which cannot be
/// created and must not be touched. Such endpoints are recognised via
/// [`ah_ipc::is_named_pipe_path`] and skipped, so callers can pass every IPC
/// endpoint through this helper uniformly on both platforms.
pub fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if ah_ipc::is_named_pipe_path(path) {
        return Ok(());
    }
    #[cfg(unix)]
    if path.starts_with("/dev/null") {
        return Ok(());
    }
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

/// The pid file this process's daemon is described by: `AH_DAEMON_PID_FILE`,
/// else the default location, else the legacy one when only that exists.
pub fn resolve_active_pid_file_path() -> PathBuf {
    if let Ok(path) = std::env::var("AH_DAEMON_PID_FILE") {
        return PathBuf::from(path);
    }
    let current = default_pid_file_path();
    if current.exists() {
        return current;
    }
    let legacy = legacy_default_pid_file_path();
    if legacy.exists() {
        return legacy;
    }
    current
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
        // `AH_SOCKET_DIR` outranks `AH_HOME`, and the test harness
        // (scripts/run-test-suite.sh) exports it for every run.
        let prev_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::remove_var("AH_DAEMON_CONTROL_SOCK");
        std::env::remove_var("AH_SOCKET_DIR");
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
        match prev_socket_dir {
            Some(v) => std::env::set_var("AH_SOCKET_DIR", v),
            None => std::env::remove_var("AH_SOCKET_DIR"),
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

    /// In dev mode the default PID and control-socket paths are isolated under
    /// a per-worktree subdirectory, so concurrent worktrees stop contending on
    /// one shared `${XDG_STATE_HOME}/agent-harbor/server.pid`. In production the
    /// shared path is preserved.
    #[test]
    #[serial_test::serial]
    fn dev_mode_isolates_default_daemon_paths_per_worktree() {
        let prev_dev = std::env::var("AH_DEV_MODE").ok();
        let prev_home = std::env::var("AH_HOME").ok();
        let prev_pid = std::env::var("AH_DAEMON_PID_FILE").ok();
        let prev_sock = std::env::var("AH_DAEMON_CONTROL_SOCK").ok();
        // The harness-exported `AH_SOCKET_DIR` would bypass the default path.
        let prev_socket_dir = std::env::var("AH_SOCKET_DIR").ok();
        std::env::remove_var("AH_HOME");
        std::env::remove_var("AH_DAEMON_PID_FILE");
        std::env::remove_var("AH_DAEMON_CONTROL_SOCK");
        std::env::remove_var("AH_SOCKET_DIR");

        std::env::set_var("AH_DEV_MODE", "1");
        let dev_pid = default_pid_file_path();
        let dev_sock = default_control_socket_path();
        // Captured while dev mode is active (it gates on `AH_DEV_MODE`).
        let suffix = get_worktree_suffix();

        std::env::remove_var("AH_DEV_MODE");
        let prod_pid = default_pid_file_path();

        match prev_dev {
            Some(v) => std::env::set_var("AH_DEV_MODE", v),
            None => std::env::remove_var("AH_DEV_MODE"),
        }
        match prev_home {
            Some(v) => std::env::set_var("AH_HOME", v),
            None => std::env::remove_var("AH_HOME"),
        }
        match prev_pid {
            Some(v) => std::env::set_var("AH_DAEMON_PID_FILE", v),
            None => std::env::remove_var("AH_DAEMON_PID_FILE"),
        }
        match prev_sock {
            Some(v) => std::env::set_var("AH_DAEMON_CONTROL_SOCK", v),
            None => std::env::remove_var("AH_DAEMON_CONTROL_SOCK"),
        }
        match prev_socket_dir {
            Some(v) => std::env::set_var("AH_SOCKET_DIR", v),
            None => std::env::remove_var("AH_SOCKET_DIR"),
        }

        assert_eq!(dev_pid.file_name().unwrap(), "server.pid");
        assert_eq!(dev_sock.file_name().unwrap(), "daemon.sock");
        // Only assert isolation when we can actually detect a worktree (i.e. the
        // test runs inside a git repo, which it does in CI/dev).
        if let Some(suffix) = suffix {
            assert!(
                dev_pid.parent().unwrap().ends_with(&suffix),
                "dev pid {dev_pid:?} should nest under worktree suffix {suffix}"
            );
            assert!(
                dev_sock.parent().unwrap().ends_with(&suffix),
                "dev sock {dev_sock:?} should nest under worktree suffix {suffix}"
            );
            assert_ne!(dev_pid, prod_pid, "dev and prod pid paths must differ");
            assert_eq!(
                prod_pid.parent().unwrap().file_name().unwrap(),
                "agent-harbor"
            );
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
