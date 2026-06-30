// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session recording verification tests for direct launcher commands.
//!
//! These tests verify that launcher commands have the correct interface for
//! being wrapped by `ah agent record`. They do NOT actually run the full
//! recording pipeline (which requires TUI infrastructure and a multiplexer).
//! Instead they verify prerequisites: correct flags, clean exit behavior,
//! and that all expected launcher subcommands exist.

use std::process::Command;

use launcher_commands_e2e::resolve_ah_bin;

/// Verify that `ah codex` exposes the flags needed for record wrapping.
///
/// When `ah agent record` wraps a launcher command, it needs the command to
/// support `--non-interactive`, `--no-sandbox`, `--cwd`, and `--llm-api`
/// flags. This test confirms they appear in the help output.
#[test]
fn test_codex_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .output()
        .expect("Failed to run ah codex --help");

    assert!(
        output.status.success(),
        "ah codex --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    // Verify key flags needed for record wrapping are present
    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    // Prompt is a positional argument, should appear as [PROMPT] in usage
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that `ah grok` exposes the flags needed for record wrapping.
#[test]
fn test_grok_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["grok", "--help"])
        .output()
        .expect("Failed to run ah grok --help");

    assert!(
        output.status.success(),
        "ah grok --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that `ah agy` exposes the flags needed for record wrapping.
#[test]
fn test_agy_wrappable_by_record() {
    let ah_bin = resolve_ah_bin();

    let output = Command::new(&ah_bin)
        .args(["agy", "--help"])
        .output()
        .expect("Failed to run ah agy --help");

    assert!(
        output.status.success(),
        "ah agy --help failed with exit code {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains("--non-interactive"),
        "Missing --non-interactive flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--no-sandbox"),
        "Missing --no-sandbox flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--cwd"),
        "Missing --cwd flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("--llm-api"),
        "Missing --llm-api flag in help output:\n{stdout}"
    );
    assert!(
        stdout.contains("PROMPT") || stdout.contains("prompt"),
        "Missing PROMPT positional arg in help output:\n{stdout}"
    );
}

/// Verify that all expected agent launcher subcommands exist and respond to --help.
#[test]
fn test_all_agent_launchers_exist() {
    let ah_bin = resolve_ah_bin();

    let agents = [
        "codex", "claude", "copilot", "gemini", "goose", "grok", "amp", "cursor", "opencode",
        "qwen", "agy",
    ];

    for agent in agents {
        let output = Command::new(&ah_bin)
            .args([agent, "--help"])
            .output()
            .unwrap_or_else(|e| panic!("Failed to run ah {} --help: {}", agent, e));

        assert!(
            output.status.success(),
            "ah {} --help failed with exit code {:?}\nstderr: {}",
            agent,
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
