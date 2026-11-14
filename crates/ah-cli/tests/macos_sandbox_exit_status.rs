// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah sandbox` on macOS exits with its command's status
//! (`specs/CLI/sandbox.md` § Exit Codes; MACSB-AREQ1 in
//! `specs/Sandboxing/Local-Sandboxing-on-macOS.md`): the command's own code
//! when it exits non-zero, and `128 + N` when signal `N` ends it — and it
//! still removes the launch's private temporary directory before it exits.
//!
//! Each cell is a real `ah sandbox` launch (approach 2, the default: the
//! Seatbelt profile with the command run as `ah`'s stand-in child) of a
//! `/bin/sh` command, with `--fs-snapshots disable` so no workspace provider
//! is involved.
//!
//! # Mocks
//!
//! None: the launcher, the Seatbelt profile and the private temporary
//! directory are the production ones, and the workload is a plain shell.

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_process_output::ReliableOutput;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "macos-sandbox-exit-status";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// Run `ah sandbox` in `work` on `script`, a `/bin/sh -c` script whose `$0`
/// is `record`: an isolated `HOME` and `AH_HOME`, and none of the test
/// runner's own Agent Harbor variables but the dev shell's tools directory.
fn ah_sandbox(base: &Path, work: &Path, script: &str, record: &Path) -> Command {
    let home = base.join("home");
    let ah_home = base.join("ah-home");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&ah_home).expect("AH_HOME");
    let mut command = Command::new(ah_bin());
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        if (name.starts_with("AH_") || name.starts_with("_AH_") || name.starts_with("XDG_"))
            && !["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"].contains(&name)
        {
            command.env_remove(name);
        }
    }
    command
        .args([
            "sandbox",
            "--fs-snapshots",
            "disable",
            "--",
            "/bin/sh",
            "-c",
            script,
        ])
        .arg(record)
        .current_dir(work)
        .env("HOME", &home)
        .env(ah_core::AH_TEST_HOME_ENV, &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("AH_HOME", &ah_home)
        .env("AH_CACHE_HOME", ah_home.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// What one launch shows: its output, and the private temporary directory
/// its command was given (the command records `$TMPDIR` before it ends).
struct Launch {
    output: Output,
    private_tmp: PathBuf,
}

fn launch(label: &str, script: &str, log: &mut FailureLog) -> Launch {
    let base_dir = tempfile::tempdir().expect("tempdir");
    let base = base_dir.path().canonicalize().expect("canonical tempdir");
    let work = base.join("work");
    std::fs::create_dir_all(&work).expect("workspace");
    let record = work.join("tmpdir.txt");
    let output = ah_sandbox(&base, &work, script, &record)
        .reliable_output()
        .expect("run ah sandbox");
    log.output(label, &output);
    let recorded = std::fs::read_to_string(&record).unwrap_or_else(|error| {
        panic!(
            "{label}: the command recorded no TMPDIR ({error}); log {}",
            log.path().display()
        )
    });
    Launch {
        output,
        private_tmp: PathBuf::from(recorded.trim()),
    }
}

/// Record `$TMPDIR` in the file named by `$0` (the workspace is writable),
/// then end as `ending` says.
fn script(ending: &str) -> String {
    format!(r#"printf '%s' "$TMPDIR" > "$0"; {ending}"#)
}

fn assert_private_tmp_removed(label: &str, launch: &Launch, log: &FailureLog) {
    let name = launch.private_tmp.file_name().and_then(|name| name.to_str()).unwrap_or("");
    assert!(
        name.starts_with("ah-launch-"),
        "{label}: the command's TMPDIR {} is not the launch's private temporary directory; log {}",
        launch.private_tmp.display(),
        log.path().display()
    );
    assert!(
        !launch.private_tmp.exists(),
        "{label}: `ah sandbox` exited without removing its private temporary directory {}; log {}",
        launch.private_tmp.display(),
        log.path().display()
    );
}

/// A command that exits non-zero makes `ah sandbox` exit with that code, and
/// the private temporary directory is gone by then. The control launch, a
/// command that succeeds, exits 0.
///
/// Fails if the macOS arm reports a failed command as the generic status 1
/// again, or exits before removing the directory.
///
/// @tag sandbox
/// @tag e2e
/// @spec specs/CLI/sandbox.md
/// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
#[test]
fn ah_sandbox_exits_with_its_commands_exit_code() {
    let mut log = FailureLog::new(SUITE, "exit-code");

    let control = launch("exit-0", &script("exit 0"), &mut log);
    assert_eq!(
        control.output.status.code(),
        Some(0),
        "a command that succeeds; log {}",
        log.path().display()
    );
    assert_private_tmp_removed("exit-0", &control, &log);

    let failed = launch("exit-7", &script("exit 7"), &mut log);
    assert_eq!(
        failed.output.status.code(),
        Some(7),
        "`ah sandbox` must exit with its command's code; log {}",
        log.path().display()
    );
    assert_private_tmp_removed("exit-7", &failed, &log);
}

/// A command killed by signal `N` makes `ah sandbox` exit with `128 + N` (it
/// is not itself killed: it reports the death as a shell would). The command
/// kills itself — `$$` is its own PID — so nothing else is signalled.
///
/// Fails if the macOS arm reports the signal death as the generic status 1.
///
/// @tag sandbox
/// @tag e2e
/// @spec specs/CLI/sandbox.md
/// @spec specs/Sandboxing/Local-Sandboxing-on-macOS.md
#[test]
fn ah_sandbox_exits_with_128_plus_the_signal_that_killed_its_command() {
    let mut log = FailureLog::new(SUITE, "signal");
    for (label, signal, name) in [
        ("sigterm", libc::SIGTERM, "TERM"),
        ("sigkill", libc::SIGKILL, "KILL"),
    ] {
        let killed = launch(label, &script(&format!("kill -{name} $$")), &mut log);
        assert_eq!(
            killed.output.status.code(),
            Some(128 + signal),
            "{label}: `ah sandbox` must exit with 128 + the signal; log {}",
            log.path().display()
        );
        assert_private_tmp_removed(label, &killed, &log);
    }
}
