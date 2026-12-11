// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`Sandbox::dying_with_launcher`]: a sandbox must not outlive its
//! launcher, even one killed with `SIGKILL`, which no launcher can handle.
//!
//! The test re-executes itself as the launcher (an environment variable
//! selects the role). The launcher runs a sandbox built with
//! `dying_with_launcher`, whose workload reports that it runs and then blocks
//! reading its standard input, which the test holds open. The test kills the
//! launcher with `SIGKILL` and waits for end-of-file on the launcher's
//! standard output, which the workload inherited: it arrives only once every
//! process holding that pipe, the workload included, is gone. A sandbox that
//! outlived its launcher would keep the pipe open; the test closes the
//! workload's input on its way out, so even then nothing is left running.
//!
//! The launcher's standard error goes to a unique log under
//! `target/test-logs/sandbox-core/`; a failure names it.

#![cfg(target_os = "linux")]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::io::{BufRead as _, BufReader};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sandbox_core::{ProcessConfig, Sandbox};

const TEST_NAME: &str = "a_sandbox_dying_with_its_launcher_ends_when_the_launcher_is_killed";
/// Set in the re-executed test binary that plays the launcher.
const LAUNCHER_ROLE_ENV: &str = "AH_TEST_DYING_WITH_LAUNCHER_ROLE";
/// The line the sandboxed workload prints once it runs.
const RUNNING: &str = "the sandboxed workload runs";
/// How long the sandbox may take to start. Both bounds together stay under
/// the 60 s after which nextest terminates a test, so a failure is reported
/// by the test itself, naming its log.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the sandbox may take to end once its launcher is dead.
const END_TIMEOUT: Duration = Duration::from_secs(20);

#[test]
fn a_sandbox_dying_with_its_launcher_ends_when_the_launcher_is_killed() {
    // A scratch HOME/XDG_*: a launch creates Agent Harbor directories there.
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    if std::env::var_os(LAUNCHER_ROLE_ENV).is_some() {
        play_launcher();
        return;
    }

    let log_path = log_path();
    let log = std::fs::File::create(&log_path).expect("create test log");
    let mut launcher = Command::new(std::env::current_exe().expect("current test binary"))
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads", "1"])
        .env(LAUNCHER_ROLE_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .expect("start the launcher");
    // Held open until the end: the workload blocks reading it.
    let workload_input = launcher.stdin.take().expect("the launcher's stdin");
    let output = launcher.stdout.take().expect("the launcher's stdout");

    // The launcher's stdout, line by line, then `None` at end-of-file.
    let (sender, lines) = mpsc::channel::<Option<String>>();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { break };
            if sender.send(Some(line)).is_err() {
                return;
            }
        }
        let _ = sender.send(None);
    });

    let deadline = Instant::now() + START_TIMEOUT;
    let started = loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            // libtest prints `test <name> ... ` before the test's own
            // output, on the same line.
            Ok(Some(line)) if line.ends_with(RUNNING) => break true,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break false,
        }
    };
    if !started {
        let _ = launcher.kill();
        let _ = launcher.wait();
        panic!(
            "the sandboxed workload never reported that it runs; {}",
            log_note(&log_path)
        );
    }

    launcher.kill().expect("SIGKILL the launcher");
    let status = launcher.wait().expect("reap the launcher");
    // Proves the launcher was alive (waiting for the sandbox) when killed.
    assert_eq!(
        status.signal(),
        Some(nix::libc::SIGKILL),
        "the launcher ended before it was killed: {status:?}; {}",
        log_note(&log_path)
    );

    let deadline = Instant::now() + END_TIMEOUT;
    let ended = loop {
        match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Some(_)) => {}
            Ok(None) => break true,
            Err(_) => break false,
        }
    };
    // Lets a sandbox that outlived its launcher finish.
    drop(workload_input);
    assert!(
        ended,
        "the sandbox outlived its launcher, which was killed with SIGKILL; {}",
        log_note(&log_path)
    );
}

/// The launcher: run a sandbox that dies with this process, whose workload
/// reports that it runs and then waits for its input to end.
fn play_launcher() {
    let process_config = ProcessConfig {
        command: vec![
            "sh".to_string(),
            "-c".to_string(),
            format!("echo '{RUNNING}'; read -r _line"),
        ],
        ..ProcessConfig::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let status = runtime.block_on(async {
        // `dying_with_launcher` first: the sandbox's other settings are
        // applied on top of it, so only its own effect is under test.
        let mut sandbox = Sandbox::new().dying_with_launcher().with_process_config(process_config);
        sandbox.exec_process_status().await
    });
    // Reached only if the workload ended while this launcher lived, which
    // the test reports through the launcher's exit status.
    panic!("the sandbox ended while its launcher lived: {status:?}");
}

/// A unique log path under `target/test-logs/sandbox-core/`.
fn log_path() -> PathBuf {
    let directory =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
    std::fs::create_dir_all(&directory).expect("create test log directory");
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    directory.join(format!(
        "{TEST_NAME}-{}-{timestamp}.log",
        std::process::id()
    ))
}

/// Where the launcher's log is, and how big, for a failure message.
fn log_note(path: &Path) -> String {
    let size = std::fs::metadata(path).map_or(0, |metadata| metadata.len());
    format!("launcher log: {} ({size} bytes)", path.display())
}
