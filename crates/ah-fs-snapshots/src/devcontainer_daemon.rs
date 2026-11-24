// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The devcontainer's AgentHarborFS daemon, as the image entrypoint leaves it.
//!
//! Every Agent Harbor devcontainer runs `agentharborfs-daemon` from container
//! start (`specs/Nix-Devcontainer/Devcontainer-Design.md` § Requirements on a
//! devcontainer definition, item 5; the entrypoint is
//! `packaging/devcontainers/shared/ah-container-entrypoint.sh`). Its state
//! directory is the socket's directory and holds:
//!
//! - `agentharborfs.sock`, named by `AGENTHARBORFS_INTERPOSE_SOCKET`;
//! - `store/`, the persistent store;
//! - `agentharborfs-daemon.unavailable`, the reason the entrypoint recorded
//!   when the daemon is not running (it restarts the daemon three times
//!   within 60 s, then gives up).
//!
//! The branch commands report that reason instead of starting a daemon of
//! their own, and `ah health` shows it.

use std::path::{Path, PathBuf};

/// `AH_EXECUTION_ENVIRONMENT`, the devcontainer marker the images and the
/// launcher set (Devcontainer-Design.md, item 2).
pub const ENV_EXECUTION_ENVIRONMENT: &str = "AH_EXECUTION_ENVIRONMENT";

/// The daemon's control socket, set in every devcontainer image's `ENV`.
pub const ENV_INTERPOSE_SOCKET: &str = "AGENTHARBORFS_INTERPOSE_SOCKET";

/// The file in the state directory holding the entrypoint's recorded reason.
pub const UNAVAILABLE_REASON_FILE: &str = "agentharborfs-daemon.unavailable";

/// Whether the environment marks this process as running in a devcontainer
/// (`AH_EXECUTION_ENVIRONMENT=devcontainer`).
///
/// This reads only the marker; the full detection order (configuration key,
/// then the marker, then `REMOTE_CONTAINERS`/`CODESPACES`) is WA3g's
/// `ExecutionEnvironment::detect()`.
pub fn marked_devcontainer() -> bool {
    std::env::var(ENV_EXECUTION_ENVIRONMENT).is_ok_and(|value| value.trim() == "devcontainer")
}

/// What the entrypoint left for the devcontainer's daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevcontainerDaemonState {
    /// The control socket.
    pub socket: PathBuf,
    /// The persistent store (`<state directory>/store`).
    pub store: PathBuf,
    /// Whether something accepts connections on the socket.
    pub running: bool,
    /// The reason the entrypoint recorded, when it recorded one.
    pub recorded_reason: Option<String>,
}

impl DevcontainerDaemonState {
    /// Inspect the daemon behind `socket`: connect once, and read the
    /// recorded reason from the socket's directory.
    pub fn inspect(socket: &Path) -> Self {
        let state_dir = socket.parent().unwrap_or_else(|| Path::new("/"));
        #[cfg(unix)]
        let running = std::os::unix::net::UnixStream::connect(socket).is_ok();
        #[cfg(not(unix))]
        let running = false;
        let recorded_reason = std::fs::read_to_string(state_dir.join(UNAVAILABLE_REASON_FILE))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        Self {
            socket: socket.to_path_buf(),
            store: state_dir.join("store"),
            running,
            recorded_reason,
        }
    }

    /// Inspect the daemon named by `AGENTHARBORFS_INTERPOSE_SOCKET`, if set.
    pub fn from_env() -> Option<Self> {
        let socket = std::env::var_os(ENV_INTERPOSE_SOCKET)?;
        if socket.is_empty() {
            return None;
        }
        Some(Self::inspect(Path::new(&socket)))
    }

    /// The message a branch command fails with when the daemon is not
    /// running: it names the socket and carries the entrypoint's reason.
    pub fn unavailable_message(&self) -> String {
        match &self.recorded_reason {
            Some(reason) => format!(
                "the container's AgentHarborFS daemon is not running (socket {}): {reason}",
                self.socket.display()
            ),
            None => format!(
                "the container's AgentHarborFS daemon is not running (socket {}); \
                 the entrypoint recorded no reason",
                self.socket.display()
            ),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A socket nobody serves, with the entrypoint's reason beside it: not
    /// running, and the message carries the reason. Real files and a real
    /// (unbound) socket path; no mocks.
    #[test]
    fn a_dead_daemon_reports_the_entrypoints_reason() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agentharborfs.sock");
        std::fs::write(
            dir.path().join(UNAVAILABLE_REASON_FILE),
            "agentharborfs-daemon exited with status 42; gave up after 3 restarts within 60s\n",
        )
        .unwrap();
        let state = DevcontainerDaemonState::inspect(&socket);
        assert!(!state.running);
        assert_eq!(state.store, dir.path().join("store"));
        let message = state.unavailable_message();
        assert!(
            message.starts_with("the container's AgentHarborFS daemon is not running"),
            "{message}"
        );
        assert!(
            message.ends_with("gave up after 3 restarts within 60s"),
            "{message}"
        );
    }

    /// A listening socket is running, and no reason file means none.
    #[test]
    fn a_listening_socket_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("agentharborfs.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let state = DevcontainerDaemonState::inspect(&socket);
        assert!(state.running);
        assert_eq!(state.recorded_reason, None);
        assert!(state.unavailable_message().contains("recorded no reason"));
    }
}
