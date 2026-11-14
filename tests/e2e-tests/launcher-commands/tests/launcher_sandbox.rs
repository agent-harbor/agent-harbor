// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests verifying that sandbox and MCP flags are correctly wired through
//! clap and visible in `ah codex --help` output.

use ah_process_output::ReliableOutput;
use std::process::Command;

use launcher_commands_e2e::resolve_ah_bin;

/// Run `ah codex --help` and return its stdout as a String.
///
/// Panics if the command fails to execute or exits with a non-zero status.
fn codex_help_output() -> String {
    let ah_bin = resolve_ah_bin();
    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .env("NO_COLOR", "1")
        .reliable_output()
        .unwrap_or_else(|e| panic!("Failed to run ah binary at {:?}: {}", ah_bin, e));

    assert!(
        output.status.success(),
        "ah codex --help failed with exit code {:?}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr),
    );

    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn test_codex_help_shows_sandbox_flags() {
    let help = codex_help_output();

    assert!(
        help.contains("--no-sandbox"),
        "Expected --no-sandbox in help output"
    );
    assert!(
        help.contains("--allow-network"),
        "Expected --allow-network in help output"
    );
    assert!(
        help.contains("--allow-containers"),
        "Expected --allow-containers in help output"
    );
    assert!(
        help.contains("--sandbox-type"),
        "Expected --sandbox-type in help output"
    );
}

#[test]
fn test_codex_help_shows_mcp_flags() {
    let help = codex_help_output();

    assert!(
        help.contains("--github"),
        "Expected --github in help output"
    );
    assert!(
        help.contains("--puppeteer"),
        "Expected --puppeteer in help output"
    );
    assert!(
        help.contains("--context7"),
        "Expected --context7 in help output"
    );
}
