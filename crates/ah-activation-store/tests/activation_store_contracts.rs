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
    ActivationStore, ActivationStoreError, AuthorizedSessionObligationPayloadRelease,
    CleanupBlocker, CleanupOutcome, LiveReference, LiveReferenceKind, PinnedPayloadReceipt,
    SessionObligationPayloadPinRequest, VersionId,
};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, DesiredProgress, ObservedExecution,
    SessionObligationState, session_obligation_payload_reference_id,
    session_obligation_release_authority_digest,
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

// --- Live references ---------------------------------------------------------

/// `blockers_for_root` explains why a root cannot be removed: it reports
/// every live reference whose runtime root is the queried root, inside it, or
/// one of its ancestors, with the reference's identity, and nothing else.
#[test]
fn test_activation_blockers_for_root_report_exactly_the_overlapping_references() {
    let mut log =
        TestLog::new("test_activation_blockers_for_root_report_exactly_the_overlapping_references");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let old = VersionId::new("old").expect("version id");
    let new = VersionId::new("new").expect("version id");
    let old_root = stage_payload(&store, &old, "old", &mut log);
    let new_root = stage_payload(&store, &new, "new", &mut log);
    let external = temp.path().join("external-immutable");
    fs::create_dir(&external).expect("create external root");

    let runner =
        LiveReference::activation_runner("old-runner", 11, old.clone(), old_root.join("bin/ah"));
    let mount = LiveReference::activation_mount("old-mount", 12, old.clone(), &old_root);
    let daemon = LiveReference::activation_daemon("new-daemon", 13, new.clone(), &new_root);
    let pinned = LiveReference::immutable_package_root_with_gc_root(
        "external-runner",
        LiveReferenceKind::Runner,
        Some(14),
        "portable",
        &external,
        None,
    );
    for reference in [&runner, &mount, &daemon, &pinned] {
        store.write_live_reference(reference).expect("write reference");
    }

    for (root, expected) in [
        (old_root.clone(), &["old-mount", "old-runner"][..]),
        // A root inside a referenced root and a root holding one both count.
        (old_root.join("bin"), &["old-mount", "old-runner"][..]),
        (
            store.versions_dir(),
            &["new-daemon", "old-mount", "old-runner"][..],
        ),
        (external.clone(), &["external-runner"][..]),
        (temp.path().join("unrelated"), &[][..]),
    ] {
        let mut blockers = store
            .blockers_for_root(&root)
            .unwrap_or_else(|error| panic!("blockers for {}: {error:?}", root.display()));
        blockers.sort_by(|left, right| left.reference_id.cmp(&right.reference_id));
        writeln!(log.file, "blockers for {}: {blockers:?}", root.display()).expect("write log");
        let ids = blockers.iter().map(|blocker| blocker.reference_id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids, expected, "{}: {}", root.display(), log.failure_hint());
    }

    let blocker = store
        .blockers_for_root(&external)
        .expect("external blockers")
        .pop()
        .expect("one external blocker");
    assert_eq!(
        blocker,
        CleanupBlocker {
            reference_id: "external-runner".into(),
            kind: LiveReferenceKind::Runner,
            pid: Some(14),
            root: external.clone(),
            gc_root: None,
        },
        "{}",
        log.failure_hint()
    );
}

/// A store opened through an alias of its directory attributes references
/// the same way as through its real path: a reference to a file that no
/// longer exists (an unlinked mapped executable), recorded through the
/// alias, still blocks cleanup of its version from either path.
#[test]
fn test_activation_unlinked_payload_reference_through_store_alias_blocks_cleanup() {
    let mut log = TestLog::new(
        "test_activation_unlinked_payload_reference_through_store_alias_blocks_cleanup",
    );
    let temp = TempDir::new().expect("tempdir");
    let real = ActivationStore::open(temp.path().join("store")).expect("open store");
    let alias_path = temp.path().join("store-alias");
    std::os::unix::fs::symlink(real.root(), &alias_path).expect("create store alias");
    let aliased = ActivationStore::open(&alias_path).expect("open store through alias");
    let version = VersionId::new("runtime").expect("version id");
    let root = stage_payload(&aliased, &version, "runtime", &mut log);
    assert!(root.starts_with(&alias_path), "{}", log.failure_hint());
    aliased
        .write_live_reference(&LiveReference::activation_mount(
            "mapped",
            21,
            version.clone(),
            root.join("bin/ah"),
        ))
        .expect("write mapped reference");
    fs::remove_file(root.join("bin/ah")).expect("unlink mapped executable");

    for (label, store) in [("alias", &aliased), ("real path", &real)] {
        let cleanup = store.cleanup_version(&version);
        writeln!(log.file, "cleanup through {label}: {cleanup:?}").expect("write log");
        assert!(
            matches!(&cleanup, Err(ActivationStoreError::LiveReferences { blockers, .. }) if blockers.len() == 1 && blockers[0].reference_id == "mapped"),
            "cleanup through {label}: {cleanup:?}; {}",
            log.failure_hint()
        );
        assert!(
            root.join("share/agent-harbor/ah-lib/version").is_file(),
            "{}",
            log.failure_hint()
        );
    }
}

/// A live reference may name a descendant of a version that no longer
/// exists, such as an unlinked mapped executable. A path that cannot be
/// resolved for another reason is not "missing": a reference root that runs
/// through a symlink loop is refused instead of being attributed to the
/// version.
#[test]
fn test_activation_reference_root_through_a_symlink_loop_is_refused() {
    let mut log = TestLog::new("test_activation_reference_root_through_a_symlink_loop_is_refused");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("runtime").expect("version id");
    let root = stage_payload(&store, &version, "runtime", &mut log);
    std::os::unix::fs::symlink("loop", root.join("loop")).expect("create symlink loop");

    let looped =
        LiveReference::activation_mount("looped", 9, version.clone(), root.join("loop/child"));
    let result = store.write_live_reference(&looped);
    writeln!(log.file, "reference through a loop: {result:?}").expect("write log");
    assert!(
        matches!(result, Err(ActivationStoreError::Io { .. })),
        "{result:?}; {}",
        log.failure_hint()
    );
    assert!(
        store.live_references().expect("list").is_empty(),
        "{}",
        log.failure_hint()
    );

    let unlinked = LiveReference::activation_mount(
        "unlinked",
        9,
        version.clone(),
        root.join("bin/unlinked-executable"),
    );
    store
        .write_live_reference(&unlinked)
        .unwrap_or_else(|error| panic!("missing descendant: {error:?}; {}", log.failure_hint()));
}

/// Removing a live reference is idempotent: a reference that was never
/// written, or was already removed, is not an error. A manifest that exists
/// but cannot be read is not "absent": removal fails and leaves it in place.
#[test]
fn test_activation_reference_removal_is_idempotent_but_fails_closed_on_unreadable_manifest() {
    let mut log = TestLog::new(
        "test_activation_reference_removal_is_idempotent_but_fails_closed_on_unreadable_manifest",
    );
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let version = VersionId::new("runtime").expect("version id");
    let root = stage_payload(&store, &version, "runtime", &mut log);

    store
        .remove_live_reference("never-written")
        .unwrap_or_else(|error| panic!("missing reference: {error:?}; {}", log.failure_hint()));
    let runner = LiveReference::activation_runner("runner", 4242, version.clone(), &root);
    store.write_live_reference(&runner).expect("write runner");
    store.remove_live_reference("runner").expect("first removal");
    store
        .remove_live_reference("runner")
        .unwrap_or_else(|error| panic!("repeated removal: {error:?}; {}", log.failure_hint()));
    assert!(
        store.live_references().expect("list").is_empty(),
        "{}",
        log.failure_hint()
    );

    // A socket opens with ENXIO: the entry is present but unreadable.
    let unreadable = store.live_references_dir().join("unreadable.json");
    place_unix_socket(&unreadable, temp.path());
    let result = store.remove_live_reference("unreadable");
    writeln!(log.file, "unreadable removal: {result:?}").expect("write log");
    assert!(
        matches!(result, Err(ActivationStoreError::Io { .. })),
        "{result:?}; {}",
        log.failure_hint()
    );
    assert!(
        fs::symlink_metadata(&unreadable).is_ok(),
        "unreadable manifest was removed; {}",
        log.failure_hint()
    );
}

// --- Session-obligation pins and terminal release ----------------------------

/// Every existing binding is checked before the first write. A request
/// whose second payload is already pinned for another obligation of the same
/// session publishes nothing, not even the pin of its first payload.
#[test]
fn test_activation_pin_preflight_conflict_publishes_nothing() {
    let mut log = TestLog::new("test_activation_pin_preflight_conflict_publishes_nothing");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    for name in ["agent", "runtime"] {
        stage_payload(
            &store,
            &VersionId::new(name).expect("version id"),
            name,
            &mut log,
        );
    }
    let agent = version_payload(&store, "agent");
    let runtime = version_payload(&store, "runtime");
    pin(
        &store,
        "first-obligation",
        "session",
        std::slice::from_ref(&runtime),
        "first-capability",
    )
    .expect("first pin");
    let before = snapshot_live_references(&store);

    let result = pin(
        &store,
        "second-obligation",
        "session",
        &[agent, runtime],
        "second-capability",
    );
    writeln!(
        log.file,
        "conflicting pin: {:?}",
        result.as_ref().map(|_| ())
    )
    .expect("write log");
    let conflict_id = reference_id("session", "runtime");
    assert!(
        matches!(&result, Err(ActivationStoreError::ObligationReferenceConflict { reference_id }) if reference_id == &conflict_id),
        "{:?}; {}",
        result.as_ref().map(|_| ()),
        log.failure_hint()
    );
    assert_eq!(
        snapshot_live_references(&store),
        before,
        "{}",
        log.failure_hint()
    );
    assert!(
        !pin_path(&store, "session", "agent").exists(),
        "first payload was published before the conflict was detected; {}",
        log.failure_hint()
    );
}

/// An existing pin manifest that cannot be read stops the request in
/// preflight; nothing is published for the request's other payloads.
#[test]
fn test_activation_pin_preflight_unreadable_pin_publishes_nothing() {
    let mut log = TestLog::new("test_activation_pin_preflight_unreadable_pin_publishes_nothing");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    for name in ["agent", "runtime"] {
        stage_payload(
            &store,
            &VersionId::new(name).expect("version id"),
            name,
            &mut log,
        );
    }
    place_unix_socket(&pin_path(&store, "session", "runtime"), temp.path());

    let result = pin(
        &store,
        "obligation",
        "session",
        &[
            version_payload(&store, "agent"),
            version_payload(&store, "runtime"),
        ],
        "capability",
    );
    writeln!(
        log.file,
        "pin over unreadable manifest: {:?}",
        result.as_ref().map(|_| ())
    )
    .expect("write log");
    assert!(
        matches!(result, Err(ActivationStoreError::Io { .. })),
        "{:?}; {}",
        result.as_ref().map(|_| ()),
        log.failure_hint()
    );
    assert!(
        !pin_path(&store, "session", "agent").exists(),
        "first payload was published before the unreadable pin was found; {}",
        log.failure_hint()
    );
}

/// A terminal fence that exists but cannot be read is not an absent fence:
/// the capability it fences can neither pin nor release, and nothing is
/// published.
#[test]
fn test_activation_unreadable_terminal_fence_fails_closed() {
    let mut log = TestLog::new("test_activation_unreadable_terminal_fence_fails_closed");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    stage_payload(
        &store,
        &VersionId::new("runtime").expect("version id"),
        "runtime",
        &mut log,
    );
    let values = vec![version_payload(&store, "runtime")];
    let digest = session_obligation_release_authority_digest("capability").expect("digest");
    let fence = store.root().join("terminal-releases").join(format!(
        "{}.json",
        digest.strip_prefix("sha256:").expect("sha256 digest")
    ));
    place_unix_socket(&fence, temp.path());

    let pinned = pin(&store, "obligation", "session", &values, "capability");
    writeln!(
        log.file,
        "pin behind unreadable fence: {:?}",
        pinned.as_ref().map(|_| ())
    )
    .expect("write log");
    assert!(
        matches!(pinned, Err(ActivationStoreError::Io { .. })),
        "{:?}; {}",
        pinned.as_ref().map(|_| ()),
        log.failure_hint()
    );
    assert!(
        snapshot_live_references(&store).is_empty(),
        "{}",
        log.failure_hint()
    );

    let released = release(&store, "obligation", "session", &values, "capability");
    writeln!(log.file, "release behind unreadable fence: {released:?}").expect("write log");
    assert!(
        matches!(released, Err(ActivationStoreError::Io { .. })),
        "{released:?}; {}",
        log.failure_hint()
    );
}

/// A terminal release request without its obligation, session, capsule
/// revision or payload set carries no ledger authority. It is refused as
/// unauthorized and changes neither the pin nor the terminal fences.
#[test]
fn test_activation_incomplete_release_request_is_unauthorized() {
    let mut log = TestLog::new("test_activation_incomplete_release_request_is_unauthorized");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    stage_payload(
        &store,
        &VersionId::new("runtime").expect("version id"),
        "runtime",
        &mut log,
    );
    let values = vec![version_payload(&store, "runtime")];
    pin(&store, "obligation", "session", &values, "capability").expect("pin");
    let before = snapshot_live_references(&store);

    for (label, obligation_id, session_id, capsule, payloads) in [
        ("obligation", "", "session", "capsule", &values[..]),
        ("session", "obligation", " ", "capsule", &values[..]),
        ("capsule", "obligation", "session", "", &values[..]),
        ("payloads", "obligation", "session", "capsule", &[][..]),
    ] {
        let result = store.release_authorized_session_obligation_payloads(
            AuthorizedSessionObligationPayloadRelease::new(
                obligation_id,
                session_id,
                capsule,
                payloads,
                "capability",
            ),
        );
        writeln!(log.file, "release without {label}: {result:?}").expect("write log");
        assert!(
            matches!(
                result,
                Err(ActivationStoreError::UnauthorizedObligationPayloadRelease)
            ),
            "release without {label}: {result:?}; {}",
            log.failure_hint()
        );
        assert_eq!(
            snapshot_live_references(&store),
            before,
            "{}",
            log.failure_hint()
        );
        assert_eq!(terminal_fence_count(&store), 0, "{}", log.failure_hint());
    }
    assert_eq!(
        release(&store, "obligation", "session", &values, "capability").expect("complete release"),
        1,
        "{}",
        log.failure_hint()
    );
}

fn obligation_state(session_id: &str) -> SessionObligationState {
    SessionObligationState::new(
        session_id,
        0,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )
    .expect("obligation state")
}

/// The payload identity of the committed store version `version`.
fn version_payload(store: &ActivationStore, version: &str) -> ActivationPayloadIdentity {
    ActivationPayloadIdentity {
        component: version.into(),
        version: version.into(),
        root: store
            .version_root(&VersionId::new(version).expect("version id"))
            .to_str()
            .expect("utf-8 version root")
            .into(),
        source: ActivationPayloadSource::ActivationStoreVersion,
    }
}

fn pin(
    store: &ActivationStore,
    obligation_id: &str,
    session_id: &str,
    payloads: &[ActivationPayloadIdentity],
    capability: &str,
) -> Result<PinnedPayloadReceipt, ActivationStoreError> {
    store.pin_session_obligation_payloads(SessionObligationPayloadPinRequest::new(
        obligation_id,
        "capsule",
        &obligation_state(session_id),
        payloads,
        capability,
    ))
}

fn release(
    store: &ActivationStore,
    obligation_id: &str,
    session_id: &str,
    payloads: &[ActivationPayloadIdentity],
    capability: &str,
) -> Result<usize, ActivationStoreError> {
    store.release_authorized_session_obligation_payloads(
        AuthorizedSessionObligationPayloadRelease::new(
            obligation_id,
            session_id,
            "capsule",
            payloads,
            capability,
        ),
    )
}

fn reference_id(session_id: &str, component: &str) -> String {
    session_obligation_payload_reference_id(session_id, component).expect("reference id")
}

fn pin_path(store: &ActivationStore, session_id: &str, component: &str) -> PathBuf {
    store
        .live_references_dir()
        .join(format!("{}.json", reference_id(session_id, component)))
}

fn terminal_fence_count(store: &ActivationStore) -> usize {
    fs::read_dir(store.root().join("terminal-releases"))
        .expect("read terminal fences")
        .count()
}

/// Every live-reference manifest, by file name, with its exact bytes.
fn snapshot_live_references(store: &ActivationStore) -> Vec<(String, Vec<u8>)> {
    let mut entries = fs::read_dir(store.live_references_dir())
        .expect("read live references")
        .map(|entry| {
            let entry = entry.expect("live reference entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes = fs::read(entry.path()).unwrap_or_default();
            (name, bytes)
        })
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

// --- Managed paths and the mutation gate -------------------------------------

/// A managed entry that is a symlink is a redirection even when it points at
/// a sibling in the same managed directory: activating or cleaning a version
/// through such an alias is refused, and neither the alias nor its target is
/// touched.
#[test]
fn test_activation_version_alias_to_a_sibling_version_is_refused() {
    let mut log = TestLog::new("test_activation_version_alias_to_a_sibling_version_is_refused");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let real = VersionId::new("real").expect("version id");
    let real_root = stage_payload(&store, &real, "real", &mut log);
    let alias = VersionId::new("alias").expect("version id");
    let alias_root = store.version_root(&alias);
    std::os::unix::fs::symlink("real", &alias_root).expect("create sibling alias");

    let activation = store.activate_version(&alias);
    writeln!(log.file, "activate alias: {activation:?}").expect("write log");
    assert!(
        matches!(
            activation,
            Err(ActivationStoreError::UnsafeManagedPath { .. })
        ),
        "{activation:?}; {}",
        log.failure_hint()
    );
    assert_eq!(
        store.current_runtime().expect("current"),
        None,
        "{}",
        log.failure_hint()
    );

    let cleanup = store.cleanup_version(&alias);
    writeln!(log.file, "cleanup alias: {cleanup:?}").expect("write log");
    assert!(
        matches!(cleanup, Err(ActivationStoreError::UnsafeManagedPath { .. })),
        "{cleanup:?}; {}",
        log.failure_hint()
    );
    assert!(
        fs::symlink_metadata(&alias_root)
            .expect("alias survives")
            .file_type()
            .is_symlink(),
        "{}",
        log.failure_hint()
    );
    assert!(real_root.join("bin/ah").is_file(), "{}", log.failure_hint());
}

/// A managed directory replaced by something that is not a directory is not
/// the store's own: every operation that uses it refuses it as an unsafe
/// managed path instead of failing somewhere inside it, and the foreign file
/// is left as it was.
#[test]
fn test_activation_managed_directory_replaced_by_a_file_is_refused() {
    let mut log = TestLog::new("test_activation_managed_directory_replaced_by_a_file_is_refused");
    for directory in [
        "",
        "versions",
        ".staging",
        "live-references",
        "terminal-releases",
    ] {
        let temp = TempDir::new().expect("tempdir");
        let store = ActivationStore::open(temp.path().join("store")).expect("open store");
        let version = VersionId::new("runtime").expect("version id");
        stage_payload(&store, &version, "runtime", &mut log);
        // The store root is refused under its canonical name, which the
        // store fixed when it was opened; managed children under their own.
        let (managed, reported) = if directory.is_empty() {
            let root = store.root().to_path_buf();
            let canonical = root.canonicalize().expect("canonical store root");
            (root, canonical)
        } else {
            let managed = store.root().join(directory);
            (managed.clone(), managed)
        };
        fs::rename(&managed, temp.path().join("parked")).expect("park managed directory");
        fs::write(&managed, b"foreign file").expect("write foreign file");

        let result = match directory {
            "" => store.live_references().map(|_| ()),
            "versions" => store.cleanup_version(&version).map(|_| ()),
            ".staging" => {
                store.stage_version(VersionId::new("next").expect("version id")).map(|_| ())
            }
            "live-references" => store.live_references().map(|_| ()),
            "terminal-releases" => release(
                &store,
                "obligation",
                "session",
                &[version_payload(&store, "runtime")],
                "capability",
            )
            .map(|_| ()),
            other => unreachable!("unexpected managed directory {other}"),
        };
        writeln!(log.file, "{directory:?} replaced by a file: {result:?}").expect("write log");
        assert!(
            matches!(&result, Err(ActivationStoreError::UnsafeManagedPath { path }) if path == &reported),
            "{directory:?}: {result:?}; {}",
            log.failure_hint()
        );
        assert_eq!(
            fs::read(&managed).expect("foreign file"),
            b"foreign file",
            "{}",
            log.failure_hint()
        );
    }
}

/// A managed path that cannot be inspected is not an absent one. Cleaning
/// up a version whose name no filesystem can hold reports the inspection
/// error instead of claiming, as it does for an absent version, that the
/// version was removed.
#[test]
fn test_activation_cleanup_of_an_uninspectable_version_path_fails_closed() {
    let mut log =
        TestLog::new("test_activation_cleanup_of_an_uninspectable_version_path_fails_closed");
    let temp = TempDir::new().expect("tempdir");
    let store = ActivationStore::open(temp.path().join("store")).expect("open store");
    let absent = VersionId::new("absent").expect("version id");
    let cleanup = store.cleanup_version(&absent);
    writeln!(log.file, "cleanup of an absent version: {cleanup:?}").expect("write log");
    assert!(
        matches!(&cleanup, Ok(CleanupOutcome::RemovedVersion { version, .. }) if version == &absent),
        "{cleanup:?}; {}",
        log.failure_hint()
    );

    // Longer than any file name limit (NAME_MAX) and than PATH_MAX itself,
    // so inspecting the path fails with ENAMETOOLONG, not ENOENT.
    let overlong = VersionId::new("v".repeat(4096)).expect("portable version id");
    let cleanup = store.cleanup_version(&overlong);
    writeln!(
        log.file,
        "cleanup of an over-long version name: {cleanup:?}"
    )
    .expect("write log");
    assert!(
        matches!(cleanup, Err(ActivationStoreError::Io { .. })),
        "cleanup of an uninspectable version path did not fail closed; {}",
        log.failure_hint()
    );
}

/// The mutation gate `.activation-mutation.lock` must be the store's own
/// regular file. A gate replaced by a symlink is refused before it is opened,
/// so even a dangling link cannot make the store create a file elsewhere; a
/// gate replaced by a directory is refused the same way.
#[test]
fn test_activation_mutation_gate_must_be_a_regular_file_in_the_store() {
    let mut log = TestLog::new("test_activation_mutation_gate_must_be_a_regular_file_in_the_store");
    for case in ["dangling symlink", "directory"] {
        let temp = TempDir::new().expect("tempdir");
        let store = ActivationStore::open(temp.path().join("store")).expect("open store");
        let gate = store.root().join(".activation-mutation.lock");
        let reported = store
            .root()
            .canonicalize()
            .expect("canonical store root")
            .join(".activation-mutation.lock");
        let outside = temp.path().join("created-through-the-gate");
        fs::remove_file(&gate).expect("remove gate");
        match case {
            "dangling symlink" => {
                std::os::unix::fs::symlink(&outside, &gate).expect("dangling gate link");
            }
            _ => fs::create_dir(&gate).expect("gate directory"),
        }

        let result = store.live_references();
        writeln!(log.file, "gate replaced by a {case}: {result:?}").expect("write log");
        assert!(
            matches!(&result, Err(ActivationStoreError::UnsafeManagedPath { path }) if path == &reported),
            "{case}: {result:?}; {}",
            log.failure_hint()
        );
        assert!(
            fs::symlink_metadata(&outside).is_err(),
            "{case}: the store created {}; {}",
            outside.display(),
            log.failure_hint()
        );
    }
}

// --- Shared fixtures ---------------------------------------------------------

/// Leaves a Unix socket at `path`. Opening a socket fails with ENXIO, so it
/// stands for a manifest that exists but cannot be read, even for root. The
/// socket is bound at a short path below `scratch` (socket paths are limited
/// to about 100 bytes) and renamed into place.
fn place_unix_socket(path: &Path, scratch: &Path) {
    let short = scratch.join("s");
    let listener = std::os::unix::net::UnixListener::bind(&short).expect("bind socket");
    drop(listener);
    fs::rename(&short, path).expect("move socket into place");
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
