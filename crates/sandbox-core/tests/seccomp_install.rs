// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A workload launch never runs without the seccomp filter its caller
//! requested ([`Sandbox::with_seccomp`]).
//!
//! A launch (`Sandbox::exec_process`, the path `sbx-helper` takes) installs
//! no seccomp filter of its own: only `Sandbox::start` does, on the thread
//! that calls it. Before the fix a launch that requested the filter ignored
//! the request and ran the workload unfiltered, while `sbx-helper` logged
//! the filter as enabled. Now the launch is refused before the workload
//! runs, and the refusal is audited. This file uses only the API that
//! existed before the fix, so it shows the old behaviour failing; the seam
//! tests of the installation itself are `src/seccomp_install_tests.rs`.

#![cfg(all(target_os = "linux", feature = "seccomp"))]

#[path = "support/scratch_user_env.rs"]
mod scratch_user_env;

use std::io::Write as _;
use std::path::{Path, PathBuf};

use sandbox_core::{NamespaceConfig, ProcessConfig, Sandbox};
use sandbox_proto::Message;
use sandbox_seccomp::SeccompConfig;
use tokio::sync::mpsc;

/// The test's own log under `target/test-logs/sandbox-core/`; its path is
/// printed only when the test fails.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/sandbox-core");
        std::fs::create_dir_all(&directory).expect("create the test-log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&directory)
            .expect("create a unique test log")
            .keep()
            .expect("keep the test log");
        Self { file, path }
    }

    fn record(&mut self, message: impl std::fmt::Display) {
        writeln!(self.file, "{message}").expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// A full sandbox (the namespaces `sbx-helper` uses) that runs `script` and
/// may write only `out_dir`, requesting seccomp with an audit channel when
/// `seccomp` is set.
fn sandbox(
    out_dir: &str,
    script: String,
    seccomp: bool,
) -> (Sandbox, mpsc::UnboundedReceiver<Message>) {
    let (audit_tx, audit_rx) = mpsc::unbounded_channel();
    let mut sandbox = Sandbox::with_namespace_config(NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    })
    .with_process_config(ProcessConfig {
        command: vec!["/bin/sh".to_string(), "-c".to_string(), script],
        ..ProcessConfig::default()
    })
    .with_filesystem(sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(out_dir.to_string(), out_dir.to_string())],
        working_dir: None,
        overlay_paths: Vec::new(),
        // The library default hides `/home`, which holds the fixture.
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    });
    if seccomp {
        sandbox = sandbox.with_seccomp(SeccompConfig {
            audit_tx: Some(audit_tx),
            ..SeccompConfig::default()
        });
    }
    (sandbox, audit_rx)
}

/// A launch that requested seccomp, when nothing installed the filter, is
/// refused: the error names seccomp, the workload never runs, and the audit
/// channel reports the `seccomp_filter` state `refused`. The same launch
/// without seccomp runs, so the refusal is the filter's, not the host's.
#[tokio::test]
#[serial_test::file_serial]
async fn a_launch_without_its_requested_seccomp_filter_is_refused() {
    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let mut log = TestLog::new("a_launch_without_its_requested_seccomp_filter_is_refused");
    let out_dir = tempfile::Builder::new()
        .prefix("seccomp-")
        .tempdir_in(scratch_user_env::fixture_base())
        .expect("report dir");
    let out = out_dir.path().to_string_lossy().to_string();
    let script = |marker: &str| format!("echo ran > '{out}/{marker}'");

    // The control: the host can run this sandbox.
    let (mut control, _) = sandbox(&out, script("control"), false);
    let control_run = control.exec_process().await;
    log.record(format_args!("control: {control_run:?}"));
    assert!(
        control_run.is_ok() && out_dir.path().join("control").exists(),
        "the sandbox cannot run here without seccomp either: {control_run:?}"
    );

    let (mut filtered, mut audit_rx) = sandbox(&out, script("filtered"), true);
    let run = filtered.exec_process().await;
    let mut audits = Vec::new();
    while let Ok(message) = audit_rx.try_recv() {
        if let Message::Audit(entry) = message {
            audits.push((entry.event, entry.details));
        }
    }
    log.record(format_args!("with seccomp: {run:?}\naudits: {audits:?}"));

    let error = match run {
        Err(error) => error.to_string(),
        Ok(()) => panic!(
            "a launch that requested seccomp ran although nothing installed the filter: \
             the workload ran unfiltered"
        ),
    };
    assert!(
        error.contains("Seccomp filter not in force"),
        "the refusal must name the missing filter: {error}"
    );
    assert!(
        !out_dir.path().join("filtered").exists(),
        "the workload ran without its seccomp filter"
    );
    let states: Vec<_> = audits
        .iter()
        .filter(|(event, _)| event == "seccomp_filter")
        .map(|(_, details)| details["state"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(states, vec!["refused"], "audit entries: {audits:?}");
}
