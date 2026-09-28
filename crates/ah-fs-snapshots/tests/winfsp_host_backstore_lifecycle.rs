// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(target_os = "windows")]

//! A **private** `WinFspHost` (the test/tooling helper) must leave no
//! backstore behind once it is dropped.
//!
//! `agentharborfs-winfsp-host` is only ever stopped with `TerminateProcess`,
//! so it can never remove its own HostFs backstore. It used to put that
//! backstore at a fixed `<base>\<workspace-leaf>-<hash>` directory that
//! nothing ever removed: every temp-dir workspace a test mounted left one
//! `.tmp<rand>-<hash>` directory in the real
//! `<volume>\AgentHarbor\agentharborfs-backstores` (~110 of them were
//! found). The host now allocates a leased session backstore, and
//! `WinFspHost`'s drop waits for the host to die and sweeps it.
//!
//! This binary holds exactly one test: it sets
//! `AH_AGENTHARBORFS_BACKSTORE_BASE` (process-global) to its own temp
//! directory, which the spawned host inherits, so the real base is never
//! touched.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_fs_snapshots::winfsp_host::{DEFAULT_READY_TIMEOUT, WinFspHost};

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn dropping_a_private_host_leaves_no_backstore_behind() {
    let log_dir = std::env::temp_dir().join("ah-fs-snapshots-test-logs");
    std::fs::create_dir_all(&log_dir).expect("log dir");
    let log_path: PathBuf = log_dir.join(format!(
        "winfsp_host_backstore_lifecycle-{}.log",
        std::process::id()
    ));
    let mut log = std::fs::File::create(&log_path).expect("log");
    let log_ref = format!("log={}", log_path.display());

    let root = tempfile::Builder::new()
        .prefix("ah-winfsp-backstore-")
        .tempdir()
        .expect("tempdir");
    let base = root.path().join("backstore-base");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    // A directory mount point (not a drive letter): nothing in the global
    // DOS device namespace changes. WinFsp creates the leaf itself.
    let mount_point = root.path().join("mnt");

    // SAFETY: this test binary contains a single test, so no other thread
    // reads the environment concurrently.
    unsafe {
        std::env::set_var("AH_AGENTHARBORFS_BACKSTORE_BASE", &base);
    }

    let extra_args = vec![
        std::ffi::OsString::from("--workspace-root"),
        workspace.as_os_str().to_os_string(),
    ];
    let host = match WinFspHost::start_with_args(&mount_point, DEFAULT_READY_TIMEOUT, &extra_args) {
        Ok(host) => host,
        Err(error) => {
            let _ = writeln!(log, "[skip] WinFsp host unavailable: {error:#}");
            let _ = writeln!(
                std::io::stdout(),
                "[skip] dropping_a_private_host_leaves_no_backstore_behind: WinFsp host \
                 unavailable ({log_ref})"
            );
            return;
        }
    };

    let while_alive = entries(&base);
    let _ = writeln!(log, "base while the host is alive: {while_alive:?}");
    // Layout-agnostic on purpose: a build without leases also creates a
    // backstore here, and must then fail on what happens after the drop.
    assert!(
        !while_alive.is_empty(),
        "the host must place its backstore under the isolated base {}; {log_ref}",
        base.display()
    );
    // While the host lives, a sweep from another process must leave it be.
    let report = agentharborfs_core::session_backstore::sweep_backstore_base(&base);
    let _ = writeln!(log, "sweep while alive: {report:?}");
    assert!(
        report.reclaimed.is_empty(),
        "a live host's backstore was swept; {log_ref}"
    );

    drop(host);
    let after = entries(&base);
    let _ = writeln!(log, "base after drop: {after:?}");
    assert!(
        after.is_empty(),
        "a dropped private WinFspHost left {after:?} in {}; {log_ref}",
        base.display()
    );
}
