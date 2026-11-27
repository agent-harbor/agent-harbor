// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The built `ah-update-helper` binary: its portable commands, its usage
//! errors, and (off Windows) the refusal of every Windows command. Runs the
//! real executable; nothing is mocked.

use ah_process_output::ReliableOutput;
use std::process::{Command, Output};

fn helper(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ah-update-helper"))
        .args(args)
        .reliable_output()
        .unwrap()
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim_end().to_string()
}

#[test]
fn print_feed_prints_the_compiled_in_feed() {
    let o = helper(&["check", "--print-feed"]);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(stdout(&o), ah_windows_updater::constants::FEED);
}

#[test]
fn verdict_compare_prints_minus_one_zero_or_one() {
    for (l, r, want) in [
        ("0.7.0", "0.7.1", "-1"),
        ("0.7.1", "0.7.1.0", "0"),
        ("1.0.0", "0.9.9", "1"),
    ] {
        let o = helper(&["verdict", "compare", l, r]);
        assert_eq!(o.status.code(), Some(0));
        assert_eq!(stdout(&o), want);
    }
}

#[test]
fn verdict_sums_prints_one_json_object() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sha256sums/two-x64.txt"
    );
    let o = helper(&["verdict", "sums", "--file", file, "--arch", "x64"]);
    assert_eq!(o.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_str(&stdout(&o)).unwrap();
    assert_eq!(v["ok"], false);
    assert_eq!(v["reason"], "SHA256SUMS: more than one x64 MSI is listed");
    let o = helper(&[
        "verdict",
        "sums",
        "--file",
        "/nonexistent/SHA256SUMS",
        "--arch",
        "x64",
    ]);
    assert_eq!(o.status.code(), Some(14));
}

#[test]
fn usage_errors_exit_two() {
    for args in [
        &[][..],
        &["check"],
        &["apply", "--version", "0.7.1"],
        &["nonsense"],
    ] {
        let o = helper(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(String::from_utf8_lossy(&o.stderr).contains("usage:"));
    }
}

#[cfg(not(windows))]
#[test]
fn windows_commands_refuse_elsewhere() {
    for args in [
        &["check", "--json"][..],
        &["stage"],
        &[
            "apply",
            "--install-dir",
            "C:\\AH",
            "--version",
            "0.7.1",
            "--gui-pid",
            "1",
        ],
        &["verdict", "signature", "--file", "x.msi"],
    ] {
        let o = helper(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&o.stderr).trim_end(),
            "ah-update-helper runs on Windows only"
        );
        assert!(o.stdout.is_empty());
    }
}
