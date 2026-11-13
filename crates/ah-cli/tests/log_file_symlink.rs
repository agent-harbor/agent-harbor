// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah` with a log path that runs through a symlinked directory: a trusted
//! link is followed, an untrusted one stops the command with an error that
//! names the link and the remedy (specs/Logging-Guidelines.md, File Security
//! and Retention).

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// An isolated `AH_HOME` holding `real/` (the link target, at `target_mode`)
/// and `data -> real`, the symlinked stand-in for a Stow- or
/// home-manager-managed data directory.
struct LinkedHome {
    home: TempDir,
    link: PathBuf,
    target: PathBuf,
}

impl LinkedHome {
    fn new(target_mode: u32) -> Self {
        let home = TempDir::new().expect("temp AH_HOME");
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700))
            .expect("chmod AH_HOME");
        let target = home.path().join("real");
        std::fs::create_dir(&target).expect("create link target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(target_mode))
            .expect("chmod link target");
        let link = home.path().join("data");
        symlink(&target, &link).expect("create symlinked data directory");
        Self { home, link, target }
    }

    /// Runs `ah config ui webui` with its log file under the symlink, and
    /// records the command's output in `log`, whose path and size a failing
    /// assertion prints.
    fn run_ah(&self, log: &mut FailureLog) -> Output {
        let output = Command::new(assert_cmd::cargo::cargo_bin!("ah"))
            .env("AH_HOME", self.home.path())
            .env("AH_LOG_FILE", self.link.join("agent-harbor/ah.log"))
            .args(["config", "ui", "webui"])
            .reliable_output()
            .expect("run ah");
        log.output("ah config ui webui", &output);
        output
    }
}

/// A log directory reached through a link the user owns, to a directory only
/// the user can write, is accepted: the command succeeds and logs under the
/// link's target.
///
/// @tag cli
/// @tag logging
/// @spec specs/Logging-Guidelines.md#file-security-and-retention
#[test]
fn ah_accepts_a_log_file_under_a_trusted_symlinked_directory() {
    let mut log = FailureLog::new("log_file_symlink", "trusted");
    let fixture = LinkedHome::new(0o755);
    let output = fixture.run_ah(&mut log);
    assert!(
        output.status.success(),
        "ah refused a trusted symlinked log directory"
    );
    let written = fixture.target.join("agent-harbor/ah.log");
    assert!(written.is_file(), "{} was not created", written.display());
}

/// The same layout with a target other users can write stops the command
/// with an error naming the link, the failed check, and what to change,
/// instead of the raw "Not a directory (os error 20)".
///
/// @tag cli
/// @tag logging
/// @spec specs/Logging-Guidelines.md#file-security-and-retention
#[test]
fn ah_refuses_a_log_file_under_an_untrusted_symlinked_directory() {
    let mut log = FailureLog::new("log_file_symlink", "untrusted");
    let fixture = LinkedHome::new(0o777);
    let output = fixture.run_ah(&mut log);
    assert!(
        !output.status.success(),
        "ah accepted a symlinked log directory whose target is world-writable"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let link: &Path = &fixture.link;
    for needle in [
        link.to_str().expect("UTF-8 temp path"),
        "0777",
        "--log-dir",
        "AH_LOG_FILE",
    ] {
        assert!(stderr.contains(needle), "stderr lacks {needle:?}");
    }
    assert!(
        !stderr.contains("os error"),
        "stderr carries a raw OS error"
    );
    assert!(
        !fixture.target.join("agent-harbor").exists(),
        "the refused walk created a directory through the link"
    );
}
