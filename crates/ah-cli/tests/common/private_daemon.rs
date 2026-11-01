// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon namespace of a test's own, for commands that run as daemon-backed
//! workflow tasks (`ah review changes|codebase`, `ah implement`).
//!
//! Such a command auto-starts the local daemon it needs, and the daemon
//! launches the run's agents with the environment it was started with. Left to
//! the test runner's environment, the command would adopt — or, on a version
//! mismatch, terminate and replace — whatever daemon the suite or the developer
//! is running, and judge one test by another's agents. So every endpoint and
//! state path the daemon resolves is pointed inside `home`, the REST port is
//! chosen by the operating system, and the endpoint aliases a runner may export
//! are removed.
//!
//! Paths stay short: the control socket must fit `SUN_LEN`.

#![allow(dead_code)] // each test binary uses the part it needs

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Endpoint aliases that would point a run at a daemon it did not start.
pub const INHERITED_DAEMON_ENDPOINTS: &[&str] = &[
    "AH_ACP_TEST_INPROC_DAEMON",
    "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
    "AH_DAEMON_INPROC",
    "AH_DAEMON_PAYLOAD_ROOT",
    "AH_DAEMON_SOCKET",
    "AH_DAEMON_URL",
    "AH_FLEET_URL",
    "AH_NOTIFICATION_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_REST_BEARER",
    "AH_REST_TOKEN",
    "AH_SDK_BASE_URL",
    "AH_SDK_TOKEN",
    "AH_TASK_MANAGER_SOCKET",
];

/// A daemon namespace rooted at `home`, whose daemon (if a run started one) is
/// stopped when this is dropped.
pub struct PrivateDaemon {
    home: PathBuf,
}

impl PrivateDaemon {
    /// The namespace rooted at `home`.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    /// The namespace's root (`AH_HOME`).
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Where the daemon records its pid.
    pub fn pid_file(&self) -> PathBuf {
        self.home.join("server.pid")
    }

    /// The daemon's log.
    pub fn log_file(&self) -> PathBuf {
        self.home.join("daemon.log")
    }

    /// Point `command` at this namespace's daemon, and at the `ah` binary the
    /// daemon launches its sessions with. Leaves `AH_DAEMON_DB_PATH` and `AH_BIN`
    /// to the caller when it already chose them; otherwise pins the database
    /// inside `home` and the binary to this build's `ah`.
    pub fn configure(&self, command: &mut Command) {
        for key in INHERITED_DAEMON_ENDPOINTS {
            command.env_remove(key);
        }
        let sockets = self.home.join("s");
        let _ = std::fs::create_dir_all(&sockets);
        let chosen =
            |name: &str| command.get_envs().any(|(key, value)| key == name && value.is_some());
        let (pinned_database, pinned_bin) = (chosen("AH_DAEMON_DB_PATH"), chosen("AH_BIN"));
        if !pinned_database {
            command.env("AH_DAEMON_DB_PATH", self.home.join("daemon.sqlite"));
        }
        // A case about WHICH `ah` runs names its own.
        if !pinned_bin {
            command.env("AH_BIN", ah_binary());
        }
        command
            .env("AH_HOME", &self.home)
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.home.join("d.sock"))
            .env("AH_SOCKET_DIR", &sockets)
            .env("AH_LOG_FILE", self.log_file())
            .env("AH_RECORDINGS_DIR", self.home.join("recordings"))
            .env("AH_REST_HOST", "127.0.0.1")
            .env("AH_REST_PORT", "0")
            .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1");
    }

    /// Stop the daemon this namespace started, if it did.
    pub fn stop(&self) {
        let Ok(raw) = std::fs::read_to_string(self.pid_file()) else {
            return;
        };
        let pid = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|record| record.get("pid").and_then(serde_json::Value::as_u64))
            .or_else(|| raw.trim().parse::<u64>().ok());
        let Some(pid) = pid else {
            return;
        };
        let signal = |args: &[String]| {
            Command::new("kill")
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        signal(&[pid.to_string()]);
        for _ in 0..100 {
            if !signal(&["-0".to_string(), pid.to_string()]) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        signal(&["-9".to_string(), pid.to_string()]);
    }
}

impl Drop for PrivateDaemon {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The `ah` binary a namespace runs: the one Cargo built for this test when
/// the including crate is `ah-cli` (`CARGO_BIN_EXE_ah`), else the one the
/// including test names in `AH_TEST_AH_BINARY` (another package's test, such
/// as `ah-tui`'s `account_limits_page_hub.rs`, which builds it first), else
/// the workspace's `target/debug/ah`.
pub fn ah_binary() -> PathBuf {
    if let Some(built) = option_env!("CARGO_BIN_EXE_ah") {
        return PathBuf::from(built);
    }
    if let Some(named) = std::env::var_os("AH_TEST_AH_BINARY").filter(|value| !value.is_empty()) {
        return PathBuf::from(named);
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    target.join("debug").join(if cfg!(windows) { "ah.exe" } else { "ah" })
}
