// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for the `--acp` flag on direct launcher commands.
//!
//! Verifies that `--acp` appears in the `--help` output of every agent launcher.

use ah_process_output::ReliableOutput;
use std::process::Command;

use launcher_commands_e2e::resolve_ah_bin;

/// Verify --acp flag is present in all agent launcher help outputs.
#[test]
fn test_acp_flag_in_all_launchers() {
    let ah_bin = resolve_ah_bin();
    let agents = [
        "codex", "claude", "copilot", "gemini", "goose", "amp", "cursor", "opencode", "qwen",
        "agy", "grok",
    ];

    for agent in agents {
        let output = Command::new(&ah_bin)
            .args([agent, "--help"])
            .reliable_output()
            .unwrap_or_else(|e| panic!("Failed to run ah {agent} --help: {e}"));
        assert!(output.status.success(), "ah {agent} --help failed");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("--acp"),
            "Missing --acp flag in ah {agent} --help output:\n{stdout}"
        );
    }
}
