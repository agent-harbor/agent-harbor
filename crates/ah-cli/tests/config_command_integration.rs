// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::process::{Command, Output};
use tempfile::TempDir;
use tracing::warn;

fn ah_cmd(home: &TempDir, test_name: &str) -> Command {
    let log_dir = home.path().join("logs");
    std::fs::create_dir_all(&log_dir).expect("create log dir");
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("AH_HOME", home.path())
        .env("AH_LOG_FILE", log_dir.join(format!("{test_name}.log")));
    cmd
}

fn run_ah(home: &TempDir, test_name: &str, args: &[&str]) -> Output {
    let output = ah_cmd(home, test_name).args(args).output().expect("run ah command");
    let log_path = home.path().join("logs").join(format!("{test_name}.command.log"));
    let log_content = format!(
        "args: {:?}\nstatus: {}\n\nstdout:\n{}\n\nstderr:\n{}\n",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&log_path, log_content).expect("write command log");

    if !output.status.success() {
        let size = std::fs::metadata(&log_path).map(|metadata| metadata.len()).unwrap_or(0);
        warn!(
            test_name,
            log = %log_path.display(),
            size_bytes = size,
            "ah config integration command failed; log available"
        );
    }

    output
}

fn assert_success_stdout_contains(output: Output, expected: &str) {
    assert!(
        output.status.success(),
        "command failed; see per-test command log"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(expected),
        "expected stdout to contain {expected:?}\nstdout:\n{stdout}"
    );
}

/// Verifies the accepted Git-like `ah config` forms at the CLI boundary:
/// set, get, show-origin, and delete all operate on the isolated user config.
///
/// @tag cli
/// @tag config
#[test]
fn config_positional_set_get_show_origin_and_delete() {
    let home = TempDir::new().expect("temp AH_HOME");

    assert_success_stdout_contains(
        run_ah(&home, "config_set", &["config", "ui", "webui"]),
        "Set ui=webui",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_get", &["config", "ui"]),
        "ui=\"webui\"",
    );

    assert_success_stdout_contains(
        run_ah(
            &home,
            "config_show_origin",
            &["config", "--show-origin", "ui"],
        ),
        "ui=\"webui\" (from user)",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_delete", &["config", "ui", "--delete"]),
        "Deleted ui from user scope",
    );

    assert_success_stdout_contains(
        run_ah(&home, "config_get_deleted", &["config", "ui"]),
        "Configuration key 'ui' not found",
    );
}

/// Verifies the obsolete `ah completions --shell` command has been removed in
/// favor of `ah shell-completion script <shell>`.
///
/// @tag cli
/// @tag shell-completion
#[test]
fn obsolete_completions_command_is_removed() {
    let home = TempDir::new().expect("temp AH_HOME");

    let output = run_ah(
        &home,
        "obsolete_completions",
        &["completions", "--shell", "bash"],
    );
    assert!(
        !output.status.success(),
        "obsolete completions command unexpectedly succeeded"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unrecognized subcommand 'completions'"),
        "expected stderr to mention removed subcommand\nstderr:\n{stderr}"
    );
}
