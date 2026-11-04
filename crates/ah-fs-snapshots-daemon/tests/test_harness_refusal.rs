// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! S3 of
//! `issues/2026-10-31-a-launch-with-fs-snapshots-disable-snapshots-the-whole-home-dataset-on-every-tool-call.org`:
//! a process under the test harness never reaches a real dataset.
//!
//! The client refuses, **before connecting**, a ZFS mutation of a dataset
//! outside the ZFS test pool, and any ZFS mutation through the machine-wide
//! snapshots daemon socket (`ah_domain_types::test_harness`). The proof that
//! nothing was sent: the "daemon" here is a plain listening socket this test
//! owns, and it must see no connection at all. No real daemon and no real
//! dataset is touched — the refused names are only names.
//!
//! The refusal is recognized by its message, so this file also compiles against
//! a client that predates it (the regression run on unfixed code).

#![cfg(unix)]

use std::io::Write as _;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

use ah_fs_snapshots_daemon::client::{DaemonClient, DaemonError};

use ah_fs_snapshots_daemon::types::{
    ZFS_LIFECYCLE_RETAINED_SNAPSHOT, ZfsExactResourcePolicy, ZfsResourceIdentity,
};

fn log(test: &str) -> (PathBuf, std::fs::File) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).expect("log dir");
    let path = dir.join(format!("{test}-{}.log", std::process::id()));
    let file = std::fs::File::create(&path).expect("log file");
    (path, file)
}

fn identity() -> ZfsResourceIdentity {
    ZfsResourceIdentity {
        owner: b"ah-local".to_vec(),
        branch: b"retained-snapshot-test".to_vec(),
        lease_id: b"zfs-retained-snapshot-test".to_vec(),
        lease_expires_epoch: 4_000_000_000,
        lifecycle: ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes().to_vec(),
    }
}

/// A host dataset (the user's home) is refused through any socket, and the
/// "daemon" never sees a connection.
#[test]
fn a_test_process_cannot_snapshot_a_dataset_outside_the_test_pool() {
    let (log_path, mut log_file) =
        log("a_test_process_cannot_snapshot_a_dataset_outside_the_test_pool");
    // nextest sets NEXTEST in every test process; the explicit marker makes the
    // precondition hold under any runner.
    // SAFETY: this test binary's tests each run in a process of their own
    // (nextest), and nothing else here reads the environment concurrently.
    unsafe { std::env::set_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV, "1") };
    assert!(ah_domain_types::test_harness::under_test_harness());

    let dir = tempfile::tempdir().expect("temp dir");
    let socket = dir.path().join("fake-daemon.sock");
    let listener = UnixListener::bind(&socket).expect("bind the fake daemon socket");
    listener.set_nonblocking(true).expect("nonblocking");
    // A short timeout: the fake never answers, so a request that is sent
    // (the unfixed behavior) fails after it instead of hanging.
    let client =
        DaemonClient::with_socket_path(&socket).with_io_timeout(std::time::Duration::from_secs(2));

    let attempts: Vec<(&str, Result<(), DaemonError>)> = vec![
        (
            "snapshot of the home dataset",
            client.snapshot_zfs_owned(
                "zfs_root/root/home",
                "zfs_root/root/home@ah_snapshot_retained-snapshot-test",
                identity(),
            ),
        ),
        (
            "clone of a home snapshot",
            client
                .clone_zfs_owned(
                    "zfs_root/root/home@ah_snapshot_x",
                    "zfs_root/root/home-ah_clone_x",
                    identity(),
                )
                .map(|_| ()),
        ),
        (
            "destroy of a home snapshot",
            client.delete_zfs_exact(
                "zfs_root/root/home@ah_snapshot_x",
                ZfsExactResourcePolicy {
                    owner: b"ah-local".to_vec(),
                    branch: b"b".to_vec(),
                    lease_id: b"l".to_vec(),
                    lifecycle: ZFS_LIFECYCLE_RETAINED_SNAPSHOT.as_bytes().to_vec(),
                },
            ),
        ),
    ];
    for (what, result) in attempts {
        let _ = writeln!(log_file, "{what}: {result:?}");
        match result {
            Err(error) if error.to_string().contains("under the test harness") => assert!(
                error.to_string().contains("zfs_root/root/home")
                    && error.to_string().contains("test pool"),
                "{what}: the refusal must name the dataset and the rule: {error}\nlog: {}",
                log_path.display()
            ),
            other => panic!(
                "{what}: expected a refusal before connecting, got {other:?}\nlog: {}",
                log_path.display()
            ),
        }
    }
    match listener.accept() {
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        other => panic!(
            "a refused request reached the daemon socket: {other:?}\nlog: {}",
            log_path.display()
        ),
    }
}

/// The machine-wide socket is refused under test even for a test-pool
/// dataset, before any connection attempt (a connection attempt would surface
/// as `ConnectionError`). The socket path names nothing, so the real daemon is
/// never reached, refusal or not.
#[test]
fn a_test_process_cannot_mutate_through_the_machine_wide_daemon() {
    // SAFETY: as above.
    unsafe { std::env::set_var(ah_domain_types::test_harness::AH_TEST_HARNESS_ENV, "1") };
    // A path inside the machine-wide socket directory that names no socket:
    // even a client that did not refuse could not reach the real daemon.
    let client = DaemonClient::with_socket_path(format!(
        "{}/ah-test-no-such-socket",
        ah_domain_types::LINUX_SYSTEM_SOCKET_DIR
    ));
    match client.snapshot_zfs_owned(
        "AH_test_zfs/test_dataset",
        "AH_test_zfs/test_dataset@ah_snapshot_x",
        identity(),
    ) {
        Err(error) if error.to_string().contains("under the test harness") => {
            assert!(error.to_string().contains("machine-wide"), "{error}")
        }
        other => panic!("expected a refusal of the machine-wide socket, got {other:?}"),
    }
}
