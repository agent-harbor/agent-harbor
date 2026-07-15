// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim client: connect to the broker socket named by `AH_SUDO_SOCKET`,
//! forward the front-end argv + cwd, pass stdio FDs 0/1/2, and return the
//! broker's exit status. This is what the `sudo` stand-in execs.

use std::io::Write;
use std::os::unix::net::UnixStream;

use crate::shim::SOCKET_ENV;
use crate::transport::{BrokerRequest, RequestKind, recv_response, send_request_with_fds};

/// Structured outcome of an `ah agent request-sudo` grant request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantResult {
    /// Whether the broker granted permission for the command.
    pub granted: bool,
    /// Process exit status the CLI should propagate (0 on grant, non-zero else).
    pub status: i32,
    /// Human-readable message: the granted scope, or the denial reason.
    pub message: String,
}

/// Resolve the broker socket from `AH_SUDO_SOCKET`. Returns the value or an
/// error message suitable for the user when the broker is unavailable.
fn resolve_socket() -> Result<String, String> {
    match std::env::var(SOCKET_ENV) {
        Ok(v) if !v.is_empty() => Ok(v),
        _ => Err(format!(
            "{SOCKET_ENV} is not set; the sudo broker is not armed for this session"
        )),
    }
}

/// Send a `request-sudo` grant request to the broker and BLOCK until the user
/// decides. `command` is the shell-style command the agent wants to run with
/// `sudo` (e.g. `systemctl restart docker`); `reason` is the human-facing
/// justification surfaced in the approval prompt; `cwd` is the working dir the
/// command would run in.
///
/// On grant the broker records a session-scoped allow so a subsequent
/// `sudo <command>` via the PATH shim runs without re-prompting; this call does
/// NOT run the command itself (per the spec, request-sudo grants permission).
pub fn request_sudo(command: &str, reason: &str, cwd: Option<&str>) -> GrantResult {
    let socket = match resolve_socket() {
        Ok(s) => s,
        Err(message) => {
            return GrantResult {
                granted: false,
                status: 1,
                message,
            };
        }
    };

    // Split the command into argv the broker's front-end parser understands.
    // argv[0] is a synthetic "sudo" so the parser (which skips argv[0]) sees the
    // same shape as a real `sudo <cmd>` invocation.
    let mut args = vec!["sudo".to_string()];
    match shlex::split(command) {
        Some(tokens) if !tokens.is_empty() => args.extend(tokens),
        _ => {
            return GrantResult {
                granted: false,
                status: 1,
                message: format!("could not parse --command {command:?} into a valid argv"),
            };
        }
    }

    let cwd = cwd
        .map(|c| c.to_string())
        .or_else(|| std::env::current_dir().ok().map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_default();

    let request = RequestKind::Sudo(BrokerRequest {
        args,
        cwd,
        reason: Some(reason.to_string()),
        grant_only: true,
    });

    let mut stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(e) => {
            return GrantResult {
                granted: false,
                status: 1,
                message: format!("sudo broker unavailable: {e}"),
            };
        }
    };

    // The broker requires stdio FDs on every request; the grant path does not
    // use them (it never runs the command), but the wire protocol expects them.
    let fds = [0, 1, 2];
    if let Err(e) = send_request_with_fds(&stream, &request, &fds) {
        return GrantResult {
            granted: false,
            status: 1,
            message: format!("sudo broker request failed: {e}"),
        };
    }

    let response = match recv_response(&mut stream) {
        Ok(r) => r,
        Err(e) => {
            return GrantResult {
                granted: false,
                status: 1,
                message: format!("sudo broker did not respond: {e}"),
            };
        }
    };

    let granted = response.status == 0;
    let message = response.error.unwrap_or_else(|| {
        if granted {
            "granted".to_string()
        } else {
            "denied".to_string()
        }
    });
    let status = if response.status < 0 {
        128 + response.status.abs()
    } else {
        response.status
    };
    GrantResult {
        granted,
        status,
        message,
    }
}

/// Write a line to stderr, the shim's user-facing error channel (it stands in
/// for `sudo`'s own stderr). Uses `writeln!` rather than `eprintln!` to comply
/// with the workspace's logging-method lint.
fn warn(msg: impl AsRef<str>) {
    let _ = writeln!(std::io::stderr(), "{}", msg.as_ref());
}

/// Run the client path with the given front-end argv (argv[0] == "sudo").
///
/// Returns the exit status to propagate. On any transport error this returns a
/// non-zero status and prints to stderr — the shim must never silently succeed.
pub fn run_client(front_end_argv: &[String]) -> i32 {
    let socket = match std::env::var(SOCKET_ENV) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            warn(format!(
                "{SOCKET_ENV} is not set; sudo broker is unavailable"
            ));
            return 1;
        }
    };

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let request = RequestKind::Sudo(BrokerRequest {
        args: front_end_argv.to_vec(),
        cwd,
        reason: None,
        grant_only: false,
    });

    let mut stream = match UnixStream::connect(&socket) {
        Ok(s) => s,
        Err(e) => {
            warn(format!("sudo broker unavailable: {e}"));
            return 1;
        }
    };

    // Pass the client's own stdin/stdout/stderr to the broker.
    let fds = [0, 1, 2];
    if let Err(e) = send_request_with_fds(&stream, &request, &fds) {
        warn(format!("sudo broker request failed: {e}"));
        return 1;
    }

    let response = match recv_response(&mut stream) {
        Ok(r) => r,
        Err(e) => {
            warn(format!("sudo broker did not respond: {e}"));
            return 1;
        }
    };

    if let Some(err) = &response.error {
        if !err.is_empty() {
            warn(err);
        }
    }

    let mut status = response.status;
    if status < 0 {
        status = 128 + status.abs();
    }
    status
}
