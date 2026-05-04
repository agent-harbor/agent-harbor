// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared utilities for building snapshot commands across different agent implementations

/// Build a snapshot command string with recorder socket parameter if available
pub fn build_snapshot_command(base_command: &str) -> String {
    if let Ok(recorder_socket) = std::env::var("AH_RECORDER_IPC_SOCKET") {
        append_arg_before_stderr_redirection(
            base_command,
            &format!("--recorder-socket {}", recorder_socket),
        )
    } else {
        base_command.to_string()
    }
}

pub fn append_arg_before_stderr_redirection(command: &str, arg: &str) -> String {
    if let Some(idx) = command.find(" 2>") {
        format!("{} {}{}", &command[..idx], arg, &command[idx..])
    } else {
        format!("{} {}", command, arg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Mutex to serialize tests that modify the environment variable
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Verifies command unchanged when no recorder socket env var.
    #[test]
    fn test_build_snapshot_command_without_socket() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var("AH_RECORDER_IPC_SOCKET");
        assert_eq!(
            build_snapshot_command("ah agent fs snapshot"),
            "ah agent fs snapshot"
        );
    }

    /// Verifies recorder socket appended when env var present.
    #[test]
    fn test_build_snapshot_command_with_socket() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("AH_RECORDER_IPC_SOCKET", "/tmp/test.sock");
        let result = build_snapshot_command("ah agent fs snapshot");
        std::env::remove_var("AH_RECORDER_IPC_SOCKET");
        assert_eq!(
            result,
            "ah agent fs snapshot --recorder-socket /tmp/test.sock"
        );
    }

    /// Verifies recorder socket is inserted before stderr redirection so later
    /// options do not become trailing hook payload.
    #[test]
    fn test_build_snapshot_command_inserts_socket_before_stderr_redirection() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::set_var("AH_RECORDER_IPC_SOCKET", "/tmp/test.sock");
        let result = build_snapshot_command("ah agent fs snapshot 2>/dev/null");
        std::env::remove_var("AH_RECORDER_IPC_SOCKET");
        assert_eq!(
            result,
            "ah agent fs snapshot --recorder-socket /tmp/test.sock 2>/dev/null"
        );
    }
}
