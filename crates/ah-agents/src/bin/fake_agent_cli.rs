// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hermetic stand-in for an agent CLI, used by the adapter contract tests.
//!
//! A test installs this binary under the name the adapter expects (via
//! [`ah_agents::fake_agent_cli::install`]) together with a JSON spec that says
//! what to log and what to replay on stdout. Everything the fake does lives in
//! [`ah_agents::fake_agent_cli`]; this is only the entry point.
//!
//! It is a native executable rather than a `#!/bin/sh` script because a shebang
//! script is not a runnable image on Windows — see the module docs for why the
//! `.cmd` alternatives are worse.

use std::io::Write;

fn main() -> std::process::ExitCode {
    match ah_agents::fake_agent_cli::run_installed() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            // Diagnose on stderr, never on stdout: stdout is the replayed agent
            // stream the adapter under test parses. Written through an explicit
            // handle rather than `eprintln!`, which the workspace disallows (see
            // specs/Public/Logging-Guidelines.md); a fixture binary has no
            // tracing subscriber, and the failing test needs this text in the
            // captured stderr it reports.
            let _ = writeln!(std::io::stderr(), "fake_agent_cli: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
