// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, ImmutableLiveReferenceRecord,
    LiveReference, LiveReferenceKind, RuntimeRootSource, VersionId,
};
#[cfg(unix)]
use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn e2e_activation_store_switch_preserves_live_runner_payload() {
    let mut log = TestLog::new("e2e_activation_store_switch_preserves_live_runner_payload");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");

    let v1 = VersionId::new("1.0.0").expect("v1");
    let v2 = VersionId::new("1.1.0").expect("v2");
    let v1_root = stage_payload(&store, &v1, "runner-v1", &mut log);
    stage_payload(&store, &v2, "runner-v2", &mut log);

    store.activate_version(&v1).expect("activate v1");
    let runner = LiveReference::activation_runner(
        "runner-session-01",
        std::process::id(),
        v1.clone(),
        v1_root.clone(),
    );
    store.write_live_reference(&runner).expect("write runner manifest");

    store.activate_version(&v2).expect("activate v2");

    let current = store.current_version().expect("current version");
    assert_eq!(current.as_ref(), Some(&v2), "{}", log.failure_hint());
    assert_eq!(
        fs::read_to_string(v1_root.join("bin/runner-payload")).expect("read v1 payload"),
        "runner-v1\n",
        "live runner payload changed after activation switch; {}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_to_string(store.version_root(&v2).join("bin").join("runner-payload"))
            .expect("read v2 payload"),
        "runner-v2\n",
        "new payload was not staged independently; {}",
        log.failure_hint()
    );

    let cleanup = store.cleanup_version(&v1);
    assert_live_blocker(cleanup, "runner-session-01", &log);
    assert!(
        v1_root.exists(),
        "cleanup removed a live runner payload; {}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_package_hooks_do_not_stop_running_services_on_upgrade() {
    use std::os::unix::fs::PermissionsExt;

    let mut log = TestLog::new("e2e_package_hooks_do_not_stop_running_services_on_upgrade");
    let temp = TempDir::new().expect("tempdir");
    let fake_bin = temp.path().join("bin");
    let fake_systemd = temp.path().join("run-systemd-system");
    let systemctl_log = temp.path().join("systemctl.log");
    fs::create_dir_all(&fake_bin).expect("create fake bin");
    fs::create_dir_all(&fake_systemd).expect("create fake systemd runtime");

    let systemctl = fake_bin.join("systemctl");
    fs::write(
        &systemctl,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$SYSTEMCTL_LOG\"\n",
    )
    .expect("write fake systemctl");
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))
        .expect("chmod fake systemctl");

    let script = repo_root().join("packaging/nfpm/scripts/preremove.sh");

    run_hook(
        &script,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["upgrade"],
        &mut log,
    );
    assert_log_absent(
        &systemctl_log,
        "stop ah-fs-snapshots-daemon",
        "upgrade hook must not stop snapshot service",
        &log,
    );
    assert_log_absent(
        &systemctl_log,
        "disable ah-fs-snapshots-daemon",
        "upgrade hook must not disable snapshot service",
        &log,
    );

    fs::write(&systemctl_log, "").expect("clear systemctl log");
    run_hook(
        &script,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["1"],
        &mut log,
    );
    assert_log_absent(
        &systemctl_log,
        "stop ah-fs-snapshots-daemon",
        "RPM upgrade hook must not stop snapshot service",
        &log,
    );
    assert_log_absent(
        &systemctl_log,
        "disable ah-fs-snapshots-daemon",
        "RPM upgrade hook must not disable snapshot service",
        &log,
    );

    fs::write(&systemctl_log, "").expect("clear systemctl log");
    run_hook(
        &script,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["remove"],
        &mut log,
    );
    assert_log_contains(
        &systemctl_log,
        "stop ah-fs-snapshots-daemon",
        "final removal must still stop snapshot service",
        &log,
    );
    assert_log_contains(
        &systemctl_log,
        "disable ah-fs-snapshots-daemon",
        "final removal must still disable snapshot service",
        &log,
    );

    fs::write(&systemctl_log, "").expect("clear systemctl log");
    run_hook(
        &script,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &["0"],
        &mut log,
    );
    assert_log_contains(
        &systemctl_log,
        "stop ah-fs-snapshots-daemon",
        "RPM final erase must still stop snapshot service",
        &log,
    );
    assert_log_contains(
        &systemctl_log,
        "disable ah-fs-snapshots-daemon",
        "RPM final erase must still disable snapshot service",
        &log,
    );

    fs::write(&systemctl_log, "").expect("clear systemctl log");
    run_hook(
        &script,
        &fake_bin,
        &fake_systemd,
        &systemctl_log,
        &[],
        &mut log,
    );
    assert_log_contains(
        &systemctl_log,
        "stop ah-fs-snapshots-daemon",
        "no-argument nFPM final removal must still stop snapshot service",
        &log,
    );
    assert_log_contains(
        &systemctl_log,
        "disable ah-fs-snapshots-daemon",
        "no-argument nFPM final removal must still disable snapshot service",
        &log,
    );
}

#[test]
// "linux-native" payload + daemon-generation (systemd) reference detection are
// Linux-specific; the Windows side of `ah_activation_store` does not enumerate
// daemon-generation references (would need systemd/cgroup equivalents).
#[cfg(target_os = "linux")]
fn e2e_linux_native_payload_cleanup_refuses_live_versions() {
    let mut log = TestLog::new("e2e_linux_native_payload_cleanup_refuses_live_versions");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("var/lib/agent-harbor")).expect("store");
    let v1 = VersionId::new("2026.05.23-linux-native").expect("version");
    let v2 = VersionId::new("2026.05.24-linux-native").expect("version");
    let v1_root = stage_payload(&store, &v1, "native-v1", &mut log);
    stage_payload(&store, &v2, "native-v2", &mut log);
    store.activate_version(&v2).expect("activate newer version");

    store
        .write_live_reference(&LiveReference::activation_daemon(
            "daemon-generation-7",
            4242,
            v1.clone(),
            v1_root.join("bin/ah"),
        ))
        .expect("write daemon reference");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "runner-native-01",
            4243,
            v1.clone(),
            v1_root.join("share/agent-harbor/ah-lib"),
        ))
        .expect("write runner reference");

    assert_live_blocker(store.cleanup_version(&v1), "daemon-generation-7", &log);
    assert!(
        v1_root.exists(),
        "linux native cleanup deleted a live version root; {}",
        log.failure_hint()
    );

    store
        .remove_live_reference("daemon-generation-7")
        .expect("remove daemon reference");
    store
        .remove_live_reference("runner-native-01")
        .expect("remove runner reference");
    let outcome = store.cleanup_version(&v1).expect("cleanup inactive v1");
    assert_eq!(
        outcome,
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !v1_root.exists(),
        "inactive linux native version root remained after cleanup; {}",
        log.failure_hint()
    );
}

#[test]
fn e2e_activation_store_refuses_current_cleanup_and_unsafe_manifests() {
    let mut log = TestLog::new("e2e_activation_store_refuses_current_cleanup_and_unsafe_manifests");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("2026.05.23-current").expect("version");
    let version_root = stage_payload(&store, &version, "current-version", &mut log);
    store.activate_version(&version).expect("activate current");

    match store.cleanup_version(&version) {
        Err(ActivationStoreError::CurrentVersion { version: blocked }) => {
            assert_eq!(
                blocked.as_str(),
                "2026.05.23-current",
                "{}",
                log.failure_hint()
            );
        }
        other => panic!(
            "current version cleanup was not refused, got {other:?}; {}",
            log.failure_hint()
        ),
    }
    assert!(
        version_root.exists(),
        "current version root was deleted; {}",
        log.failure_hint()
    );

    assert!(
        VersionId::new("../escape").is_err(),
        "path-traversing version id was accepted; {}",
        log.failure_hint()
    );

    let relative_reference = LiveReference::activation_runner(
        "relative-root",
        7001,
        version,
        PathBuf::from("relative/payload"),
    );
    assert!(
        matches!(
            store.write_live_reference(&relative_reference),
            Err(ActivationStoreError::RelativeRuntimeRoot { .. })
        ),
        "relative live-reference root was accepted; {}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_nix_reference_removal_refuses_non_symlink_gc_root() {
    let log = TestLog::new("e2e_nix_reference_removal_refuses_non_symlink_gc_root");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("state/agent-harbor")).expect("store");
    let nix_store_path = temp.path().join("nix/store/hash-agent-harbor-unsafe-gc");
    let gc_root = temp.path().join("nix/var/nix/gcroots/per-user/tester/nix-runner-unsafe");
    fs::create_dir_all(&nix_store_path).expect("create fake nix store path");
    fs::create_dir_all(gc_root.parent().expect("gc root parent")).expect("create gc root parent");
    fs::write(&gc_root, "not a symlink\n").expect("write unsafe gc root file");

    store
        .write_live_reference(&LiveReference::immutable_package_root_with_gc_root(
            "nix-runner-unsafe",
            LiveReferenceKind::Runner,
            Some(7171),
            "nix",
            nix_store_path,
            Some(gc_root.clone()),
        ))
        .expect("write unsafe nix reference");

    assert!(
        matches!(
            store.remove_live_reference("nix-runner-unsafe"),
            Err(ActivationStoreError::UnsafeGcRoot { .. })
        ),
        "non-symlink GC root removal was not refused; {}",
        log.failure_hint()
    );
    assert!(
        gc_root.exists(),
        "unsafe GC root regular file was deleted; {}",
        log.failure_hint()
    );
    assert!(
        store
            .live_references()
            .expect("live references")
            .iter()
            .any(|reference| reference.reference_id == "nix-runner-unsafe"),
        "live reference was removed after GC-root refusal; {}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_nix_current_root_points_to_immutable_store_path() {
    let log = TestLog::new("e2e_nix_current_root_points_to_immutable_store_path");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("state/agent-harbor")).expect("store");
    let nix_store_path = temp.path().join("nix/store/hash-agent-harbor-0.2.0");
    fs::create_dir_all(nix_store_path.join("bin")).expect("create fake nix store path");
    fs::write(nix_store_path.join("bin/ah"), "nix-current\n").expect("write fake ah");

    let mut metadata = BTreeMap::new();
    metadata.insert("runtime_channel".to_string(), "nix".to_string());
    metadata.insert("activation_tool".to_string(), "home-manager".to_string());
    metadata.insert("flake_input".to_string(), "agent-harbor".to_string());
    let current = store
        .activate_immutable_package_root("nix", nix_store_path.clone(), metadata.clone())
        .expect("activate immutable package root");

    assert_eq!(current.root, nix_store_path, "{}", log.failure_hint());
    assert_eq!(
        current.source,
        RuntimeRootSource::ImmutablePackageRoot {
            channel: "nix".to_string()
        },
        "{}",
        log.failure_hint()
    );
    assert_eq!(current.metadata, metadata, "{}", log.failure_hint());
    assert_eq!(
        store.current_root().expect("current root").as_ref(),
        Some(&nix_store_path),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        store.current_version().expect("current version"),
        None,
        "Nix current roots must not be misreported as activation-store versions; {}",
        log.failure_hint()
    );
    assert_eq!(
        store.current_runtime().expect("current runtime").as_ref(),
        Some(&current),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_link(store.root().join("current")).expect("current symlink"),
        nix_store_path,
        "{}",
        log.failure_hint()
    );
}

#[test]
// Asserts the full LiveReferenceKind set (Mount, Daemon, MappedShim, Runner,
// VoiceSession) is detected. The Windows side of `ah_activation_store`
// currently only enumerates Runner references; Mount/Daemon/MappedShim/
// VoiceSession need OpenProcess / EnumProcessModules / WinFsp queries that
// aren't wired up yet. Un-gate once those land.
#[cfg(unix)]
fn e2e_activation_store_cleanup_refuses_every_live_reference_kind() {
    let mut log = TestLog::new("e2e_activation_store_cleanup_refuses_every_live_reference_kind");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("var/lib/agent-harbor")).expect("store");
    let v1 = VersionId::new("2026.05.23-all-live-kinds").expect("version");
    let v2 = VersionId::new("2026.05.24-all-live-kinds").expect("version");
    let v1_root = stage_payload(&store, &v1, "all-live-kinds-v1", &mut log);
    stage_payload(&store, &v2, "all-live-kinds-v2", &mut log);
    store.activate_version(&v2).expect("activate newer version");

    let live_references = [
        (
            "daemon-generation-8",
            LiveReferenceKind::Daemon,
            Some(8101),
            v1_root.join("bin/ah"),
        ),
        (
            "runner-session-8",
            LiveReferenceKind::Runner,
            Some(8102),
            v1_root.join("share/agent-harbor/ah-lib"),
        ),
        (
            "agentharborfs-mount-8",
            LiveReferenceKind::Mount,
            Some(8103),
            v1_root.join("libexec/agentharborfs-fuse-host"),
        ),
        (
            "mapped-shim-8",
            LiveReferenceKind::MappedShim,
            Some(8104),
            v1_root.join("lib/agent-harbor/interpose-shim.so"),
        ),
        (
            "voice-session-8",
            LiveReferenceKind::VoiceSession,
            Some(8105),
            v1_root.join("share/agent-harbor/voice/piper-model.onnx"),
        ),
    ];

    for (reference_id, kind, pid, root) in &live_references {
        store
            .write_live_reference(&LiveReference::activation_version(
                *reference_id,
                kind.clone(),
                *pid,
                v1.clone(),
                root,
            ))
            .unwrap_or_else(|error| {
                panic!(
                    "write {reference_id} reference: {error}; {}",
                    log.failure_hint()
                )
            });
    }

    assert_live_blockers_exactly(
        store.cleanup_version(&v1),
        &[
            ("agentharborfs-mount-8", LiveReferenceKind::Mount),
            ("daemon-generation-8", LiveReferenceKind::Daemon),
            ("mapped-shim-8", LiveReferenceKind::MappedShim),
            ("runner-session-8", LiveReferenceKind::Runner),
            ("voice-session-8", LiveReferenceKind::VoiceSession),
        ],
        &log,
    );
    assert!(
        v1_root.exists(),
        "cleanup deleted a version root with live references; {}",
        log.failure_hint()
    );

    for (reference_id, _, _, _) in &live_references {
        store.remove_live_reference(reference_id).unwrap_or_else(|error| {
            panic!(
                "remove {reference_id} reference: {error}; {}",
                log.failure_hint()
            )
        });
    }
    assert_eq!(
        store.cleanup_version(&v1).expect("cleanup inactive v1"),
        CleanupOutcome::RemovedVersion {
            version: v1,
            root: v1_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !v1_root.exists(),
        "inactive version root remained after all references were removed; {}",
        log.failure_hint()
    );
}

#[test]
fn e2e_homebrew_cleanup_cannot_delete_live_runner_payload() {
    let log = TestLog::new("e2e_homebrew_cleanup_cannot_delete_live_runner_payload");
    let temp = TempDir::new().expect("tempdir");
    let store =
        ActivationStore::open(temp.path().join("homebrew-prefix/var/agent-harbor")).expect("store");
    let keg = temp.path().join("homebrew-prefix/Cellar/agent-harbor/1.2.3");
    fs::create_dir_all(keg.join("bin")).expect("create keg");
    fs::write(keg.join("bin/ah"), "homebrew-keg-runner\n").expect("write keg payload");

    store
        .write_live_reference(&LiveReference::immutable_package_root(
            "homebrew-runner-01",
            LiveReferenceKind::Runner,
            Some(5151),
            "homebrew",
            keg.clone(),
        ))
        .expect("write pinned keg reference");

    assert_live_blocker(
        store.cleanup_external_root(&keg),
        "homebrew-runner-01",
        &log,
    );
    assert!(
        keg.join("bin/ah").exists(),
        "homebrew cleanup simulation deleted a live pinned keg; {}",
        log.failure_hint()
    );

    store
        .remove_live_reference("homebrew-runner-01")
        .expect("remove pinned keg reference");
    assert_eq!(
        store.cleanup_external_root(&keg).expect("external cleanup guard"),
        CleanupOutcome::ExternalRootNotManaged { root: keg },
        "{}",
        log.failure_hint()
    );
}

// All three `e2e_nix_*_gc_root_*` tests below call `create_symlink_gc_root`,
// which is defined `#[cfg(unix)]` because Windows has no native
// `symlink_to_dir` story for unprivileged users in the Nix GC-root
// model these tests assert against.  Gate the tests to unix so the
// Windows build can compile (the production code being tested is
// Linux/macOS-only in any case — see the `cfg(target_os = "linux")`
// fixture at L203).
#[cfg(unix)]
#[test]
fn e2e_nix_runner_gc_root_preserves_live_closure() {
    let log = TestLog::new("e2e_nix_runner_gc_root_preserves_live_closure");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("state/agent-harbor")).expect("store");
    let nix_store_path = temp.path().join("nix/store/hash-agent-harbor-1.0.0");
    let gc_roots = temp.path().join("nix/var/nix/gcroots/per-user/tester");
    fs::create_dir_all(nix_store_path.join("bin")).expect("create fake nix store path");
    fs::write(nix_store_path.join("bin/ah"), "nix-runner\n").expect("write fake nix payload");
    let gc_root = gc_roots.join("nix-runner-01");
    create_symlink_gc_root(&nix_store_path, &gc_root);

    let reference = store
        .record_immutable_live_reference(ImmutableLiveReferenceRecord {
            reference_id: "nix-runner-01".to_string(),
            kind: LiveReferenceKind::Runner,
            pid: 6161,
            channel: "nix".to_string(),
            root: nix_store_path.clone(),
            gc_root: Some(gc_root.clone()),
            metadata: BTreeMap::new(),
        })
        .expect("record runner reference");
    assert!(
        reference.runtime_root.gc_root.as_ref() == Some(&gc_root),
        "runner did not record the package-manager GC root; {}",
        log.failure_hint()
    );
    assert_live_blocker(
        store.cleanup_external_root(&nix_store_path),
        "nix-runner-01",
        &log,
    );

    store
        .remove_live_reference("nix-runner-01")
        .expect("remove nix runner reference");
    assert!(
        !gc_root.exists(),
        "nix runner GC root remained after reference removal; {}",
        log.failure_hint()
    );
    assert_eq!(
        store.cleanup_external_root(&nix_store_path).expect("external cleanup guard"),
        CleanupOutcome::ExternalRootNotManaged {
            root: nix_store_path
        },
        "{}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_immutable_live_reference_uses_package_manager_gc_root_without_creating_it() {
    let log = TestLog::new(
        "e2e_immutable_live_reference_uses_package_manager_gc_root_without_creating_it",
    );
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("state/agent-harbor")).expect("store");
    let nix_store_dir = temp.path().join("nix/store");
    let nix_store_path = nix_store_dir.join("hash-agent-harbor-0.3.0");
    let gc_roots = temp.path().join("state/agent-harbor/nix-gcroots");
    let gc_root = gc_roots.join("runner-created-by-wrapper");
    fs::create_dir_all(nix_store_path.join("bin")).expect("create fake nix store path");
    create_symlink_gc_root(&nix_store_path, &gc_root);

    let reference = store
        .record_immutable_live_reference(ImmutableLiveReferenceRecord {
            reference_id: "nix-indirect-root-runner".to_string(),
            kind: LiveReferenceKind::Runner,
            pid: 6363,
            channel: "nix".to_string(),
            root: nix_store_path.clone(),
            gc_root: Some(gc_root.clone()),
            metadata: BTreeMap::new(),
        })
        .expect("record runner reference with externally-created GC root");

    assert_eq!(
        reference.runtime_root.gc_root.as_ref(),
        Some(&gc_root),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_link(&gc_root).expect("gc root symlink"),
        nix_store_path,
        "{}",
        log.failure_hint()
    );

    store
        .remove_live_reference("nix-indirect-root-runner")
        .expect("remove runner reference");
    assert!(
        !gc_root.exists(),
        "indirect GC-root symlink remained after reference removal; {}",
        log.failure_hint()
    );
}

#[test]
#[cfg(unix)]
fn e2e_nix_daemon_and_runner_gc_roots_preserve_live_closure() {
    let log = TestLog::new("e2e_nix_daemon_and_runner_gc_roots_preserve_live_closure");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("state/agent-harbor")).expect("store");
    let nix_store_path = temp.path().join("nix/store/hash-agent-harbor-0.2.1");
    let gc_roots = temp.path().join("nix/var/nix/gcroots/per-user/tester");
    fs::create_dir_all(nix_store_path.join("bin")).expect("create fake nix store path");
    fs::write(nix_store_path.join("bin/ah"), "nix-daemon-runner\n").expect("write fake ah");
    let daemon_gc = gc_roots.join("nix-daemon-01");
    let runner_gc = gc_roots.join("nix-runner-02");
    create_symlink_gc_root(&nix_store_path, &daemon_gc);
    create_symlink_gc_root(&nix_store_path, &runner_gc);

    let daemon = store
        .record_immutable_live_reference(ImmutableLiveReferenceRecord {
            reference_id: "nix-daemon-01".to_string(),
            kind: LiveReferenceKind::Daemon,
            pid: 6261,
            channel: "nix".to_string(),
            root: nix_store_path.clone(),
            gc_root: Some(daemon_gc.clone()),
            metadata: BTreeMap::new(),
        })
        .expect("record daemon reference");
    let runner = store
        .record_immutable_live_reference(ImmutableLiveReferenceRecord {
            reference_id: "nix-runner-02".to_string(),
            kind: LiveReferenceKind::Runner,
            pid: 6262,
            channel: "nix".to_string(),
            root: nix_store_path.clone(),
            gc_root: Some(runner_gc.clone()),
            metadata: BTreeMap::new(),
        })
        .expect("record runner reference");

    assert_eq!(daemon.runtime_root.gc_root.as_ref(), Some(&daemon_gc));
    assert_eq!(runner.runtime_root.gc_root.as_ref(), Some(&runner_gc));
    assert_eq!(
        fs::read_link(&daemon_gc).expect("daemon gc symlink"),
        nix_store_path,
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_link(&runner_gc).expect("runner gc symlink"),
        nix_store_path,
        "{}",
        log.failure_hint()
    );
    assert_live_blockers_exactly(
        store.cleanup_external_root(&nix_store_path),
        &[
            ("nix-daemon-01", LiveReferenceKind::Daemon),
            ("nix-runner-02", LiveReferenceKind::Runner),
        ],
        &log,
    );

    store
        .remove_live_reference("nix-daemon-01")
        .expect("remove nix daemon reference");
    assert!(
        !daemon_gc.exists(),
        "daemon GC root remained after reference removal; {}",
        log.failure_hint()
    );
    assert!(
        runner_gc.exists(),
        "runner GC root was removed with the daemon reference; {}",
        log.failure_hint()
    );
    assert_live_blocker(
        store.cleanup_external_root(&nix_store_path),
        "nix-runner-02",
        &log,
    );

    store
        .remove_live_reference("nix-runner-02")
        .expect("remove nix runner reference");
    assert!(
        !runner_gc.exists(),
        "runner GC root remained after reference removal; {}",
        log.failure_hint()
    );
    assert_eq!(
        store.cleanup_external_root(&nix_store_path).expect("external cleanup guard"),
        CleanupOutcome::ExternalRootNotManaged {
            root: nix_store_path
        },
        "{}",
        log.failure_hint()
    );
}

fn stage_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    let staged = store
        .stage_version(version.clone())
        .unwrap_or_else(|error| panic!("stage {version}: {error}; {}", log.failure_hint()));
    fs::create_dir_all(staged.path().join("bin")).expect("create staged bin");
    fs::create_dir_all(staged.path().join("share/agent-harbor/ah-lib"))
        .expect("create staged ah-lib");
    fs::write(
        staged.path().join("bin/runner-payload"),
        format!("{marker}\n"),
    )
    .expect("write runner payload");
    fs::write(
        staged.path().join("share/agent-harbor/ah-lib/version"),
        marker,
    )
    .expect("write ah-lib marker");
    let final_root = staged.commit().expect("commit staged payload");
    writeln!(log.file, "staged {version} at {}", final_root.display()).expect("write log");
    final_root
}

fn assert_live_blocker<T: std::fmt::Debug>(
    result: Result<T, ActivationStoreError>,
    expected_reference: &str,
    log: &TestLog,
) {
    match result {
        Err(ActivationStoreError::LiveReferences { blockers, .. }) => assert!(
            blockers.iter().any(|blocker| blocker.reference_id == expected_reference),
            "cleanup blockers did not include {expected_reference}; blockers: {blockers:#?}; {}",
            log.failure_hint()
        ),
        other => panic!(
            "expected live-reference cleanup refusal for {expected_reference}, got {other:?}; {}",
            log.failure_hint()
        ),
    }
}

fn assert_live_blockers_exactly<T: std::fmt::Debug>(
    result: Result<T, ActivationStoreError>,
    expected: &[(&str, LiveReferenceKind)],
    log: &TestLog,
) {
    let Err(ActivationStoreError::LiveReferences { mut blockers, .. }) = result else {
        panic!(
            "expected live-reference cleanup refusal, got {result:?}; {}",
            log.failure_hint()
        );
    };
    blockers.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));

    let actual: Vec<(&str, LiveReferenceKind)> = blockers
        .iter()
        .map(|blocker| (blocker.reference_id.as_str(), blocker.kind.clone()))
        .collect();
    assert_eq!(actual, expected, "{}", log.failure_hint());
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
        .reliable_output()
        .expect("run preremove hook");
    writeln!(
        log.file,
        "hook {:?} status={} stdout={} stderr={}",
        arguments,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .expect("write log");
    assert!(
        output.status.success(),
        "hook {arguments:?} failed; {}",
        log.failure_hint()
    );
}

fn assert_log_contains(log_path: &Path, needle: &str, message: &str, log: &TestLog) {
    let contents = fs::read_to_string(log_path).unwrap_or_default();
    assert!(
        contents.contains(needle),
        "{message}; systemctl log was `{contents}`; {}",
        log.failure_hint()
    );
}

fn assert_log_absent(log_path: &Path, needle: &str, message: &str, log: &TestLog) {
    let contents = fs::read_to_string(log_path).unwrap_or_default();
    assert!(
        !contents.contains(needle),
        "{message}; systemctl log was `{contents}`; {}",
        log.failure_hint()
    );
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

#[cfg(unix)]
fn create_symlink_gc_root(target: &Path, gc_root: &Path) {
    use std::os::unix::fs::symlink;

    if let Some(parent) = gc_root.parent() {
        fs::create_dir_all(parent).expect("create GC-root parent");
    }
    symlink(target, gc_root).expect("create package-manager GC root");
}

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let repo_root = repo_root();
        let log_dir = repo_root.join("target/test-logs/ah-activation-store");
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
