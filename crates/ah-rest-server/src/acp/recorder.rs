// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//! Recorder/command-trace bridge scaffolding for ACP (Milestone 5).
//!
//! This module will eventually translate recorder/command-trace events into ACP
//! `session/update` payloads and construct follower commands (`ah
//! show-sandbox-execution ...`) for IDEs. The current implementation only
//! provides helpers to format the follower CLI invocation so higher layers can
//! reuse a single source of truth.

/// Build the canonical follower command that IDEs should run to attach to a
/// sandbox execution. When a session socket path is known, include it
/// explicitly so clients don't rely on inherited environment.
pub fn follower_command(
    execution_id: &str,
    session_id: &str,
    original_cmd: &str,
    session_socket: Option<&str>,
) -> String {
    let mut parts = vec![
        "ah".to_string(),
        "show-sandbox-execution".to_string(),
        format!("\"{}\"", original_cmd.replace('"', "\\\"")),
        "--id".to_string(),
        execution_id.to_string(),
        "--session".to_string(),
        session_id.to_string(),
    ];

    if let Some(sock) = session_socket {
        parts.push("--session-socket".to_string());
        parts.push(sock.to_string());
    }

    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies that follower_command builds the expected CLI invocation string.
    #[test]
    #[serial_test::parallel(env)]
    fn follower_command_formats_expected_invocation() {
        let cmd = follower_command("exec-123", "sess-abc", "make test", Some("/tmp/sock"));
        assert!(cmd.contains("show-sandbox-execution"));
        assert!(cmd.contains("--id exec-123"));
        assert!(cmd.contains("--session sess-abc"));
        assert!(cmd.contains("--session-socket /tmp/sock"));
        assert!(cmd.contains("make test"));
    }
}
