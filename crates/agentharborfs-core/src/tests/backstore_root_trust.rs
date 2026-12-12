// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A core refuses a store root in its workspace's backstore base that other
//! accounts could have written to (#639 follow-up), through both ways a
//! core opens a host-directory store: `BackstoreMode::Persistent`
//! (`FsCore::open_persistent`, what the WinFsp host's `--backstore
//! persistent` opens) and `BackstoreMode::HostFs` (`FsCore::new`).
//!
//! Real Windows ACLs, in the base placement chose for a fresh temp
//! workspace (the per-volume base, or the per-user fallback); the store
//! root's name hashes the workspace path, so no other run's root is
//! touched, and it is removed afterwards. The decision itself is unit-tested
//! against a model of Windows security in `private_dir::tests`; this pins
//! that the core asks for it. Compiled everywhere, run on Windows only:
//! nothing is enforced elsewhere.

use crate::FsCore;
use crate::config::{BackstoreMode, FsConfig, default_backstore_root};
use ah_process_output::ReliableOutput as _;
use std::io::Write;
use std::path::PathBuf;

/// Removes the store root the test made, whatever the outcome.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "Windows ACLs: elsewhere nothing is enforced (`private_dir`)"
)]
fn a_core_refuses_a_store_root_in_its_base_that_other_accounts_could_write_to() {
    let log_path = std::env::temp_dir().join("agentharborfs-core-test-logs").join(format!(
        "a_core_refuses_a_store_root_in_its_base-{}.log",
        std::process::id()
    ));
    std::fs::create_dir_all(log_path.parent().expect("log dir")).expect("create the log dir");
    let mut log = std::fs::File::create(&log_path).expect("create the test log");
    let at = || format!("log={}", log_path.display());

    let workspace = tempfile::tempdir().expect("temp workspace");
    let root = default_backstore_root(workspace.path());
    let _remove = RemoveOnDrop(root.clone());
    let _ = writeln!(log, "store root: {}", root.display());

    // The store root as the code before the fix could leave it: created in
    // a base that inherited the volume root's `Authenticated Users: Modify`.
    std::fs::create_dir_all(&root).expect("create the store root");
    let grant = std::process::Command::new("icacls")
        .arg(&root)
        .args(["/grant", "*S-1-5-11:(OI)(CI)M"])
        .reliable_output()
        .expect("run icacls");
    let _ = writeln!(
        log,
        "icacls /grant: {:?}\n{}{}",
        grant.status,
        String::from_utf8_lossy(&grant.stdout),
        String::from_utf8_lossy(&grant.stderr)
    );
    assert!(
        grant.status.success(),
        "precondition: icacls /grant ({})",
        at()
    );

    let persistent = BackstoreMode::Persistent { root: root.clone() };
    let hostfs = BackstoreMode::HostFs {
        root: root.clone(),
        prefer_native_snapshots: true,
    };
    for backstore in [persistent, hostfs] {
        let mode = format!("{backstore:?}");
        let mut config = FsConfig::for_workspace(workspace.path());
        config.backstore = backstore;
        let message = match FsCore::new(config) {
            Ok(_) => panic!(
                "{mode}: a core opened a store root other accounts can write to ({})",
                at()
            ),
            Err(e) => e.to_string(),
        };
        let _ = writeln!(log, "{mode}: refused: {message}");
        assert!(
            message.contains(&root.display().to_string()) && message.contains("delete it"),
            "{mode}: the refusal must name the root and say what to do: {message} ({})",
            at()
        );
    }
}
