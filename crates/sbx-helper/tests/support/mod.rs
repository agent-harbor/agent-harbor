// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the `sbx-helper` binary tests share: a workspace, the helper
//! command that runs a marker-writing workload in it, and a log of each run
//! kept on disk (only its path and size are printed, on failure).

// Each test file uses a part of this module.
#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Directory for this run's command logs (kept after the test so a failure
/// can be inspected; never printed inline).
fn log_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sbx-helper-test-logs");
    std::fs::create_dir_all(&dir).expect("create log dir");
    dir
}

/// Write the full output of a helper run to a unique log file and return it.
pub fn write_log(test: &str, output: &Output) -> PathBuf {
    let path = log_dir().join(format!("{test}-{}.log", std::process::id()));
    let body = format!(
        "status: {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::write(&path, body).expect("write log");
    path
}

/// The path and size of a run's log, for a failure message.
pub fn log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    format!("full log: {} ({size} bytes)", path.display())
}

/// A workspace outside `/tmp` (the sandbox replaces `/tmp`), canonical so it
/// can be the sandbox's writable directory as given.
pub struct Workspace {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
}

impl Workspace {
    pub fn new(prefix: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("workspace");
        let root = std::fs::canonicalize(dir.path()).expect("canonical workspace");
        Self { _dir: dir, root }
    }
}

/// `sbx-helper --rw-dir <ws> -C <ws> [flags] -- /bin/sh -c 'echo ran >
/// <ws>/<marker>'`, with logs that are plain text at INFO whatever the
/// caller's environment.
pub fn sbx_helper(workspace: &Path, flags: &[&str], marker: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sbx-helper"));
    command
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .arg("--rw-dir")
        .arg(workspace)
        .arg("-C")
        .arg(workspace)
        .args(flags)
        .arg("--")
        .arg("/bin/sh")
        .arg("-c")
        .arg(format!("echo ran > {}", workspace.join(marker).display()));
    command
}

/// Run `command`, log its output under `test`'s name, and return the output,
/// its stderr as text and the log's path.
pub fn run(test: &str, command: &mut Command) -> (Output, String, PathBuf) {
    let output = command.reliable_output().expect("run sbx-helper");
    let log = write_log(test, &output);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    (output, stderr, log)
}

/// The control a refusal test starts with: the sandbox runs on this host
/// with `flags` (the refused run's flags minus what it is refused for), so
/// the refusal is that and nothing else.
pub fn assert_the_sandbox_runs_here(test: &str, workspace: &Path, flags: &[&str]) {
    let (output, _, log) = run(
        &format!("{test}-control"),
        &mut sbx_helper(workspace, flags, "control"),
    );
    assert!(
        output.status.success() && workspace.join("control").exists(),
        "the sandbox does not run here with {flags:?}; {}",
        log_hint(&log)
    );
}
