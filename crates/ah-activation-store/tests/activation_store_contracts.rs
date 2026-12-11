// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Behaviour contracts of the activation store that the milestone suites
//! (`m2`..`m6`) leave implicit.
//!
//! The cases were found by a mutation pass over `src/` (cargo-mutants): each
//! one fails against a plausible defect in the store and passes against the
//! real implementation. They drive the public API only and observe what a
//! caller or a package hook can observe: return values, error variants and
//! the files the store owns on disk.

// The fixtures are Unix filesystem objects and the cases were verified on
// Linux only. Windows differs in path canonical forms, symlink privileges
// and file sharing, so gate the whole test target on unix to keep the
// Windows workspace build green.
#![cfg(unix)]

use ah_activation_store::{
    ActivationStore, ActivationStoreError, CleanupOutcome, LiveReference, VersionId,
};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

// --- Versions, staging and the current pointer -------------------------------

/// Staging a version that already exists names that version, both in the
/// typed error and in its rendered message, so an operator can tell which
/// payload collided.
#[test]
fn test_activation_version_identity_renders_in_text_and_errors() {
    let mut log = TestLog::new("test_activation_version_identity_renders_in_text_and_errors");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("ah-1.2.3+linux").expect("version id");
    assert_eq!(
        version.to_string(),
        "ah-1.2.3+linux",
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        format!("{version}"),
        version.as_str(),
        "{}",
        log.failure_hint()
    );

    stage_payload(&store, &version, "first", &mut log);
    let error = store
        .stage_version(version.clone())
        .expect_err("staging an existing version must fail");
    writeln!(log.file, "second stage: {error}").expect("write log");
    assert!(
        matches!(&error, ActivationStoreError::VersionAlreadyExists { version: existing } if existing == &version),
        "{error:?}; {}",
        log.failure_hint()
    );
    assert_eq!(
        error.to_string(),
        "activation version `ah-1.2.3+linux` already exists",
        "{}",
        log.failure_hint()
    );
}

/// A staged version that is dropped without being committed is abandoned:
/// its partial payload is removed from `.staging/`, no version is published,
/// and the same version can be staged again.
#[test]
fn test_activation_dropped_uncommitted_stage_leaves_nothing_behind() {
    let mut log = TestLog::new("test_activation_dropped_uncommitted_stage_leaves_nothing_behind");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("partial").expect("version id");
    let staged = store.stage_version(version.clone()).expect("stage");
    let staging = staged.path().to_path_buf();
    fs::create_dir_all(staging.join("bin")).expect("create partial payload");
    fs::write(staging.join("bin/ah"), b"half written").expect("write partial payload");
    drop(staged);

    writeln!(log.file, "dropped stage at {}", staging.display()).expect("write log");
    assert!(
        !staging.exists(),
        "staging directory survived; {}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_dir(store.root().join(".staging")).expect("read staging").count(),
        0,
        "{}",
        log.failure_hint()
    );
    assert!(
        !store.version_root(&version).exists(),
        "{}",
        log.failure_hint()
    );
    let root = stage_payload(&store, &version, "complete", &mut log);
    assert_eq!(
        fs::read_to_string(root.join("bin/ah")).expect("committed payload"),
        "complete:bin/ah\n",
        "{}",
        log.failure_hint()
    );
}

/// Activation pointers and live-reference manifests record the wall-clock
/// second at which they were created.
#[test]
fn test_activation_manifests_record_their_creation_time() {
    let mut log = TestLog::new("test_activation_manifests_record_their_creation_time");
    let temp = TempDir::new().expect("tempdir");
    let before = unix_seconds_now();
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("runtime").expect("version id");
    let root = stage_payload(&store, &version, "runtime", &mut log);
    store.activate_version(&version).expect("activate");
    store
        .write_live_reference(&LiveReference::activation_runner(
            "runner", 1, version, &root,
        ))
        .expect("write runner");
    let external = temp.path().join("external");
    fs::create_dir(&external).expect("create external root");
    let immutable = store
        .activate_immutable_package_root("portable", &external, BTreeMap::new())
        .expect("activate immutable root");
    let after = unix_seconds_now();

    let created = store.live_references().expect("list")[0].created_at_unix_seconds;
    let activated = store
        .current_runtime()
        .expect("current")
        .expect("active runtime")
        .activated_at_unix_seconds;
    writeln!(
        log.file,
        "window {before}..={after}; reference {created}; activation {activated}; returned {}",
        immutable.activated_at_unix_seconds
    )
    .expect("write log");
    for (label, stamp) in [
        ("reference", created),
        ("current pointer", activated),
        ("returned activation", immutable.activated_at_unix_seconds),
    ] {
        assert!(
            (before..=after).contains(&stamp),
            "{label} stamp {stamp} outside {before}..={after}; {}",
            log.failure_hint()
        );
    }
}

/// A `current.json` that exists but cannot be read is not "no current
/// pointer". Reads fail closed and cleanup removes nothing, rather than
/// falling back to the legacy `current` symlink, which may be stale.
#[test]
fn test_activation_unreadable_current_manifest_fails_closed() {
    let mut log = TestLog::new("test_activation_unreadable_current_manifest_fails_closed");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let live = VersionId::new("live").expect("version id");
    let old = VersionId::new("old").expect("version id");
    stage_payload(&store, &live, "live", &mut log);
    let old_root = stage_payload(&store, &old, "old", &mut log);
    store.activate_version(&live).expect("activate live");

    let current_json = store.root().join("current.json");
    fs::remove_file(&current_json).expect("remove current.json");
    fs::create_dir(&current_json).expect("replace current.json with a directory");
    assert!(
        fs::symlink_metadata(store.root().join("current"))
            .expect("legacy pointer")
            .file_type()
            .is_symlink(),
        "{}",
        log.failure_hint()
    );

    let current = store.current_runtime();
    writeln!(log.file, "current with unreadable manifest: {current:?}").expect("write log");
    assert!(
        matches!(current, Err(ActivationStoreError::Io { .. })),
        "{current:?}; {}",
        log.failure_hint()
    );
    let cleanup = store.cleanup_version(&old);
    writeln!(log.file, "cleanup with unreadable manifest: {cleanup:?}").expect("write log");
    assert!(
        matches!(cleanup, Err(ActivationStoreError::Io { .. })),
        "{cleanup:?}; {}",
        log.failure_hint()
    );
    assert!(old_root.join("bin/ah").is_file(), "{}", log.failure_hint());

    // A readable manifest restores normal service.
    fs::remove_dir(&current_json).expect("remove directory");
    store.activate_version(&live).expect("re-activate live");
    assert_eq!(
        store.cleanup_version(&old).expect("cleanup old"),
        CleanupOutcome::RemovedVersion {
            version: old.clone(),
            root: old_root.clone(),
        },
        "{}",
        log.failure_hint()
    );
    assert!(!old_root.exists(), "{}", log.failure_hint());
}

/// Without `current.json`, the legacy `current` pointer is consulted. One
/// that is not a symlink cannot be resolved, which is an error, not "nothing
/// is active": cleanup removes nothing.
#[test]
fn test_activation_non_symlink_legacy_current_pointer_fails_closed() {
    let mut log = TestLog::new("test_activation_non_symlink_legacy_current_pointer_fails_closed");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("only").expect("version id");
    let root = stage_payload(&store, &version, "only", &mut log);
    fs::write(store.root().join("current"), b"only\n").expect("write regular current file");

    let current = store.current_runtime();
    writeln!(log.file, "current with regular-file pointer: {current:?}").expect("write log");
    assert!(
        matches!(current, Err(ActivationStoreError::Io { .. })),
        "{current:?}; {}",
        log.failure_hint()
    );
    let cleanup = store.cleanup_version(&version);
    writeln!(log.file, "cleanup with regular-file pointer: {cleanup:?}").expect("write log");
    assert!(
        matches!(cleanup, Err(ActivationStoreError::Io { .. })),
        "{cleanup:?}; {}",
        log.failure_hint()
    );
    assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
}

/// An immutable package root that is current protects the managed version
/// it lives in, although its source names no activation-store version.
#[test]
fn test_activation_current_immutable_root_inside_a_version_blocks_its_cleanup() {
    let mut log =
        TestLog::new("test_activation_current_immutable_root_inside_a_version_blocks_its_cleanup");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("bundled").expect("version id");
    let root = stage_payload(&store, &version, "bundled", &mut log);
    store
        .activate_immutable_package_root("homebrew", root.join("share"), BTreeMap::new())
        .expect("activate immutable root inside the version");

    let cleanup = store.cleanup_version(&version);
    writeln!(
        log.file,
        "cleanup of version holding current root: {cleanup:?}"
    )
    .expect("write log");
    assert!(
        matches!(&cleanup, Err(ActivationStoreError::CurrentVersion { version: refused }) if refused == &version),
        "{cleanup:?}; {}",
        log.failure_hint()
    );
    assert!(root.join("bin/ah").is_file(), "{}", log.failure_hint());
}

fn unix_seconds_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_secs()
}

// --- Shared fixtures ---------------------------------------------------------

fn stage_payload(
    store: &ActivationStore,
    version: &VersionId,
    marker: &str,
    log: &mut TestLog,
) -> PathBuf {
    let staged = store
        .stage_version(version.clone())
        .unwrap_or_else(|error| panic!("stage {version}: {error}; {}", log.failure_hint()));
    for relative in ["bin/ah", "share/agent-harbor/ah-lib/version"] {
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

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root")
        .to_path_buf()
}

/// One log file per test run, under `target/test-logs/ah-activation-store`.
/// Assertions print only its path, so a failure points at the full record
/// without flooding the console.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-activation-store");
        fs::create_dir_all(&log_dir).expect("create log dir");
        // Unique per run, not only per process: the nonce restarts in every
        // process and PIDs are recycled, so the wall-clock stamp separates
        // runs and the nonce separates logs inside one process.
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
