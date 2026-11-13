// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Starting the per-user daemon from inside an agent session
//! (`specs/Live-Upgrades.md` § Who starts the runner, OD-6).
//!
//! An agent runs under `__ah-supervise-command-tree`, a child subreaper that
//! retires every descendant when the agent's command ends
//! (`crates/ah-proc-contain/src/command_supervisor.rs`). A daemon that an
//! `ah` command inside that tree spawns double-forks and calls `setsid`, but
//! the subreaper still adopts it, so the host's shared daemon died with the
//! one session whose agent happened to start it
//! (`issues/2026-11-03-a-daemon-auto-spawned-inside-an-agent-session-dies-when-that-session-ends.org`).
//!
//! The session's recorder is the supervisor's parent, outside the tree, so a
//! daemon it starts is adopted by the recorder's own ancestors instead. The
//! first recorder in a chain of nested sessions advertises its IPC socket in
//! [`SPAWN_SOCKET_ENV`] and its pid in [`SPAWN_OWNER_PID_ENV`]
//! ([`advertise_recorder`]); every process below it inherits both, and a
//! daemon spawn there asks that recorder instead of forking
//! ([`DaemonSpawnRoute::request_spawn`]). The recorder starts the daemon it
//! would start for itself, from the host's current build, so a process in the
//! session can choose when a daemon starts but not what runs.
//!
//! The recorder process itself, whose pid the owner variable names, spawns
//! directly. The daemon's environment drops both variables
//! (`crate::spawn`), so sessions the daemon launches advertise their own.

use std::path::{Path, PathBuf};

/// The IPC socket of the recorder that starts daemons for its session tree.
pub const SPAWN_SOCKET_ENV: &str = "AH_DAEMON_SPAWN_SOCKET";
/// The pid of that recorder: the one process that spawns directly.
pub const SPAWN_OWNER_PID_ENV: &str = "AH_DAEMON_SPAWN_OWNER_PID";
/// The PID file of the daemon that recorder starts. A spawn of any other
/// daemon (a test's, an isolated `AH_HOME`'s) is not routed: it is not the
/// host's shared daemon, and the recorder would start the wrong one.
pub const SPAWN_PID_FILE_ENV: &str = "AH_DAEMON_SPAWN_PID_FILE";

/// How long a recorder may take to start a daemon. It does not wait for the
/// daemon to be ready (the asking client polls the PID file for that), so
/// this covers only a fork and exec on a loaded host.
#[cfg(unix)]
const SPAWN_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Make the calling recorder the daemon spawner of its session tree, unless
/// an enclosing session's recorder already is one for the same daemon. Call
/// it before the agent starts, so the agent's environment carries the route.
///
/// A session of another daemon (an isolated `AH_HOME`, a test run inside a
/// developer's session) advertises its own route: the enclosing recorder
/// would start the wrong daemon. Its subtree then loses the enclosing route,
/// which only matters for a spawn of the enclosing daemon from inside the
/// nested session.
pub fn advertise_recorder(socket: &Path, daemon_pid_file: &Path) {
    let enclosing = std::env::var_os(SPAWN_SOCKET_ENV).is_some_and(|value| !value.is_empty());
    if enclosing
        && std::env::var_os(SPAWN_PID_FILE_ENV).as_deref() == Some(daemon_pid_file.as_os_str())
    {
        return;
    }
    std::env::set_var(SPAWN_SOCKET_ENV, socket);
    std::env::set_var(SPAWN_OWNER_PID_ENV, std::process::id().to_string());
    std::env::set_var(SPAWN_PID_FILE_ENV, daemon_pid_file);
}

/// A daemon spawn that must go through the session's recorder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonSpawnRoute {
    socket: PathBuf,
}

impl DaemonSpawnRoute {
    /// The route this process must use to start the daemon whose PID file is
    /// `pid_file`, or `None` when it may spawn that daemon itself: no recorder
    /// advertised a route, this process is that recorder, or the recorder
    /// starts another daemon.
    pub fn for_daemon(pid_file: &Path) -> Option<Self> {
        let routed_pid_file = std::env::var_os(SPAWN_PID_FILE_ENV).map(PathBuf::from)?;
        if routed_pid_file != pid_file {
            return None;
        }
        Self::from_values(
            std::env::var_os(SPAWN_SOCKET_ENV).map(PathBuf::from),
            std::env::var(SPAWN_OWNER_PID_ENV).ok(),
            std::process::id(),
        )
    }

    fn from_values(
        socket: Option<PathBuf>,
        owner_pid: Option<String>,
        own_pid: u32,
    ) -> Option<Self> {
        if !cfg!(unix) {
            // The recorder IPC socket is Unix-only; Windows is LU-W1's.
            return None;
        }
        let socket = socket.filter(|socket| !socket.as_os_str().is_empty())?;
        let owner = owner_pid.and_then(|pid| pid.trim().parse::<u32>().ok());
        (owner != Some(own_pid)).then_some(Self { socket })
    }

    /// The recorder socket the request goes to.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Ask the recorder to start the daemon, and wait until it has spawned
    /// one (not until the daemon is ready).
    #[cfg(unix)]
    pub fn request_spawn(&self) -> anyhow::Result<()> {
        let refuse = |detail: String| {
            anyhow::anyhow!(
                "cannot start the Agent Harbor daemon from inside an agent session: \
                 the session's recorder at {} did not start it ({detail}). A daemon \
                 started from here would end with this session; start it outside \
                 the session, or run `ah server autostart` once so the service \
                 manager starts it",
                self.socket.display()
            )
        };
        let response =
            ah_recorder::ipc::request_daemon_spawn_blocking(&self.socket, SPAWN_REQUEST_TIMEOUT)
                .map_err(|error| refuse(error.to_string()))?;
        match response.error_message() {
            None => Ok(()),
            Some(message) => Err(refuse(message)),
        }
    }

    /// Windows has no route (see [`Self::from_values`]).
    #[cfg(not(unix))]
    pub fn request_spawn(&self) -> anyhow::Result<()> {
        anyhow::bail!("daemon spawn routing is not supported on this platform")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_below_the_advertising_recorder_is_routed() {
        let socket = Some(PathBuf::from("/run/user/1/rec-x/s"));
        let routed = DaemonSpawnRoute::from_values(socket.clone(), Some("41".into()), 42);
        if cfg!(unix) {
            assert_eq!(routed.map(|route| route.socket), socket.clone());
        } else {
            assert_eq!(routed, None);
        }
        // The recorder itself spawns directly.
        assert_eq!(
            DaemonSpawnRoute::from_values(socket, Some("42".into()), 42),
            None
        );
        // No recorder advertised a route.
        assert_eq!(
            DaemonSpawnRoute::from_values(None, Some("41".into()), 42),
            None
        );
        assert_eq!(
            DaemonSpawnRoute::from_values(Some(PathBuf::new()), None, 42),
            None
        );
    }
}
