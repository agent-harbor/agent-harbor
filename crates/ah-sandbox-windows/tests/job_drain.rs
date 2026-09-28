// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for **draining the sandbox job before returning**.
//!
//! `run_in_job_object_*` used to return as soon as the top-level command
//! exited and let the kill-on-close Job Object take the rest of the tree
//! down when its handle was dropped. Closing that handle only *starts*
//! termination, so a background process of the tree could still hold
//! files open when the caller began cleaning up. The caller that matters
//! is the AgentHarborFS interpose teardown: it removes the session
//! backstore right after the sandbox returns, and one file opened without
//! `FILE_SHARE_DELETE` by a dying process made that removal fail — the
//! old `TempDir` swallowed the error and the whole backstore leaked.
//!
//! Also pins `JobObjectContainer::active_process_count`, which queried
//! information class 0 instead of `JobObjectBasicAccountingInformation`
//! (1) and therefore failed on every call.
//!
//! Hermetic: no WinFsp, no daemon, no shim. Each test writes a log under
//! the system temp directory and reports its path on failure.

#![cfg(windows)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_sandbox_windows::job_object::{JobObjectConfig, JobObjectContainer};

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-sandbox-windows-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{test}-{}-{nanos}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

fn system_env() -> Vec<(String, String)> {
    std::env::vars().collect()
}

#[test]
fn job_accounting_sees_live_processes_and_drains_them() {
    use std::os::windows::io::AsRawHandle as _;
    let mut log = TestLog::new("job_accounting_sees_live_processes_and_drains_them");
    let job = JobObjectContainer::create("ah-job-drain-accounting", &JobObjectConfig::default())
        .expect("create job");
    let mut child = std::process::Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn ping");
    // SAFETY: `child` keeps its process handle open for this call.
    unsafe { job.assign_process(child.as_raw_handle() as _) }.expect("assign");

    let live = job.active_process_count();
    log.line(format!("active before drain: {live:?}"));
    assert_eq!(
        live.as_ref().ok(),
        Some(&1),
        "a job with one running process must report exactly one; {log}"
    );

    let drained = job.terminate_and_wait_empty(Duration::from_secs(10));
    log.line(format!("drained: {drained:?}"));
    assert_eq!(drained.as_ref().ok(), Some(&true), "{log}");
    assert_eq!(job.active_process_count().ok(), Some(0), "{log}");
    let _ = child.wait();
}

/// The command exits at once, leaving a background process of its tree
/// that holds `held.txt` open without `FILE_SHARE_DELETE` (cmd's redirect
/// handle, inherited by `start /b`). When the runner returns, that process
/// must already be gone — so the caller can delete what it was using.
#[test]
fn runner_returns_only_after_the_whole_tree_is_gone() {
    let mut log = TestLog::new("runner_returns_only_after_the_whole_tree_is_gone");
    let dir = tempfile::tempdir().expect("tempdir");
    let held = dir.path().join("held.txt");
    let command: Vec<String> = [
        "cmd",
        "/c",
        "start",
        "/b",
        "ping",
        "-n",
        "30",
        "127.0.0.1",
        ">held.txt",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    let started = std::time::Instant::now();
    let code = ah_sandbox_windows::run_in_job_object(&command, dir.path(), &system_env())
        .expect("run in job");
    log.line(format!(
        "exit={code} after {:?}; held exists={}",
        started.elapsed(),
        held.exists()
    ));
    assert!(
        held.exists(),
        "precondition: the background process created held.txt; {log}"
    );

    let removal = remove_now(&held);
    log.line(format!("immediate removal: {removal:?}"));
    assert!(
        removal.is_ok(),
        "a process of the sandbox tree still held {} open after the runner \
         returned ({removal:?}): the job was not drained before returning; {log}",
        held.display()
    );
    // And it did not wait the background process out (30 s): it killed it.
    assert!(started.elapsed() < Duration::from_secs(20), "{log}");
}

fn remove_now(path: &Path) -> std::io::Result<()> {
    std::fs::remove_file(path)
}
