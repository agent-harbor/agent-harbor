// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's provider for the ReproOS conformance scenario `agent-v1`.
//!
//! Run by the ReproOS conformance harness (`repro-agent-conformance --
//! <this binary>`), which sets the invocation environment, plays the user
//! at the consent surface, and judges the run from the host's records. See
//! `ah_reproos_protocol::conformance` for the scenario.

/// Write the scenario's result line. This is the provider's protocol
/// output (the harness reads `conformance-done` from stdout), not logging,
/// so it goes straight to the stdout handle.
fn report(line: &str) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    // If stdout is gone the harness cannot read the verdict line anyway;
    // the exit status still carries the outcome.
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    use ah_reproos_protocol::client::ClientError;
    use ah_reproos_protocol::conformance::{DONE_MARKER, Invocation, ScenarioError, run_agent_v1};
    let result = Invocation::from_lookup(|name| std::env::var(name).ok()).and_then(|inv| {
        let stream = std::os::unix::net::UnixStream::connect(&inv.socket)
            .map_err(|e| ScenarioError::Client(ClientError::Io(e)))?;
        run_agent_v1(&inv, stream)
    });
    match result {
        Ok(()) => {
            report(DONE_MARKER);
            std::process::ExitCode::SUCCESS
        }
        Err(e) => {
            report(&format!("conformance-failed: {e}"));
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    // The host's sockets are Unix domain sockets; ReproOS is Linux.
    report("conformance-failed: the provider socket needs a Unix platform");
    std::process::ExitCode::FAILURE
}
