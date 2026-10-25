// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a user-facing CLI subcommand; diagnostics go to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! `ah agent request-domain` — the agent-facing dynamic network-domain request.
//!
//! Per `specs/Sandboxing/Egress-Broker.md`, this GRANTS egress to a
//! network domain rather than performing the connection: it resolves the ONE
//! request broker socket from `AH_SUDO_SOCKET` (set in the agent env when the
//! broker is armed for sudo and/or domains — EG2a consolidated the egress
//! request onto this socket), sends the request (carrying the `--reason`),
//! BLOCKS until a human approves or denies, and exits `0` on approval or non-zero
//! on denial/error. On approval the agent then **retries the connection** itself
//! — the resolver now resolves the host and its egress is allowed.

use std::io::Write;

use ah_egress_broker::request_domain;
use clap::Args;

/// Arguments for `ah agent request-domain`.
#[derive(Args, Clone, Debug)]
pub struct RequestDomainArgs {
    /// The network domain (fully-qualified hostname, or `*.suffix` wildcard) to
    /// request egress to (e.g. `--host api.example.com`).
    #[arg(long, value_name = "FQDN")]
    pub host: String,

    /// A specific human-facing justification shown in the approval prompt.
    #[arg(long, value_name = "TEXT")]
    pub reason: String,

    /// Working directory the request is made from (defaults to the current dir).
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<String>,

    /// Emit a structured JSON result instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

impl RequestDomainArgs {
    /// Send the grant request and block until the user decides. Returns the
    /// process exit status to propagate: `0` on grant, non-zero on denial/error.
    pub fn run(self) -> i32 {
        let result = request_domain(&self.host, &self.reason, self.cwd.as_deref());

        if self.json {
            let payload = serde_json::json!({
                "granted": result.granted,
                "host": self.host,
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
            let _ = writeln!(
                std::io::stderr(),
                "request-domain denied: {}",
                result.message
            );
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
        // With no request broker socket, request_domain must fail closed (the ONE
        // socket is `AH_SUDO_SOCKET` since EG2a).
        let socket_env = ah_egress_broker::SOCKET_ENV;
        let prev = std::env::var(socket_env).ok();
        std::env::remove_var(socket_env);
        let result = request_domain("api.example.com", "diagnostics", None);
        assert!(!result.granted);
        assert_ne!(result.status, 0);
        if let Some(v) = prev {
            std::env::set_var(socket_env, v);
        }
    }
}
