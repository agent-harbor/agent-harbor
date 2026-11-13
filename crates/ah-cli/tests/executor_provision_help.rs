// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M26 verification test: `ah executor provision --help` shows the
//! subcommand with all documented flags (`--host`, `--port`,
//! `--identity-file`, `--winrm`, `--setup-zfs`, `--setup-btrfs`,
//! `--enroll`, `--access-point`, `--skip-verify`).
//!
//! This test invokes the `ah` binary built by Cargo and asserts the
//! generated `--help` output for the provisioning subcommand contains
//! every flag listed in the M26 deliverables.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use std::process::Command;

/// `integration_ah_executor_provision_subcommand_registered`:
/// verify `ah executor provision --help` succeeds and advertises every
/// flag required by the M26 milestone (host, port, identity-file, winrm,
/// setup-zfs, setup-btrfs, enroll, access-point, skip-verify).
#[test]
fn integration_ah_executor_provision_subcommand_registered() {
    let ah_bin = assert_cmd::cargo::cargo_bin!("ah");
    let output = Command::new(ah_bin)
        .args(["executor", "provision", "--help"])
        .reliable_output()
        .expect("ah binary should run --help");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    assert!(
        output.status.success(),
        "ah executor provision --help failed:\nstdout: {}\nstderr: {}",
        stdout,
        stderr
    );

    // Flags from the M26 spec — each must appear in --help output.
    for flag in [
        "--host",
        "--port",
        "--identity-file",
        "--winrm",
        "--setup-zfs",
        "--setup-btrfs",
        "--enroll",
        "--access-point",
        "--skip-verify",
    ] {
        assert!(
            stdout.contains(flag),
            "missing flag '{}' in --help output:\n{}",
            flag,
            stdout
        );
    }
}

/// Verify `ah executor --help` lists `provision` as a subcommand.
#[test]
fn integration_ah_executor_provision_visible_in_executor_help() {
    let ah_bin = assert_cmd::cargo::cargo_bin!("ah");
    let output = Command::new(ah_bin)
        .args(["executor", "--help"])
        .reliable_output()
        .expect("ah binary should run executor --help");

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "ah executor --help failed: {}",
        stdout
    );
    assert!(
        stdout.contains("provision"),
        "executor --help should list 'provision' subcommand:\n{}",
        stdout
    );
}
