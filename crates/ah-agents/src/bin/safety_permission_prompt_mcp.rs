// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's **MCP permission-prompt server** for headless third-party
//! agent sessions.
//!
//! A stdio Model Context Protocol server (newline-delimited JSON-RPC 2.0,
//! following the in-repo precedent in
//! [`extensions_fixture_mcp`](extensions_fixture_mcp.rs)) exposing exactly one tool,
//! `permission_prompt`. Claude Code is launched with
//! `--permission-prompt-tool mcp__ah-safety__permission_prompt` and calls it
//! for every tool call that still needs approval in `-p`; the answer comes
//! from the same gate the interactive native-TUI driver asks
//! (`specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts").
//!
//! The decision itself lives in [`ah_agents::safety_permission_prompt`],
//! which also documents the measured wire shape and what of it is
//! unmeasured. This binary is the transport plus the two things a process
//! needs that a library must not decide for itself: where its own log goes,
//! and what to do when it cannot be configured.
//!
//! **Logging goes to a file, never to a stream.** Stdout is the JSON-RPC
//! channel, so anything printed there corrupts the protocol; stderr is read
//! by Claude Code as the server's diagnostics and is lost with the session.
//! `ah_logging::init_to_standard_file` is neither.
//!
//! **A configuration it cannot read is fatal, not degraded.** A server that
//! started without a session state directory would answer every prompt
//! `deny`, which looks exactly like a working gate refusing — and Claude
//! Code would go on asking it. Exiting instead makes the misconfiguration
//! visible at launch, in the place that can still fix it.

use std::io::BufReader;

use ah_agents::safety_permission_prompt::{PermissionPromptServer, serve_stdio};

fn main() {
    // A log that could not be opened is not a reason to leave the session
    // without its permission-prompt host: every decision is also appended to
    // the session's own decision log, which is the record the spec requires.
    let _logging = ah_logging::init_to_standard_file(
        "ah-safety-permission-prompt",
        ah_logging::Level::INFO,
        ah_logging::LogFormat::Plaintext,
    );

    let server = match PermissionPromptServer::from_env() {
        Ok(server) => server,
        Err(reason) => refuse_to_start(&reason),
    };
    serve_stdio(
        &server,
        BufReader::new(std::io::stdin().lock()),
        std::io::stdout().lock(),
    );
}

/// Report a configuration this server cannot start on, and exit.
///
/// The message goes to **stderr** as well as to the log, which
/// `specs/Logging-Guidelines.md` § "CLI Output" sanctions for an
/// initialization failure: an MCP server's stderr is the channel the client
/// surfaces to whoever launched it, and whoever launched this one is the only
/// party that can fix a missing session state directory. Stdout stays the
/// JSON-RPC channel and is never written here.
#[allow(clippy::disallowed_methods)] // operator-facing startup failure (see Logging-Guidelines)
fn refuse_to_start(reason: &str) -> ! {
    let message = format!(
        "ah safety permission-prompt server: refusing to start: {reason}. Claude Code \
         must not be pointed at a permission-prompt host that cannot read the session \
         it is deciding for."
    );
    tracing::error!("{message}");
    eprintln!("{message}");
    std::process::exit(2);
}
