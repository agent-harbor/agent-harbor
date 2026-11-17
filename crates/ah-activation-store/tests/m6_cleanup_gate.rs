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

/// Portable names must remain child components even when manifests cross OSes.
#[test]
fn test_activation_ids_reject_portable_path_aliases_on_every_input_boundary() {
    let mut log =
        TestLog::new("test_activation_ids_reject_portable_path_aliases_on_every_input_boundary");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("safe-version").unwrap();
    let root = stage_payload(&store, &version, "safe", &mut log);
    let peer = LiveReference::activation_version(
        "peer",
        LiveReferenceKind::Runner,
        None,
        version.clone(),
        &root,
    );
    store.write_live_reference(&peer).unwrap();
    let peer_bytes = fs::read(store.live_references_dir().join("peer.json")).unwrap();
    let sentinel = temp.path().join("sentinel.json");
    fs::write(&sentinel, b"outside versions, inside owned temp").unwrap();
    let mut hostile = vec![
        "",
        ".",
        "..",
        "../peer",
        "a/b",
        "a\\b",
        "C:foo",
        "C:",
        "C:\\foo",
        "\\\\server\\share",
        "/absolute",
        "name:stream",
        "name.",
        "name ",
        "a?b",
        "a*b",
        "a|b",
        "a<b",
        "a>b",
        "a\"b",
        "nul",
        "NuL.txt",
        "CON",
        "con .txt",
        "PRN",
        "AUX",
        "COM1",
        "COM9.txt",
        "LPT1",
        "LPT9.txt",
        "COM¹",
        "COM².txt",
        "COM³",
        "LPT¹",
        "LPT².txt",
        "LPT³",
        "CONIN$",
        "CONOUT$",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<Vec<_>>();
    hostile.extend((0..=31).map(|value| format!("a{}b", char::from(value))));
    hostile.push(sentinel.to_str().unwrap().to_owned());
    for value in hostile {
        writeln!(log.file, "rejecting {value:?}").unwrap();
        assert!(
            matches!(
                VersionId::new(&value),
                Err(ActivationStoreError::InvalidVersionId(_))
            ),
            "{value:?}; {}",
            log.failure_hint()
        );
        assert!(
            serde_json::from_str::<VersionId>(&serde_json::to_string(&value).unwrap()).is_err(),
            "serde accepted {value:?}; {}",
            log.failure_hint()
        );
        let mut reference = peer.clone();
        reference.reference_id.clone_from(&value);
        assert!(
            matches!(
                store.write_live_reference(&reference),
                Err(ActivationStoreError::InvalidReferenceId(_))
            ),
            "write {value:?}; {}",
            log.failure_hint()
        );
        assert!(
            matches!(
                store.remove_live_reference(&value),
                Err(ActivationStoreError::InvalidReferenceId(_))
            ),
            "remove {value:?}; {}",
            log.failure_hint()
        );
        assert!(
            serde_json::from_value::<LiveReference>(serde_json::to_value(&reference).unwrap())
                .is_err(),
            "manifest {value:?}; {}",
            log.failure_hint()
        );
    }
    for value in [
        "v1",
        "AH-1.2_3+sha",
        "COM0",
        "COM10",
        "LPT10",
        ".hidden",
        "two words",
        "Résumé-版",
    ] {
        writeln!(log.file, "accepting {value:?}").unwrap();
        let id = VersionId::new(value).unwrap();
        assert_eq!(
            serde_json::from_str::<VersionId>(&serde_json::to_string(&id).unwrap()).unwrap(),
            id,
            "{}",
            log.failure_hint()
        );
        let mut reference = peer.clone();
        reference.reference_id = value.into();
        store.write_live_reference(&reference).unwrap();
        assert!(
            store.live_references().unwrap().contains(&reference),
            "{}",
            log.failure_hint()
        );
        store.remove_live_reference(value).unwrap();
    }
    assert_eq!(
        fs::read(store.live_references_dir().join("peer.json")).unwrap(),
        peer_bytes,
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read(&sentinel).unwrap(),
        b"outside versions, inside owned temp",
        "{}",
        log.failure_hint()
    );
    assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
}

#[test]
fn test_activation_manifest_corruption_refuses_cleanup_without_removing_payloads() {
    let mut log = TestLog::new(
        "test_activation_manifest_corruption_refuses_cleanup_without_removing_payloads",
    );
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("payload").unwrap();
    let root = stage_payload(&store, &version, "payload", &mut log);
    let reference = LiveReference::activation_version(
        "peer",
        LiveReferenceKind::Runner,
        None,
        version.clone(),
        &root,
    );
    let path = store.live_references_dir().join("peer.json");
    for (field, value) in [("reference_id", "../escape"), ("version", "C:foo")] {
        let mut json = serde_json::to_value(&reference).unwrap();
        if field == "reference_id" {
            json[field] = value.into();
        } else {
            json["runtime_root"]["source"]["activation_store_version"]["version"] = value.into();
        }
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        writeln!(log.file, "malformed {field}: {json}").unwrap();
        assert!(
            matches!(
                store.live_references(),
                Err(ActivationStoreError::Json { .. })
            ),
            "{}",
            log.failure_hint()
        );
        assert!(
            matches!(
                store.cleanup_version(&version),
                Err(ActivationStoreError::Json { .. })
            ),
            "{}",
            log.failure_hint()
        );
        assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
    }
    fs::remove_file(&path).unwrap();
    store.activate_version(&version).unwrap();
    let mut modern = serde_json::to_value(store.current_runtime().unwrap().unwrap()).unwrap();
    modern["source"]["activation_store_version"]["version"] = "C:foo".into();
    // Both modern and legacy current manifests pass through VersionId validation.
    for json in [
        serde_json::json!({"schema_version":1,"version":"../payload","root":root}),
        modern,
    ] {
        fs::write(
            store.root().join("current.json"),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();
        writeln!(log.file, "malformed current: {json}").unwrap();
        assert!(store.current_runtime().is_err(), "{}", log.failure_hint());
        assert!(
            store.cleanup_version(&version).is_err(),
            "{}",
            log.failure_hint()
        );
        assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
    }
}

/// Redirection fixtures and all sentinels stay within one owned temporary tree.
#[test]
fn test_activation_cleanup_rejects_redirected_managed_directories() {
    let mut log = TestLog::new("test_activation_cleanup_rejects_redirected_managed_directories");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("payload").unwrap();
    let peer = VersionId::new("peer").unwrap();
    let root = stage_payload(&store, &version, "payload", &mut log);
    let peer_root = stage_payload(&store, &peer, "peer", &mut log);
    store.activate_version(&peer).unwrap();
    let outside = temp.path().join("outside-versions");
    fs::create_dir(&outside).unwrap();
    let sentinel = outside.join("sentinel");
    fs::write(&sentinel, b"preserve me").unwrap();
    let moved = store.versions_dir().join("real-payload");
    fs::rename(&root, &moved).unwrap();
    make_directory_redirect(&root, &outside, &mut log);
    assert!(
        matches!(
            store.cleanup_version(&version),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(
        store.activate_version(&version).is_err(),
        "{}",
        log.failure_hint()
    );
    remove_directory_redirect(&root);
    fs::rename(&moved, &root).unwrap();
    let parked = store.root().join("parked-versions");
    fs::rename(store.versions_dir(), &parked).unwrap();
    // An escaped existing child would otherwise be recursively deleted.
    fs::create_dir(outside.join("payload")).unwrap();
    fs::write(outside.join("payload/sentinel"), b"preserve child").unwrap();
    make_directory_redirect(&store.versions_dir(), &outside, &mut log);
    assert!(
        matches!(
            store.cleanup_version(&version),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(
        store.stage_version(VersionId::new("new").unwrap()).is_err(),
        "{}",
        log.failure_hint()
    );
    remove_directory_redirect(&store.versions_dir());
    fs::rename(parked, store.versions_dir()).unwrap();
    let refs = store.live_references_dir();
    let parked_refs = store.root().join("parked-references");
    fs::rename(&refs, &parked_refs).unwrap();
    make_directory_redirect(&refs, &outside, &mut log);
    let reference = LiveReference::activation_version(
        "outside",
        LiveReferenceKind::Runner,
        None,
        version.clone(),
        &root,
    );
    assert!(
        matches!(
            store.write_live_reference(&reference),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(
        matches!(
            store.remove_live_reference("sentinel"),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(
        !outside.join("outside.json").exists(),
        "{}",
        log.failure_hint()
    );
    remove_directory_redirect(&refs);
    fs::rename(parked_refs, &refs).unwrap();
    assert_eq!(
        fs::read(sentinel).unwrap(),
        b"preserve me",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read(outside.join("payload/sentinel")).unwrap(),
        b"preserve child",
        "{}",
        log.failure_hint()
    );
    assert!(
        root.join("bin/ah").is_file() && peer_root.join("bin/ah").is_file(),
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        store.current_version().unwrap(),
        Some(peer),
        "{}",
        log.failure_hint()
    );
    assert!(
        matches!(
            store.cleanup_version(&version).unwrap(),
            CleanupOutcome::RemovedVersion { .. }
        ),
        "{}",
        log.failure_hint()
    );
}

#[test]
fn test_activation_empty_reference_redirect_cannot_hide_live_payload_blocker() {
    let mut log =
        TestLog::new("test_activation_empty_reference_redirect_cannot_hide_live_payload_blocker");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("live-payload").unwrap();
    let root = stage_payload(&store, &version, "live", &mut log);
    let reference = LiveReference::activation_version(
        "live-peer",
        LiveReferenceKind::Runner,
        None,
        version.clone(),
        &root,
    );
    store.write_live_reference(&reference).unwrap();
    let refs = store.live_references_dir();
    let original = fs::read(refs.join("live-peer.json")).unwrap();
    let parked = store.root().join("parked-references");
    fs::rename(&refs, &parked).unwrap();
    let empty = temp.path().join("empty-references");
    fs::create_dir(&empty).unwrap();
    make_directory_redirect(&refs, &empty, &mut log);
    assert!(
        matches!(
            store.live_references(),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(
        matches!(
            store.cleanup_version(&version),
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
    remove_directory_redirect(&refs);
    fs::rename(parked, &refs).unwrap();
    assert_eq!(
        fs::read(refs.join("live-peer.json")).unwrap(),
        original,
        "{}",
        log.failure_hint()
    );
    assert_live_blockers_exactly(
        store.cleanup_version(&version),
        &[("live-peer", LiveReferenceKind::Runner)],
        &log,
    );
}

#[test]
fn test_activation_staging_redirect_preserves_foreign_commit_and_drop_targets() {
    let mut log =
        TestLog::new("test_activation_staging_redirect_preserves_foreign_commit_and_drop_targets");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    for commit in [false, true] {
        let version = VersionId::new(if commit { "commit" } else { "drop" }).unwrap();
        let staged = store.stage_version(version.clone()).unwrap();
        fs::write(staged.path().join("owned"), b"owned staged payload").unwrap();
        let staging = store.root().join(".staging");
        let parked = store.root().join("parked-staging");
        fs::rename(&staging, &parked).unwrap();
        let outside = temp.path().join(if commit {
            "outside-commit"
        } else {
            "outside-drop"
        });
        let redirected_child = outside.join(staged.path().file_name().unwrap());
        fs::create_dir_all(&redirected_child).unwrap();
        let sentinel = redirected_child.join("sentinel");
        fs::write(&sentinel, b"must survive commit and drop").unwrap();
        make_directory_redirect(&staging, &outside, &mut log);
        if commit {
            assert!(
                matches!(
                    staged.commit(),
                    Err(ActivationStoreError::UnsafeManagedPath { .. })
                ),
                "{}",
                log.failure_hint()
            );
        } else {
            drop(staged);
        }
        assert_eq!(
            fs::read(&sentinel).unwrap(),
            b"must survive commit and drop",
            "{}",
            log.failure_hint()
        );
        assert!(
            !store.version_root(&version).exists(),
            "{}",
            log.failure_hint()
        );
        remove_directory_redirect(&staging);
        fs::rename(parked, staging).unwrap();
    }
}

#[cfg(windows)]
#[test]
fn test_activation_cleanup_preserves_current_native_case_alias() {
    let mut log = TestLog::new("test_activation_cleanup_preserves_current_native_case_alias");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("Current-Case").unwrap();
    let root = stage_payload(&store, &version, "current", &mut log);
    store.activate_version(&version).unwrap();
    let alias = VersionId::new("CURRENT-CASE").unwrap();
    assert_eq!(
        store.version_root(&alias).canonicalize().unwrap(),
        root.canonicalize().unwrap(),
        "fixture must exercise a real case alias; {}",
        log.failure_hint()
    );
    assert!(
        matches!(
            store.cleanup_version(&alias),
            Err(ActivationStoreError::CurrentVersion { .. })
        ),
        "{}",
        log.failure_hint()
    );
    assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
}

fn make_directory_redirect(link: &Path, target: &Path, log: &mut TestLog) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    {
        use ah_process_output::ReliableOutput;
        // Directory junctions need no symlink privilege. Only fixed arguments
        // and paths below our fresh TempDir reach the system command.
        let output = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .reliable_output()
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
