// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, LiveReference, LiveReferenceKind,
    VersionId,
};
#[cfg(target_os = "linux")]
use ah_activation_store::{ProcessFileReferenceKind, collect_process_file_references_under_root};
#[cfg(unix)]
use ah_process_output::ReliableOutput;
#[cfg(target_os = "linux")]
use serde::Deserialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
// `std::os::fd::AsRawFd` only exists on Unix targets.  All uses in this
// test file are inside `cfg(target_os = "linux")` blocks (MappedFile);
// the import is gated to match.
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(target_os = "linux")]
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
#[derive(Debug, Deserialize)]
struct FuseStatus {
    state: String,
    mount_point: PathBuf,
    pid: u64,
}

#[test]
#[cfg(target_os = "linux")]
#[serial_test::file_serial(agentharborfs)]
fn e2e_hot_upgrade_agentharborfs_fuse_mount_survives_activation_switch() {
    let mut log =
        TestLog::new("e2e_hot_upgrade_agentharborfs_fuse_mount_survives_activation_switch");
    let fuse = start_agentharborfs_test_daemon(&mut log);
    let before = query_fuse_status(&fuse, &mut log);
    assert_eq!(before.state, "running", "{}", log.failure_hint());
    assert!(
        before.pid > 0,
        "FUSE host pid was zero; {}",
        log.failure_hint()
    );
    assert_mount_point_usable(&before.mount_point, "before activation", &log);

    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let v1 = VersionId::new("m4-agentharborfs-fuse-n").expect("v1");
    let v2 = VersionId::new("m4-agentharborfs-fuse-n-plus-1").expect("v2");
    let v1_root = stage_agentharborfs_payload(&store, &v1, "fuse-host-v1", &mut log);
    stage_agentharborfs_payload(&store, &v2, "fuse-host-v2", &mut log);
    store.activate_version(&v1).expect("activate v1");

    store
        .write_live_reference(&LiveReference::activation_mount(
            "agentharborfs-fuse-live-mount",
            before.pid.try_into().expect("pid fits u32"),
            v1.clone(),
            v1_root.clone(),
        ))
        .expect("write mount reference");
    store.activate_version(&v2).expect("activate v2");

    let after = query_fuse_status(&fuse, &mut log);
    assert_eq!(after.state, "running", "{}", log.failure_hint());
    assert_eq!(
        after.pid,
        before.pid,
        "activation switch changed the running FUSE host pid; {}",
        log.failure_hint()
    );
    assert_eq!(
        after.mount_point,
        before.mount_point,
        "activation switch changed the active FUSE mount point; {}",
        log.failure_hint()
    );
    assert_mount_point_usable(&after.mount_point, "after activation", &log);
    assert_live_blocker(
        store.cleanup_version(&v1),
        "agentharborfs-fuse-live-mount",
        LiveReferenceKind::Mount,
        &log,
    );

    store
        .remove_live_reference("agentharborfs-fuse-live-mount")
        .expect("remove mount reference");
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup drained v1"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root
        },
        "{}",
        log.failure_hint()
    );
    assert_mount_point_usable(&after.mount_point, "after old cleanup", &log);
}

#[test]
fn e2e_hot_upgrade_winfsp_host_payload_is_not_overwritten() {
    let mut log = TestLog::new("e2e_hot_upgrade_winfsp_host_payload_is_not_overwritten");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let v1 = VersionId::new("m4-winfsp-host-n").expect("v1");
    let v2 = VersionId::new("m4-winfsp-host-n-plus-1").expect("v2");
    let v1_root = stage_winfsp_payload(&store, &v1, "winfsp-host-old", &mut log);
    let v2_root = stage_winfsp_payload(&store, &v2, "winfsp-host-new", &mut log);
    let old_host = v1_root.join("resources/winfsp/agentharborfs-winfsp-host.exe");
    let new_host = v2_root.join("resources/winfsp/agentharborfs-winfsp-host.exe");

    store.activate_version(&v1).expect("activate v1");
    store
        .write_live_reference(&LiveReference::activation_mount(
            "winfsp-host-live-mount",
            std::process::id(),
            v1.clone(),
            old_host.clone(),
        ))
        .expect("write WinFsp mount reference");
    store.activate_version(&v2).expect("activate v2");

    assert_eq!(
        fs::read_to_string(&old_host).expect("read old WinFsp host"),
        "winfsp-host-old\n",
        "old WinFsp host payload was overwritten during activation; {}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_to_string(&new_host).expect("read new WinFsp host"),
        "winfsp-host-new\n",
        "new WinFsp host payload was not staged side by side; {}",
        log.failure_hint()
    );
    assert_live_blocker(
        store.cleanup_version(&v1),
        "winfsp-host-live-mount",
        LiveReferenceKind::Mount,
        &log,
    );

    store
        .remove_live_reference("winfsp-host-live-mount")
        .expect("remove WinFsp mount reference");
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup old WinFsp host"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !v1_root.exists(),
        "old WinFsp payload root remained after cleanup; {}",
        log.failure_hint()
    );
    assert!(
        new_host.exists(),
        "cleanup removed the active new WinFsp payload; {}",
        log.failure_hint()
    );
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_hot_upgrade_interpose_shim_cleanup_refuses_mapped_dll() {
    let mut log = TestLog::new("e2e_hot_upgrade_interpose_shim_cleanup_refuses_mapped_dll");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let v1 = VersionId::new("m4-interpose-shim-n").expect("v1");
    let v2 = VersionId::new("m4-interpose-shim-n-plus-1").expect("v2");
    let v1_root = stage_interpose_payload(&store, &v1, "old-shim", &mut log);
    stage_interpose_payload(&store, &v2, "new-shim", &mut log);
    store.activate_version(&v2).expect("activate newer version");

    let shim = v1_root.join("lib/agent-harbor/interpose-shim.so");
    let mapping = MappedFile::open(&shim);
    let process_refs = collect_process_file_references_under_root(std::process::id(), &v1_root)
        .expect("collect mapped files under old root");
    writeln!(log.file, "process_refs={process_refs:#?}").expect("write process refs");
    assert!(
        process_refs.iter().any(|reference| {
            reference.kind == ProcessFileReferenceKind::MappedFile && reference.path == shim
        }),
        "Linux /proc maps did not report the mapped old shim; {}",
        log.failure_hint()
    );

    store
        .write_live_reference(&LiveReference::activation_mapped_shim(
            "interpose-shim-current-process",
            std::process::id(),
            v1.clone(),
            shim,
        ))
        .expect("write mapped shim reference");
    assert_live_blocker(
        store.cleanup_version(&v1),
        "interpose-shim-current-process",
        LiveReferenceKind::MappedShim,
        &log,
    );

    drop(mapping);
    store
        .remove_live_reference("interpose-shim-current-process")
        .expect("remove mapped shim reference");
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup unmapped shim"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root
        },
        "{}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_hot_upgrade_snapshot_daemon_not_stopped_by_package_upgrade() {
    use std::os::unix::fs::PermissionsExt;

    let mut log = TestLog::new("e2e_hot_upgrade_snapshot_daemon_not_stopped_by_package_upgrade");
    let temp = TempDir::new().expect("tempdir");
    let fake_bin = temp.path().join("bin");
    let fake_systemd = temp.path().join("run-systemd-system");
    let systemctl_log = temp.path().join("systemctl.log");
    fs::create_dir_all(&fake_bin).expect("create fake bin");
    fs::create_dir_all(&fake_systemd).expect("create fake systemd runtime");
    fs::write(&systemctl_log, "").expect("create systemctl log");

    let systemctl = fake_bin.join("systemctl");
    fs::write(
        &systemctl,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SYSTEMCTL_LOG\"\n",
    )
    .expect("write fake systemctl");
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))
        .expect("chmod fake systemctl");

    let preremove = repo_root().join("packaging/nfpm/scripts/preremove.sh");
    for args in [
        vec!["upgrade"],
        vec!["deconfigure"],
        vec!["failed-upgrade"],
        vec!["abort-upgrade"],
        vec!["1"],
    ] {
        clear_log(&systemctl_log);
        run_hook(
            &preremove,
            &fake_bin,
            &fake_systemd,
            &systemctl_log,
            &args,
            &mut log,
        );
        assert_log_lines_exactly(&systemctl_log, &[], &log);
    }

    let postinstall = repo_root().join("packaging/nfpm/scripts/postinstall.sh");
    clear_log(&systemctl_log);
    run_hook(
        &postinstall,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["configure"],
        &mut log,
    );
    assert_log_lines_exactly(&systemctl_log, &["daemon-reload"], &log);

    for args in [vec!["remove"], vec!["0"], Vec::new()] {
        clear_log(&systemctl_log);
        run_hook(
            &preremove,
            &fake_bin,
            &fake_systemd,
            &systemctl_log,
            &args,
            &mut log,
        );
        assert_log_lines_exactly(
            &systemctl_log,
            &[
                "stop ah-fs-snapshots-daemon",
                "disable ah-fs-snapshots-daemon",
            ],
            &log,
        );
    }
}

#[test]
fn e2e_hot_upgrade_fskit_upgrade_defers_until_mount_drain() {
    let mut log = TestLog::new("e2e_hot_upgrade_fskit_upgrade_defers_until_mount_drain");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let v1 = VersionId::new("m4-fskit-extension-n").expect("v1");
    let v2 = VersionId::new("m4-fskit-extension-n-plus-1").expect("v2");
    let v1_root = stage_fskit_payload(&store, &v1, "fskit-old", &mut log);
    let v2_root = stage_fskit_payload(&store, &v2, "fskit-new", &mut log);
    let old_extension =
        v1_root.join("Library/Extensions/AgentHarborFS.fs/Contents/MacOS/AgentHarborFS");
    let new_extension =
        v2_root.join("Library/Extensions/AgentHarborFS.fs/Contents/MacOS/AgentHarborFS");

    store.activate_version(&v1).expect("activate v1");
    store
        .write_live_reference(&LiveReference::activation_mount(
            "fskit-active-mount",
            std::process::id(),
            v1.clone(),
            old_extension.clone(),
        ))
        .expect("write FSKit mount reference");
    store.activate_version(&v2).expect("activate v2 for new mounts");
    assert_eq!(
        store.current_version().expect("current version").as_ref(),
        Some(&v2),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_to_string(&old_extension).expect("read old FSKit extension"),
        "fskit-old\n",
        "active old FSKit extension payload was overwritten; {}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_to_string(&new_extension).expect("read new FSKit extension"),
        "fskit-new\n",
        "new FSKit extension was not staged side by side; {}",
        log.failure_hint()
    );
    assert_live_blocker(
        store.cleanup_version(&v1),
        "fskit-active-mount",
        LiveReferenceKind::Mount,
        &log,
    );

    store
        .remove_live_reference("fskit-active-mount")
        .expect("remove drained FSKit mount reference");
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup drained FSKit root"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !v1_root.exists(),
        "drained old FSKit payload root remained after cleanup; {}",
        log.failure_hint()
    );
    assert!(
        new_extension.exists(),
        "cleanup removed the active new FSKit extension payload; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "linux")]
fn stage_agentharborfs_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_file(
        store,
        version,
        "libexec/agentharborfs-fuse-host",
        marker,
        log,
    )
}

fn stage_winfsp_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_file(
        store,
        version,
        "resources/winfsp/agentharborfs-winfsp-host.exe",
        marker,
        log,
    )
}

#[cfg(target_os = "linux")]
fn stage_interpose_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_file(
        store,
        version,
        "lib/agent-harbor/interpose-shim.so",
        marker,
        log,
    )
}

fn stage_fskit_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_file(
        store,
        version,
        "Library/Extensions/AgentHarborFS.fs/Contents/MacOS/AgentHarborFS",
        marker,
        log,
    )
}

fn stage_payload_file(
    store: &ActivationStore,
    version: &VersionId,
    relative_path: &str,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    let staged = store
        .stage_version(version.clone())
        .unwrap_or_else(|error| panic!("stage {version}: {error}; {}", log.failure_hint()));
    let payload = staged.path().join(relative_path);
    fs::create_dir_all(payload.parent().expect("payload parent")).expect("create payload parent");
    fs::write(&payload, format!("{marker}\n")).expect("write payload marker");
    let final_root = staged.commit().expect("commit staged payload");
    writeln!(
        log.file,
        "staged version={version} marker={marker} root={}",
        final_root.display()
    )
    .expect("write stage log");
    final_root
}

fn assert_live_blocker<T: std::fmt::Debug>(
    result: Result<T, ActivationStoreError>,
    expected_reference: &str,
    expected_kind: LiveReferenceKind,
    log: &TestLog,
) {
    match result {
        Err(ActivationStoreError::LiveReferences { blockers, .. }) => assert!(
            blockers.iter().any(|blocker| blocker.reference_id == expected_reference
                && blocker.kind == expected_kind),
            "cleanup blockers did not include {expected_reference} with kind {expected_kind:?}; blockers: {blockers:#?}; {}",
            log.failure_hint()
        ),
        other => panic!(
            "expected live-reference cleanup refusal for {expected_reference}, got {other:?}; {}",
            log.failure_hint()
        ),
    }
}

#[cfg(target_os = "linux")]
struct AgentHarborFsTestDaemon {
    child: Child,
    _temp: TempDir,
    socket: PathBuf,
    mount_point: PathBuf,
}

#[cfg(target_os = "linux")]
impl AgentHarborFsTestDaemon {
    /// The release-profile `ah-fs-snapshots-daemonctl` this suite drives.
    ///
    /// Resolved through `ah-test-paths` so it honors CARGO_TARGET_DIR; the
    /// profile stays pinned to `release` because that is the build the M4 FUSE
    /// safety scenario deliberately exercises.
    fn daemonctl(&self) -> PathBuf {
        ah_test_paths::profile_dir("release").join(ah_test_paths::executable_file_name(
            "ah-fs-snapshots-daemonctl",
        ))
    }
}

#[cfg(target_os = "linux")]
impl Drop for AgentHarborFsTestDaemon {
    fn drop(&mut self) {
        let daemonctl = self.daemonctl();
        if daemonctl.is_file() {
            let _ = Command::new(&daemonctl)
                .current_dir(repo_root())
                .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
                .args(["--socket-path"])
                .arg(&self.socket)
                .args(["fuse", "unmount"])
                .reliable_output();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(target_os = "linux")]
fn start_agentharborfs_test_daemon(log: &mut TestLog) -> AgentHarborFsTestDaemon {
    // This suite deliberately exercises the *release* daemon, so the profile is
    // pinned rather than searched. Resolution still goes through
    // `ah-test-paths` so it honors CARGO_TARGET_DIR — the devshell relocates
    // the build directory, and `<workspace>/target/release` does not exist.
    let release_dir = ah_test_paths::profile_dir("release");
    let daemon = release_dir.join(ah_test_paths::executable_file_name(
        "ah-fs-snapshots-daemon",
    ));
    let daemonctl = release_dir.join(ah_test_paths::executable_file_name(
        "ah-fs-snapshots-daemonctl",
    ));
    let host = release_dir.join(ah_test_paths::executable_file_name(
        "agentharborfs-fuse-host",
    ));
    for required in [&daemon, &daemonctl, &host] {
        assert!(
            required.is_file(),
            "required AgentHarborFS binary is missing at {}; run `just build-fuse-test-binaries` before running M4 FUSE safety; {}",
            required.display(),
            log.failure_hint()
        );
    }

    let temp = TempDir::new().expect("tempdir for AgentHarborFS test daemon");
    let socket = temp.path().join("daemon.sock");
    // The daemon serves a mount point only strictly beneath the caller's
    // per-user root `<base>/<uid>/`, which it makes; the base is the test's
    // own and writable by no one else.
    let user_root_base = temp.path().join("run");
    fs::create_dir_all(&user_root_base).expect("create AgentHarborFS per-user root base");
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&user_root_base, fs::Permissions::from_mode(0o755))
            .expect("chmod AgentHarborFS per-user root base");
    }
    let uid = {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(temp.path()).expect("stat tempdir").uid()
    };
    let mount_point = user_root_base.join(uid.to_string()).join("mount");
    let runtime_dir = temp.path().join("runtime");
    let log_dir = temp.path().join("logs");
    fs::create_dir_all(&runtime_dir).expect("create AgentHarborFS runtime dir");
    fs::create_dir_all(&log_dir).expect("create AgentHarborFS log dir");
    writeln!(
        log.file,
        "test_daemon socket={} mount_point={} runtime_dir={} log_dir={}",
        socket.display(),
        mount_point.display(),
        runtime_dir.display(),
        log_dir.display()
    )
    .expect("write test daemon paths");

    let mut child = Command::new(&daemon)
        .current_dir(repo_root())
        .arg("--socket-path")
        .arg(&socket)
        .arg("--log-dir")
        .arg(&log_dir)
        .arg("--log-level")
        .arg("debug")
        .env("AGENTHARBORFS_FUSE_RUNTIME_DIR", &runtime_dir)
        .env("AGENTHARBORFSD_USER_ROOT", &user_root_base)
        .env("AGENTHARBORFS_FUSE_HOST_BIN", &host)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|error| {
            panic!(
                "spawn AgentHarborFS test daemon {} failed: {error}; {}",
                daemon.display(),
                log.failure_hint()
            )
        });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut last_stderr = String::new();
    while std::time::Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("poll AgentHarborFS test daemon") {
            panic!(
                "AgentHarborFS test daemon exited during startup with status {status}; {}",
                log.failure_hint()
            );
        }

        let ping = Command::new(&daemonctl)
            .current_dir(repo_root())
            .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
            .args(["--socket-path"])
            .arg(&socket)
            .arg("ping")
            .reliable_output()
            .expect("ping AgentHarborFS test daemon");
        if ping.status.success() {
            return AgentHarborFsTestDaemon {
                child,
                _temp: temp,
                socket,
                mount_point,
            };
        }
        last_stderr = String::from_utf8_lossy(&ping.stderr).into_owned();
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!(
        "AgentHarborFS test daemon did not become responsive within 15s: {last_stderr}; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "linux")]
fn query_fuse_status(fuse: &AgentHarborFsTestDaemon, log: &mut TestLog) -> FuseStatus {
    let daemonctl = fuse.daemonctl();
    assert!(
        daemonctl.is_file(),
        "required daemon control binary is missing at {}; build it before running M4 FUSE safety; {}",
        daemonctl.display(),
        log.failure_hint()
    );

    writeln!(log.file, "daemon_socket={}", fuse.socket.display()).expect("write daemon socket log");

    let mut status_output = daemonctl_fuse_status(&daemonctl, &fuse.socket);
    writeln!(
        log.file,
        "fuse_status status={} stdout={} stderr={}",
        status_output.status,
        String::from_utf8_lossy(&status_output.stdout),
        String::from_utf8_lossy(&status_output.stderr)
    )
    .expect("write status log");
    if !status_output.status.success()
        && serde_json::from_slice::<FuseStatus>(&status_output.stdout)
            .is_ok_and(|status| status.state == "unmounted")
    {
        mount_agentharborfs_fuse(&daemonctl, &fuse.socket, &fuse.mount_point, log);
        status_output = daemonctl_fuse_status(&daemonctl, &fuse.socket);
        writeln!(
            log.file,
            "fuse_status_after_mount status={} stdout={} stderr={}",
            status_output.status,
            String::from_utf8_lossy(&status_output.stdout),
            String::from_utf8_lossy(&status_output.stderr)
        )
        .expect("write remount status log");
    }
    assert!(
        status_output.status.success(),
        "daemonctl fuse status failed; {}",
        log.failure_hint()
    );
    serde_json::from_slice(&status_output.stdout).expect("parse fuse status JSON")
}

#[cfg(target_os = "linux")]
fn daemonctl_fuse_status(daemonctl: &Path, socket: &Path) -> std::process::Output {
    Command::new(daemonctl)
        .current_dir(repo_root())
        .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .args(["--socket-path"])
        .arg(socket)
        .args(["fuse", "status", "--json"])
        .reliable_output()
        .expect("run daemonctl fuse status")
}

#[cfg(target_os = "linux")]
fn mount_agentharborfs_fuse(
    daemonctl: &Path,
    socket: &Path,
    mount_point: &Path,
    log: &mut TestLog,
) {
    let uid = current_numeric_id("-u", log);
    let gid = current_numeric_id("-g", log);
    let mount_output = Command::new(daemonctl)
        .current_dir(repo_root())
        .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .args(["--socket-path"])
        .arg(socket)
        .args(["fuse", "mount", "--mount-point"])
        .arg(mount_point)
        .args([
            "--backstore",
            "in-memory",
            "--uid",
            &uid,
            "--gid",
            &gid,
            "--json",
        ])
        .reliable_output()
        .expect("run daemonctl fuse mount");
    writeln!(
        log.file,
        "fuse_mount status={} stdout={} stderr={}",
        mount_output.status,
        String::from_utf8_lossy(&mount_output.stdout),
        String::from_utf8_lossy(&mount_output.stderr)
    )
    .expect("write fuse mount log");
    assert!(
        mount_output.status.success(),
        "daemonctl fuse mount failed; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "linux")]
fn current_numeric_id(flag: &str, log: &TestLog) -> String {
    let output = Command::new("id")
        .arg(flag)
        .reliable_output()
        .unwrap_or_else(|error| panic!("run id {flag}: {error}; {}", log.failure_hint()));
    assert!(
        output.status.success(),
        "id {flag} failed: stderr={}; {}",
        String::from_utf8_lossy(&output.stderr),
        log.failure_hint()
    );
    String::from_utf8(output.stdout).expect("id output utf8").trim().to_owned()
}

#[cfg(target_os = "linux")]
fn assert_mount_point_usable(mount_point: &Path, label: &str, log: &TestLog) {
    let metadata = fs::metadata(mount_point).unwrap_or_else(|error| {
        panic!(
            "mount point {} was not stat-able {label}: {error}; {}",
            mount_point.display(),
            log.failure_hint()
        )
    });
    assert!(
        metadata.is_dir(),
        "mount point {} was not a directory {label}; {}",
        mount_point.display(),
        log.failure_hint()
    );
    fs::read_dir(mount_point).unwrap_or_else(|error| {
        panic!(
            "mount point {} was not readable {label}: {error}; {}",
            mount_point.display(),
            log.failure_hint()
        )
    });
}

#[cfg(unix)]
fn run_hook(
    script: &Path,
    fake_bin: &Path,
    fake_systemd: &Path,
    systemctl_log: &Path,
    arguments: &[&str],
    log: &mut TestLog,
) {
    let output = Command::new("sh")
        .arg(script)
        .args(arguments)
        .env(
            "PATH",
            format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap()),
        )
        .env("SYSTEMCTL_LOG", systemctl_log)
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", fake_systemd)
        .env("AH_NFPM_SYSTEMD_SERVICE_FILE", systemctl_log)
        .reliable_output()
        .expect("run package hook");
    writeln!(
        log.file,
        "hook={} args={:?} status={} stdout={} stderr={}",
        script.display(),
        arguments,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write hook log");
    assert!(
        output.status.success(),
        "hook {} {arguments:?} failed; {}",
        script.display(),
        log.failure_hint()
    );
}

#[cfg(unix)]
fn clear_log(path: &Path) {
    fs::write(path, "").expect("clear systemctl log");
}

#[cfg(unix)]
fn assert_log_lines_exactly(log_path: &Path, expected: &[&str], log: &TestLog) {
    let contents = fs::read_to_string(log_path).expect("read systemctl log");
    let actual: Vec<&str> = contents.lines().collect();
    assert_eq!(
        actual,
        expected,
        "systemctl log was not exact; contents={contents:?}; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "linux")]
struct MappedFile {
    ptr: *mut std::ffi::c_void,
    len: usize,
}

#[cfg(target_os = "linux")]
impl MappedFile {
    fn open(path: &Path) -> Self {
        let file = File::open(path).expect("open file to map");
        let len = file.metadata().expect("mapped file metadata").len() as usize;
        assert!(len > 0, "mapped file must not be empty");
        let ptr = unsafe { linux_mmap::mmap_readonly_private(file.as_raw_fd(), len) };
        assert_ne!(ptr, linux_mmap::MAP_FAILED, "mmap failed");
        Self { ptr, len }
    }
}

#[cfg(target_os = "linux")]
impl Drop for MappedFile {
    fn drop(&mut self) {
        let rc = unsafe { linux_mmap::munmap(self.ptr, self.len) };
        assert_eq!(rc, 0, "munmap failed");
    }
}

#[cfg(target_os = "linux")]
mod linux_mmap {
    use std::ffi::c_void;
    use std::os::fd::RawFd;
    use std::os::raw::{c_int, c_long};

    pub const MAP_FAILED: *mut c_void = !0usize as *mut c_void;

    const PROT_READ: c_int = 0x1;
    const MAP_PRIVATE: c_int = 0x02;

    unsafe extern "C" {
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: c_long,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, len: usize) -> c_int;
    }

    pub unsafe fn mmap_readonly_private(fd: RawFd, len: usize) -> *mut c_void {
        unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, fd, 0) }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-activation-store");
        fs::create_dir_all(&log_dir).expect("create log dir");
        // The log name has to be unique per run, not just per process:
        // `TEST_NONCE` restarts at 0 in every process and Windows recycles
        // PIDs aggressively, so `<test>-<pid>-<nonce>` could name a log left
        // behind by an earlier run, and `create_new` then aborted the test
        // before its body ran. The wall-clock stamp separates runs that reuse
        // a PID; the nonce keeps logs distinct inside one process.
        let run_stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "{test_name}-{}-{run_stamp}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create test log {}: {error}", path.display()));
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full test log: {}", self.path.display())
    }
}
