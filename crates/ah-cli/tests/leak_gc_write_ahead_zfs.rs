// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The owner record of a session-owned ZFS workspace is written **before** the
//! workspace is allocated, so a crash between the allocation and the start of
//! its owner-liveness worker still leaves a record the leak GC can act on
//! (`specs/Task-Resource-Management.md` § "Owner death and the leak GC").
//!
//! The real `ah branch create --fs-snapshots zfs` (session-owned:
//! `AH_BRANCH_EPHEMERAL_OWNER`, as every internal launcher runs it) is run by a
//! throwaway shell, its launcher, and crashes right after allocating
//! (`AH_TEST_ABORT_AFTER_ZFS_ALLOCATION`: `abort()`, no destructor, no handler,
//! before any worker exists). The launcher then exits too, so the recorded
//! owner is dead. A leak GC sweep — real inventory, real holder scan,
//! destruction through the snapshots daemon — must then find the record and
//! destroy the clone and its snapshot.
//!
//! Isolation: a unique `AH_DEPLOYMENT_ID` tags the objects, the owner registry
//! is a temporary directory, and `AH_HOME`/`HOME` are temporary; the sweep can
//! select nothing this test did not create. Needs the delegated ZFS test
//! dataset and a snapshots daemon serving it (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`);
//! without them it records a tracked skip.

#![cfg(target_os = "linux")]

use ah_fs_snapshots::leak_gc::{
    DaemonZfsDestroyer, Holders, LedgerNames, Lifecycle, ObjectKind, OwnedObjects, OwnerRegistry,
    RetentionPolicy, SweepSettings, SystemOwnerProbe, SystemZfsQuery, ZfsDestroyer as _, ZfsObject,
    holders, read_inventory, sweep,
};
use ah_process_output::ReliableOutput;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

const AH: &str = env!("CARGO_BIN_EXE_ah");
const TEST: &str = "a_crash_between_allocation_and_the_owner_worker_is_still_collected";

fn log_file() -> (PathBuf, std::fs::File) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/leak_gc_write_ahead_zfs");
    std::fs::create_dir_all(&dir).expect("log dir");
    let path = dir.join(format!("{TEST}-{}.log", std::process::id()));
    let file = std::fs::File::create(&path).expect("log");
    (path, file)
}

fn fail(log: &Path, message: &str) -> ! {
    panic!("{message}\nfull log: {}", log.display());
}

fn zfs_names() -> Vec<String> {
    Command::new("zfs")
        .args(["list", "-H", "-o", "name", "-t", "filesystem,snapshot"])
        .reliable_output()
        .map(|out| String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// Destroys whatever the record names if the test stops half-way.
struct Guard {
    socket: String,
    objects: Vec<ZfsObject>,
    repo: PathBuf,
}

impl Drop for Guard {
    fn drop(&mut self) {
        let destroyer = DaemonZfsDestroyer::with_socket_path(&self.socket);
        for object in &self.objects {
            let _ = destroyer.destroy(object);
        }
        let _ = std::fs::remove_dir_all(&self.repo);
    }
}

#[test]
fn a_crash_between_allocation_and_the_owner_worker_is_still_collected() {
    let (log_path, mut log) = log_file();
    let socket = std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET").unwrap_or_default();
    let mount = ah_cli::test_config::get_zfs_test_mount_point();
    let dataset = ah_cli::test_config::zfs::dataset_path();
    let ready = which::which("zfs").is_ok()
        && !socket.is_empty()
        && !ah_domain_types::workspace::is_system_wide_snapshots_socket(std::path::Path::new(
            &socket,
        ))
        && mount.is_ok()
        && ah_cli::test_config::require_zfs_test_delegation(&dataset).is_ok()
        && ah_fs_snapshots_daemon::client::DaemonClient::with_socket_path(&socket)
            .ping()
            .is_ok();
    if !ready {
        let reason = "needs zfs, the delegated ZFS test dataset and a snapshots daemon serving it \
                      (AH_FS_SNAPSHOTS_DAEMON_SOCKET, not the machine-wide one)";
        let _ = writeln!(log, "SKIPPED: {reason}");
        ci_skip_tracker::record_skipped_test(TEST, reason);
        return;
    }
    let mount = mount.expect("checked");
    let unique = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
    );
    let deployment = format!("ah-writeahead-test-{unique}");
    let repo = mount.join(format!("leak_gc_write_ahead_{unique}"));
    std::fs::create_dir_all(&repo).expect("repo dir");
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=T",
            "-c",
            "user.email=test-user",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        let status = Command::new("git").args(&args).current_dir(&repo).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
    let scratch = tempfile::tempdir().expect("scratch");
    let registry_dir = scratch.path().join("owners");
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home).expect("home");

    // The launcher: a shell that runs `ah branch create` and exits. Through
    // `AH_BRANCH_EPHEMERAL_OWNER` the workspace belongs to it, as it would to a
    // daemon or an `ah agent start`.
    let out = Command::new("sh")
        .args([
            "-c",
            "\"$AH\" branch create --json --fs-snapshots zfs --working-copy cow-overlay \
             --cwd \"$REPO\" --name write-ahead-test; echo \"ah exited: $?\"",
        ])
        .env("AH", AH)
        .env("REPO", &repo)
        .env("HOME", &home)
        .env("AH_HOME", &home)
        .env("AH_DEPLOYMENT_ID", &deployment)
        .env("AH_ZFS_OWNER_REGISTRY_DIR", &registry_dir)
        .env("AH_BRANCH_EPHEMERAL_OWNER", "1")
        .env("AH_TEST_ABORT_AFTER_ZFS_ALLOCATION", "1")
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("RUST_LOG", "warn")
        .env_remove("AH_BRANCH_ID")
        .env_remove("AH_BRANCH_PATH")
        .reliable_output()
        .expect("run the launcher");
    let _ = writeln!(
        log,
        "launcher: {}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // Whatever the crashed run left under this test's deployment is
    // destroyed on the way out, whatever the assertions below find.
    let mut guard = Guard {
        socket: socket.clone(),
        objects: {
            let mut left: Vec<ZfsObject> =
                read_inventory(&SystemZfsQuery, std::slice::from_ref(&dataset))
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|object| object.owner_tag == deployment)
                    .collect();
            left.sort_by_key(|object| object.kind != ObjectKind::Clone);
            left
        },
        repo: repo.clone(),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.contains("ah exited: 134") {
        fail(
            &log_path,
            "`ah branch create` did not abort after allocating (exit 134)",
        );
    }

    // The write-ahead record names the planned objects.
    let registry = OwnerRegistry::at(&registry_dir);
    let (records, _) = registry.load_all().expect("registry");
    let _ = writeln!(log, "records: {records:?}");
    let [record] = records.as_slice() else {
        fail(
            &log_path,
            "expected exactly one owner record written before the allocation",
        );
    };
    let OwnedObjects::SessionWorkspace { clone, snapshot } = &record.objects else {
        fail(&log_path, "the record is not a session workspace");
    };
    let snapshot = snapshot.clone().unwrap_or_else(|| fail(&log_path, "no origin snapshot"));
    let names = zfs_names();
    if !names.contains(clone) || !names.contains(&snapshot) {
        fail(
            &log_path,
            "the crashed allocation did not leave its closure",
        );
    }
    let object = |name: &str, kind| ZfsObject {
        name: name.to_string(),
        kind,
        lifecycle: Lifecycle::EphemeralWorkspace,
        owner_tag: deployment.clone(),
        branch: record.branch.clone(),
        lease_id: format!("zfs-workspace:{}", record.branch),
        created: SystemTime::now(),
        used_bytes: None,
        origin: None,
    };
    guard.objects = vec![
        object(clone, ObjectKind::Clone),
        object(&snapshot, ObjectKind::Snapshot),
    ];

    // The leak GC collects it: the owner (the launcher shell) is dead.
    let objects = read_inventory(&SystemZfsQuery, std::slice::from_ref(&dataset))
        .unwrap_or_else(|error| fail(&log_path, &format!("inventory: {error}")));
    let ours: HashSet<String> = objects
        .iter()
        .filter(|object| object.owner_tag == deployment)
        .map(|object| object.name.clone())
        .collect();
    let held: Holders = holders::scan(&ours);
    let policy = RetentionPolicy {
        dead_owner_grace: Duration::ZERO,
        ..RetentionPolicy::default()
    };
    let destroyer = DaemonZfsDestroyer::with_socket_path(&socket);
    let outcome = sweep(
        &objects,
        &held,
        &registry,
        &SystemOwnerProbe::default(),
        Some(&destroyer),
        &|_: &str| Vec::new(),
        SweepSettings {
            deployment: &deployment,
            now: SystemTime::now(),
            policy: &policy,
            ledger: &LedgerNames::default(),
        },
    )
    .unwrap_or_else(|error| fail(&log_path, &format!("sweep: {error}")));
    let _ = writeln!(log, "held: {held:?}\noutcome: {outcome:?}");
    if outcome.destroyed != vec![clone.clone(), snapshot.clone()] {
        fail(
            &log_path,
            &format!(
                "expected the crashed closure destroyed clone first, got {:?} (errors {:?})",
                outcome.destroyed, outcome.errors
            ),
        );
    }
    let names = zfs_names();
    if names.contains(clone) || names.contains(&snapshot) {
        fail(&log_path, "the closure is still listed after the sweep");
    }
    guard.objects.clear();
    let _ = writeln!(log, "PASSED");
}
