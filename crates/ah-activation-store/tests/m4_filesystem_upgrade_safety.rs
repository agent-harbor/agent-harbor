// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, LiveReference, LiveReferenceKind,
    VersionId,
};
#[cfg(target_os = "linux")]
use ah_activation_store::{ProcessFileReferenceKind, collect_process_file_references_under_root};
#[cfg(target_os = "linux")]
use serde::Deserialize;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
// `std::os::fd` is Unix-only; this trait is only used by the Linux mmap helper.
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
#[serial_test::file_serial(agentfs)]
fn e2e_hot_upgrade_agentfs_fuse_mount_survives_activation_switch() {
    let mut log = TestLog::new("e2e_hot_upgrade_agentfs_fuse_mount_survives_activation_switch");
    let _daemon = ensure_agentfs_daemon_running(&mut log);
    let before = query_fuse_status(&mut log);
    assert_eq!(before.state, "running", "{}", log.failure_hint());
    assert!(
        before.pid > 0,
        "FUSE host pid was zero; {}",
        log.failure_hint()
    );
    assert_mount_point_usable(&before.mount_point, "before activation", &log);

    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let v1 = VersionId::new("m4-agentfs-fuse-n").expect("v1");
    let v2 = VersionId::new("m4-agentfs-fuse-n-plus-1").expect("v2");
    let v1_root = stage_agentfs_payload(&store, &v1, "fuse-host-v1", &mut log);
    stage_agentfs_payload(&store, &v2, "fuse-host-v2", &mut log);
    store.activate_version(&v1).expect("activate v1");

    store
        .write_live_reference(&LiveReference::activation_mount(
            "agentfs-fuse-live-mount",
            before.pid.try_into().expect("pid fits u32"),
            v1.clone(),
            v1_root.clone(),
        ))
        .expect("write mount reference");
    store.activate_version(&v2).expect("activate v2");

    let after = query_fuse_status(&mut log);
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
        "agentfs-fuse-live-mount",
        LiveReferenceKind::Mount,
        &log,
    );

    store
        .remove_live_reference("agentfs-fuse-live-mount")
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
    let old_host = v1_root.join("resources/winfsp/agentfs-winfsp-host.exe");
    let new_host = v2_root.join("resources/winfsp/agentfs-winfsp-host.exe");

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
    let old_extension = v1_root.join("Library/Extensions/AgentFS.fs/Contents/MacOS/AgentFS");
    let new_extension = v2_root.join("Library/Extensions/AgentFS.fs/Contents/MacOS/AgentFS");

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
fn stage_agentfs_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    stage_payload_file(store, version, "libexec/agentfs-fuse-host", marker, log)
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
        "resources/winfsp/agentfs-winfsp-host.exe",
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
        "Library/Extensions/AgentFS.fs/Contents/MacOS/AgentFS",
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
fn query_fuse_status(log: &mut TestLog) -> FuseStatus {
    let daemonctl = daemonctl_path(log);
    let socket = agentfs_socket_path(&daemonctl, log);
    writeln!(log.file, "daemon_socket={socket}").expect("write daemon socket log");

    let mut status_output = daemonctl_fuse_status(&daemonctl, &socket);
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
        mount_agentfs_fuse(&daemonctl, &socket, log);
        status_output = daemonctl_fuse_status(&daemonctl, &socket);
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
fn daemonctl_fuse_status(daemonctl: &Path, socket: &str) -> std::process::Output {
    Command::new(daemonctl)
        .current_dir(repo_root())
        .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .args(["--socket-path", socket, "fuse", "status", "--json"])
        .output()
        .expect("run daemonctl fuse status")
}

#[cfg(target_os = "linux")]
fn daemonctl_path(log: &TestLog) -> PathBuf {
    let daemonctl = repo_root().join("target").join("release").join("ah-fs-snapshots-daemonctl");
    assert!(
        daemonctl.is_file(),
        "required daemon control binary is missing at {}; build it before running M4 FUSE safety; {}",
        daemonctl.display(),
        log.failure_hint()
    );
    daemonctl
}

#[cfg(target_os = "linux")]
fn agentfs_socket_path(_daemonctl: &Path, _log: &TestLog) -> String {
    PathBuf::from("/tmp")
        .join(format!("ah-afs-m4-{}.sock", std::process::id()))
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "linux")]
fn agentfs_test_base_dir() -> PathBuf {
    repo_root().join("target").join("agentfs-test-runtime").join("m4")
}

#[cfg(target_os = "linux")]
struct AgentfsDaemonGuard {
    child: Option<Child>,
    daemonctl: PathBuf,
    socket: String,
    runtime_dir: Option<PathBuf>,
    log_dir: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl Drop for AgentfsDaemonGuard {
    fn drop(&mut self) {
        if self.child.is_some() {
            let _ = Command::new(&self.daemonctl)
                .current_dir(repo_root())
                .args(["--socket-path", &self.socket, "fuse", "unmount"])
                .output();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            let socket_path = PathBuf::from(&self.socket);
            let _ = fs::remove_file(&socket_path);
            let _ = fs::remove_file(socket_path.with_extension("pid"));
            let _ = fs::remove_file(socket_path.with_extension("unit"));
        }
        if !std::thread::panicking() {
            if let Some(runtime_dir) = &self.runtime_dir {
                let _ = fs::remove_dir_all(runtime_dir);
            }
            if let Some(log_dir) = &self.log_dir {
                let _ = fs::remove_dir_all(log_dir);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn ensure_agentfs_daemon_running(log: &mut TestLog) -> AgentfsDaemonGuard {
    let daemonctl = daemonctl_path(log);
    let socket = agentfs_socket_path(&daemonctl, log);
    if Command::new(&daemonctl)
        .current_dir(repo_root())
        .args(["--socket-path", &socket, "ping"])
        .output()
        .is_ok_and(|output| output.status.success())
    {
        return AgentfsDaemonGuard {
            child: None,
            daemonctl,
            socket,
            runtime_dir: None,
            log_dir: None,
        };
    }

    let daemon = repo_root().join("target").join("release").join("ah-fs-snapshots-daemon");
    let host = repo_root().join("target").join("release").join("agentfs-fuse-host");
    assert!(
        daemon.is_file(),
        "required daemon binary is missing at {}; {}",
        daemon.display(),
        log.failure_hint()
    );
    assert!(
        host.is_file(),
        "required FUSE host binary is missing at {}; {}",
        host.display(),
        log.failure_hint()
    );

    let socket_path = PathBuf::from(&socket);
    let socket_dir = socket_path.parent().expect("daemon socket parent");
    fs::create_dir_all(socket_dir).expect("create daemon socket dir");
    if socket_path.exists() {
        fs::remove_file(&socket_path).expect("remove stale daemon socket");
    }
    for sidecar in [
        socket_path.with_extension("pid"),
        socket_path.with_extension("unit"),
    ] {
        if sidecar.exists() {
            fs::remove_file(&sidecar).expect("remove stale daemon sidecar");
        }
    }

    let test_base = agentfs_test_base_dir();
    let runtime_dir = test_base
        .join("runtime")
        .join(format!("m4-fuse-runtime-{}", std::process::id()));
    let log_dir = test_base.join("logs").join(format!("m4-fuse-daemon-{}", std::process::id()));
    fs::create_dir_all(&runtime_dir).expect("create daemon runtime dir");
    fs::create_dir_all(&log_dir).expect("create daemon log dir");
    let daemon_log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("daemon.log"))
        .expect("create daemon log");
    let daemon_stderr = daemon_log.try_clone().expect("clone daemon log");
    writeln!(
        log.file,
        "starting_local_agentfs_daemon socket={} runtime={} log_dir={}",
        socket,
        runtime_dir.display(),
        log_dir.display()
    )
    .expect("write daemon startup log");

    let mut child = Command::new(&daemon)
        .current_dir(repo_root())
        .arg("--socket-path")
        .arg(&socket)
        .arg("--log-dir")
        .arg(&log_dir)
        .arg("--log-level")
        .arg("debug")
        .env("AGENTFS_FUSE_HOST_BIN", &host)
        .env("AGENTFS_FUSE_RUNTIME_DIR", &runtime_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(daemon_log))
        .stderr(Stdio::from(daemon_stderr))
        .spawn()
        .expect("spawn local AgentFS daemon");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while std::time::Instant::now() < deadline {
        if Command::new(&daemonctl)
            .current_dir(repo_root())
            .args(["--socket-path", &socket, "ping"])
            .output()
            .is_ok_and(|output| output.status.success())
        {
            return AgentfsDaemonGuard {
                child: Some(child),
                daemonctl,
                socket,
                runtime_dir: Some(runtime_dir),
                log_dir: Some(log_dir),
            };
        }
        if let Some(status) = child.try_wait().expect("poll local AgentFS daemon") {
            panic!(
                "local AgentFS daemon exited before becoming responsive with {status}; {}",
                log.failure_hint()
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    let _ = child.kill();
    let _ = child.wait();
    panic!(
        "local AgentFS daemon did not become responsive; {}",
        log.failure_hint()
    );
}

#[cfg(target_os = "linux")]
fn mount_agentfs_fuse(daemonctl: &Path, socket: &str, log: &mut TestLog) {
    let mount_point = agentfs_test_base_dir()
        .join("mounts")
        .join(format!("agentfs-m4-{}", std::process::id()))
        .to_string_lossy()
        .into_owned();
    let uid = current_numeric_id("-u", log);
    let gid = current_numeric_id("-g", log);
    let mount_output = Command::new(daemonctl)
        .current_dir(repo_root())
        .env_remove("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .args([
            "--socket-path",
            socket,
            "fuse",
            "mount",
            "--mount-point",
            &mount_point,
            "--backstore",
            "in-memory",
            "--uid",
            &uid,
            "--gid",
            &gid,
            "--json",
        ])
        .output()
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
        .output()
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
        .output()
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
        let path = log_dir.join(format!(
            "{test_name}-{}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create test log");
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full test log: {}", self.path.display())
    }
}
