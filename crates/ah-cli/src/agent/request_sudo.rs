// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a user-facing CLI subcommand; diagnostics go to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! `ah agent request-sudo` — the agent-facing dynamic privilege request.
//!
//! Per `specs/Sandboxing/Sudo-Broker.md` ("Agent-facing interface"), this
//! GRANTS permission for a privileged command rather than running it: it
//! resolves the broker socket from `AH_SUDO_SOCKET`, sends the request (carrying
//! the human-facing `--reason`), BLOCKS until a human approves or denies, and
//! exits `0` on approval (printing the granted scope) or non-zero on denial
//! (printing the reason). The agent then runs `sudo <cmd>` itself, which the
//! PATH shim now lets through. An allowlisted command needs no request at all.

use std::io::Write;

use ah_sudo_broker::request_sudo;
use clap::Args;

/// Arguments for `ah agent request-sudo`.
#[derive(Args, Clone, Debug)]
pub struct RequestSudoArgs {
    /// The privileged command to request permission for, exactly as it would be
    /// run with `sudo` (e.g. `--command 'systemctl restart docker'`).
    #[arg(long, value_name = "CMD")]
    pub command: String,

    /// A specific human-facing justification shown in the approval prompt.
    #[arg(long, value_name = "TEXT")]
    pub reason: String,

    /// Working directory the command would run in (defaults to the current dir).
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<String>,

    /// Emit a structured JSON result instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

impl RequestSudoArgs {
    /// Send the grant request and block until the user decides. Returns the
    /// process exit status to propagate: `0` on grant, non-zero on denial /
    /// error (the caller exits the process with this code).
    pub fn run(self) -> i32 {
        let result = request_sudo(&self.command, &self.reason, self.cwd.as_deref());

        if self.json {
            let payload = serde_json::json!({
                "granted": result.granted,
                "command": self.command,
                "reason": self.reason,
                "status": result.status,
                "message": result.message,
            });
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string())
            );
        } else if result.granted {
            let _ = writeln!(std::io::stdout(), "{}", result.message);
        } else {
            let _ = writeln!(std::io::stderr(), "request-sudo denied: {}", result.message);
        }

        result.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial(env)]
    fn unset_socket_denies_nonzero() {
        let _env = crate::test_env::EnvSnapshot::take();
        // With no broker socket, request_sudo must fail closed (non-zero).
        let prev = std::env::var("AH_SUDO_SOCKET").ok();
        std::env::remove_var("AH_SUDO_SOCKET");
        let result = request_sudo("id", "diagnostics", None);
        assert!(!result.granted);
        assert_ne!(result.status, 0);
        if let Some(v) = prev {
            std::env::set_var("AH_SUDO_SOCKET", v);
        }
    }
}
