// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The shim client: connect to the broker socket named by `AH_SUDO_SOCKET`,
//! forward the front-end argv + cwd, pass stdio FDs 0/1/2, and return the
//! broker's exit status. This is what the `sudo` stand-in execs.

use std::io::Write;
use std::os::unix::net::UnixStream;

use crate::shim::SOCKET_ENV;
use crate::transport::{BrokerRequest, recv_response, send_request_with_fds};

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

    let request = BrokerRequest {
        args: front_end_argv.to_vec(),
        cwd,
        reason: None,
    };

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
