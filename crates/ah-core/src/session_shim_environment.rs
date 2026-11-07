// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The environment a session gives its agent's processes, which a process
//! started outside that session must not inherit: a daemon (auto-spawned, or
//! handed over by an activation) and an older build started from a newer
//! session (`specs/Live-Upgrades.md` § Running an older build).
//!
//! An `ah` started from inside a session runs under that session's
//! command-trace shim (the preload variables), reports to its recorder and
//! its endpoints, carries the session's markers, and inherits the runner's
//! agent file. Inherited by a daemon, each of these misroutes something:
//!
//! - the shim reports the daemon's own commands to the session, and an older
//!   build under a newer build's shim loads both shims and its command
//!   supervisor spins;
//! - the spawn route makes every recorder the daemon launches skip
//!   advertising its own, so daemon spawns inside those sessions go to the
//!   original recorder, which may be gone (`specs/Live-Upgrades.md` OD-6);
//! - the recorder's endpoints (notifications, the task manager, remote
//!   command execution, the safety-prompt gate) are what sessions the daemon
//!   launches fall back to, so they would reach the outer session's sockets;
//! - `AH_SESSION_ID` tags a process for that session's crash-recovery sweep,
//!   which matches it in the kernel environment and could end the daemon;
//! - the runner's agent file is the outer session's record to claim.
//!
//! [`remove_session_shim_environment`] withholds all of it from a command
//! about to be spawned, and [`is_session_shim_variable`] is the test for an
//! environment built by hand.

use std::ffi::{OsStr, OsString};

/// Variables a session sets for its agent's processes, by name.
pub const SESSION_SHIM_VARIABLES: &[&str] = &[
    // The command-trace shim, preloaded into every process of the session.
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    // The shim's hook switches.
    "STACKABLE_HOOKS_LOG",
    "STACKABLE_HOOKS_FORK_PROBE_DIR",
    // The session markers.
    "AH_SESSION_ID",
    // The recorder and its endpoints.
    "AH_RECORDER_IPC_SOCKET",
    "AH_TASK_MANAGER_SOCKET",
    "AH_TASK_MANAGER_DIRECT_SOCKET",
    "AH_NOTIFICATION_SOCKET",
    "AH_NOTIFICATION_SINK_SOCKET",
    "AH_REMOTE_COMMAND_EXEC_SOCKET",
    "AH_SAFETY_PROMPT_SOCKET",
    // The recorder's daemon-spawn route: a daemon is outside every session,
    // and the sessions it launches advertise their own.
    "AH_DAEMON_SPAWN_SOCKET",
    "AH_DAEMON_SPAWN_OWNER_PID",
    "AH_DAEMON_SPAWN_PID_FILE",
    // The runner's agent file, which only the launch it started may claim.
    "AH_RUNNER_AGENT_FILE",
];

/// Prefixes of the variables a session sets for its agent's processes: the
/// command-trace shim's own (`AH_CMDTRACE_SOCKET`, `AH_CMDTRACE_LOG`, …) and
/// the session's filesystem branch (`AH_BRANCH_ID`, `AH_BRANCH_PATH`).
pub const SESSION_SHIM_PREFIXES: &[&str] = &["AH_CMDTRACE_", "AH_BRANCH_"];

/// Whether the variable `key` is one a session sets for its agent's
/// processes.
pub fn is_session_shim_variable(key: &OsStr) -> bool {
    let key = key.to_string_lossy();
    SESSION_SHIM_VARIABLES.contains(&key.as_ref())
        || SESSION_SHIM_PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

/// The session variables among `keys`.
pub fn session_shim_variables_in(keys: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    keys.into_iter().filter(|key| is_session_shim_variable(key)).collect()
}

/// Withhold from `command` every session variable this process has, so that
/// what it spawns starts outside the session it runs in.
pub fn remove_session_shim_environment(command: &mut std::process::Command) {
    for key in session_shim_variables_in(std::env::vars_os().map(|(key, _)| key)) {
        command.env_remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shim's preload and switches, its own variables, the session
    /// markers, the recorder's endpoints and spawn route, the branch and the
    /// agent file are session variables; anything else is not.
    #[test]
    fn session_variables_are_the_shim_markers_endpoints_and_agent_file() {
        let session = [
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "AH_CMDTRACE_SOCKET",
            "AH_CMDTRACE_LOG",
            "AH_CMDTRACE_PARENT_SOCKET",
            "STACKABLE_HOOKS_LOG",
            "STACKABLE_HOOKS_FORK_PROBE_DIR",
            "AH_SESSION_ID",
            "AH_RECORDER_IPC_SOCKET",
            "AH_TASK_MANAGER_SOCKET",
            "AH_TASK_MANAGER_DIRECT_SOCKET",
            "AH_NOTIFICATION_SOCKET",
            "AH_NOTIFICATION_SINK_SOCKET",
            "AH_REMOTE_COMMAND_EXEC_SOCKET",
            "AH_SAFETY_PROMPT_SOCKET",
            "AH_DAEMON_SPAWN_SOCKET",
            "AH_DAEMON_SPAWN_OWNER_PID",
            "AH_DAEMON_SPAWN_PID_FILE",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "AH_RUNNER_AGENT_FILE",
        ];
        let other = [
            "PATH",
            "HOME",
            "AH_ACTIVATION_STORE",
            "AH_CMDTRACE",
            "AH_HOME",
        ];
        let found = session_shim_variables_in(session.iter().chain(&other).map(OsString::from));
        assert_eq!(found, session.map(OsString::from));
    }
}
