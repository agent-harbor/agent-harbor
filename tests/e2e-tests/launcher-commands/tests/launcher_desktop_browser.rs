// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests verifying that desktop, browser, and web flags appear in help output.

use ah_process_output::ReliableOutput;
use std::process::Command;

use launcher_commands_e2e::resolve_ah_bin;

#[test]
fn test_codex_help_shows_desktop_flag() {
    let ah_bin = resolve_ah_bin();
    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .reliable_output()
        .expect("Failed to run ah codex --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--desktop"),
        "Missing --desktop flag in help output:\n{stdout}"
    );
}

#[test]
fn test_codex_help_shows_browser_flag() {
    let ah_bin = resolve_ah_bin();
    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .reliable_output()
        .expect("Failed to run ah codex --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--browser"),
        "Missing --browser flag in help output:\n{stdout}"
    );
}

#[test]
fn test_codex_help_shows_web_flag() {
    let ah_bin = resolve_ah_bin();
    let output = Command::new(&ah_bin)
        .args(["codex", "--help"])
        .reliable_output()
        .expect("Failed to run ah codex --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--web"),
        "Missing --web flag in help output:\n{stdout}"
    );
}
