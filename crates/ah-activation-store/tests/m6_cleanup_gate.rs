// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, LiveReference, LiveReferenceKind,
    VersionId,
};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[path = "support/fs_lifetime.rs"]
mod fs_lifetime;

#[path = "support/obligation_lifetime.rs"]
mod obligation_lifetime;

fn make_directory_redirect(link: &Path, target: &Path, log: &mut TestLog) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        // Directory junctions need no symlink privilege. Only fixed arguments
        // and paths below our fresh TempDir reach the system command.
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        writeln!(
            log.file,
            "junction stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
        assert!(output.status.success(), "{}", log.failure_hint());
    }
    writeln!(
        log.file,
        "redirect {} -> {}",
        link.display(),
        target.display()
    )
    .unwrap();
}

fn remove_directory_redirect(path: &Path) {
    #[cfg(unix)]
    fs::remove_file(path).unwrap();
    #[cfg(windows)]
    fs::remove_dir(path).unwrap();
}

#[test]
fn e2e_hot_upgrade_cleanup_removes_only_unreferenced_versions() {
    let mut log = TestLog::new("e2e_hot_upgrade_cleanup_removes_only_unreferenced_versions");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");

    let live_old = VersionId::new("m6-live-old-n").expect("live old version");
    let unreferenced_old = VersionId::new("m6-unreferenced-old").expect("unreferenced old version");
    let current = VersionId::new("m6-current-n-plus-1").expect("current version");
    let live_old_root = stage_payload(&store, &live_old, "live-old", &mut log);
    let unreferenced_root = stage_payload(&store, &unreferenced_old, "unreferenced", &mut log);
    let current_root = stage_payload(&store, &current, "current", &mut log);
    store.activate_version(&current).expect("activate current");

    let live_references = [
        (
            "m6-daemon-generation",
            LiveReferenceKind::Daemon,
            Some(std::process::id()),
            live_old_root.join("bin/ah"),
        ),
        (
            "m6-runner-session",
            LiveReferenceKind::Runner,
            Some(std::process::id()),
            live_old_root.join("share/agent-harbor/ah-lib"),
        ),
        (
            "m6-agentharborfs-mount",
            LiveReferenceKind::Mount,
            Some(std::process::id()),
            live_old_root.join("libexec/agentharborfs-fuse-host"),
        ),
        (
            "m6-mapped-shim",
            LiveReferenceKind::MappedShim,
            Some(std::process::id()),
            live_old_root.join("lib/agent-harbor/interpose-shim.so"),
        ),
        (
            "m6-voice-session",
            LiveReferenceKind::VoiceSession,
            Some(std::process::id()),
            live_old_root.join("share/agent-harbor/voice/piper-model.onnx"),
        ),
    ];

    for (reference_id, kind, pid, root) in &live_references {
        store
            .write_live_reference(&LiveReference::activation_version(
                *reference_id,
                kind.clone(),
                *pid,
                live_old.clone(),
                root,
            ))
            .unwrap_or_else(|error| {
                panic!(
                    "write {reference_id} live reference: {error}; {}",
                    log.failure_hint()
                )
            });
    }

    assert_eq!(
        store
            .cleanup_version(&unreferenced_old)
            .expect("cleanup unreferenced old version"),
        CleanupOutcome::RemovedVersion {
            version: unreferenced_old,
            root: unreferenced_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !unreferenced_root.exists(),
        "unreferenced old activation root was not removed; {}",
        log.failure_hint()
    );
    assert!(
        live_old_root.exists(),
        "live old activation root was removed while references existed; {}",
        log.failure_hint()
    );
    assert!(
        current_root.exists(),
        "current activation root was removed by old-version cleanup; {}",
        log.failure_hint()
    );

    assert_live_blockers_exactly(
        store.cleanup_version(&live_old),
        &[
            ("m6-agentharborfs-mount", LiveReferenceKind::Mount),
            ("m6-daemon-generation", LiveReferenceKind::Daemon),
            ("m6-mapped-shim", LiveReferenceKind::MappedShim),
            ("m6-runner-session", LiveReferenceKind::Runner),
            ("m6-voice-session", LiveReferenceKind::VoiceSession),
        ],
        &log,
    );

    for (reference_id, _, _, _) in &live_references {
        store.remove_live_reference(reference_id).unwrap_or_else(|error| {
            panic!(
                "remove {reference_id} live reference: {error}; {}",
                log.failure_hint()
            )
        });
    }
    assert_eq!(
        store
            .cleanup_version(&live_old)
            .expect("cleanup live old after references drain"),
        CleanupOutcome::RemovedVersion {
            version: live_old,
            root: live_old_root.clone()
        },
        "{}",
        log.failure_hint()
    );
    assert!(
        !live_old_root.exists(),
        "drained old activation root was not removed; {}",
        log.failure_hint()
    );
    assert!(
        current_root.exists(),
        "current activation root was removed after old cleanup; {}",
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
    for relative in [
        "bin/ah",
        "share/agent-harbor/ah-lib/version",
        "libexec/agentharborfs-fuse-host",
        "lib/agent-harbor/interpose-shim.so",
        "share/agent-harbor/voice/piper-model.onnx",
    ] {
        let path = staged.path().join(relative);
        fs::create_dir_all(path.parent().expect("payload parent")).expect("create payload parent");
        fs::write(&path, format!("{marker}:{relative}\n")).expect("write payload file");
    }
    let root = staged.commit().expect("commit staged payload");
    writeln!(
        log.file,
        "staged version={version} marker={marker} root={}",
        root.display()
    )
    .expect("write stage log");
    root
}

fn assert_live_blockers_exactly<T: std::fmt::Debug>(
    result: Result<T, ActivationStoreError>,
    expected: &[(&str, LiveReferenceKind)],
    log: &TestLog,
) {
    let Err(ActivationStoreError::LiveReferences { root, mut blockers }) = result else {
        panic!(
            "expected live-reference cleanup refusal, got {result:?}; {}",
            log.failure_hint()
        );
    };
    blockers.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));

    let visible_error = format!(
        "{}",
        ActivationStoreError::LiveReferences {
            root,
            blockers: blockers.clone()
        }
    );
    let actual: Vec<(&str, LiveReferenceKind)> = blockers
        .iter()
        .map(|blocker| (blocker.reference_id.as_str(), blocker.kind.clone()))
        .collect();
    assert_eq!(actual, expected, "{}", log.failure_hint());
    for (reference_id, kind) in expected {
        assert!(
            visible_error.contains(reference_id) && visible_error.contains(&format!("{kind:?}")),
            "cleanup error did not visibly report blocker {reference_id}/{kind:?}: {visible_error}; {}",
            log.failure_hint()
        );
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
