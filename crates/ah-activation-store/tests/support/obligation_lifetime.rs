// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1-only obligation coverage; the generic filesystem gate module remains
//! HEAD-compatible and shares its real-process harness without weaker tests.

use super::*;
use ah_activation_store::{
    AuthorizedSessionObligationPayloadRelease, SessionObligationPayloadPinRequest,
};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, DesiredProgress, ObservedExecution,
    SessionObligationState,
};

fn state(id: &str) -> SessionObligationState {
    SessionObligationState::new(
        id,
        0,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )
    .unwrap()
}

fn payload(store: &ActivationStore, version: &str) -> ActivationPayloadIdentity {
    ActivationPayloadIdentity {
        component: version.into(),
        version: version.into(),
        root: store.version_root(&VersionId::new(version).unwrap()).to_str().unwrap().into(),
        source: ActivationPayloadSource::ActivationStoreVersion,
    }
}

fn pin(
    store: &ActivationStore,
    id: &str,
    values: &[ActivationPayloadIdentity],
    capability: &str,
) -> Result<(), ActivationStoreError> {
    store
        .pin_session_obligation_payloads(SessionObligationPayloadPinRequest::new(
            "obligation",
            "capsule",
            &state(id),
            values,
            capability,
        ))
        .map(|_| ())
}

fn release(
    store: &ActivationStore,
    id: &str,
    values: &[ActivationPayloadIdentity],
    capability: &str,
) -> Result<usize, ActivationStoreError> {
    store.release_authorized_session_obligation_payloads(
        AuthorizedSessionObligationPayloadRelease::new(
            "obligation",
            id,
            "capsule",
            values,
            capability,
        ),
    )
}

#[test]
fn test_activation_typed_receipt_binding_and_generic_api_boundary() {
    let mut log = TestLog::new("test_activation_typed_receipt_binding_and_generic_api_boundary");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("version").unwrap();
    let root = stage_payload(&store, &version, "owned", &mut log);
    let values = vec![payload(&store, "version")];
    let obligation = state("session");
    let receipt = store
        .pin_session_obligation_payloads(SessionObligationPayloadPinRequest::new(
            "obligation",
            "capsule",
            &obligation,
            &values,
            "private-capability",
        ))
        .unwrap();
    assert!(receipt.validates_persisted_binding(
        "obligation",
        &obligation,
        "capsule",
        &values,
        "private-capability",
    ));
    let other_session = state("other-session");
    let other_epoch = SessionObligationState::new(
        "session",
        1,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )
    .unwrap();
    for (label, id, session, capsule, capability) in [
        (
            "obligation",
            "other-obligation",
            &obligation,
            "capsule",
            "private-capability",
        ),
        (
            "session",
            "obligation",
            &other_session,
            "capsule",
            "private-capability",
        ),
        (
            "epoch",
            "obligation",
            &other_epoch,
            "capsule",
            "private-capability",
        ),
        (
            "capsule",
            "obligation",
            &obligation,
            "other-capsule",
            "private-capability",
        ),
        (
            "capability",
            "obligation",
            &obligation,
            "capsule",
            "other-capability",
        ),
        ("empty capability", "obligation", &obligation, "capsule", ""),
    ] {
        let accepted =
            receipt.validates_persisted_binding(id, session, capsule, &values, capability);
        writeln!(log.file, "altered {label} accepted={accepted}").unwrap();
        assert!(!accepted, "altered {label}; {}", log.failure_hint());
    }
    let mut changed_component = values.clone();
    changed_component[0].component = "other-component".into();
    let mut changed_version = values.clone();
    changed_version[0].version = "other-version".into();
    let mut changed_root = values.clone();
    changed_root[0].root = temp.path().to_str().unwrap().into();
    let mut changed_source = values.clone();
    changed_source[0].source = ActivationPayloadSource::ImmutablePackageRoot {
        channel: "other-source".into(),
        gc_root: None,
    };
    for (label, altered) in [
        ("missing payload", Vec::new()),
        ("component", changed_component),
        ("version", changed_version),
        ("root", changed_root),
        ("source", changed_source),
        (
            "duplicate payload",
            vec![values[0].clone(), values[0].clone()],
        ),
    ] {
        let accepted = receipt.validates_persisted_binding(
            "obligation",
            &obligation,
            "capsule",
            &altered,
            "private-capability",
        );
        writeln!(log.file, "altered {label} accepted={accepted}").unwrap();
        assert!(!accepted, "altered {label}; {}", log.failure_hint());
    }

    pin(&store, "peer", &values, "peer-capability").unwrap();
    let before = store.live_references().unwrap();
    assert_eq!(receipt.references().len(), 1);
    let owned = receipt.references()[0].clone();
    let snapshots = before
        .iter()
        .map(|reference| {
            let path = store.live_references_dir().join(format!("{}.json", reference.reference_id));
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect::<Vec<_>>();
    let verify_unchanged = || {
        assert_eq!(store.live_references().unwrap(), before);
        for (path, bytes) in &snapshots {
            assert_eq!(
                fs::read(path).unwrap(),
                *bytes,
                "changed {}",
                path.display()
            );
        }
    };
    let mut forged = owned.clone();
    forged.reference_id = "forged-obligation".into();
    let mut relabelled = owned.clone();
    relabelled.kind = LiveReferenceKind::Runner;
    relabelled.metadata.clear();
    for (label, reference) in [
        ("new obligation", &forged),
        ("existing obligation overwrite", &owned),
        ("relabelled existing obligation", &relabelled),
    ] {
        let result = store.write_live_reference(reference);
        writeln!(log.file, "generic {label}: {result:?}").unwrap();
        assert!(matches!(
            result,
            Err(ActivationStoreError::CheckedObligationReferenceRequired)
        ));
        verify_unchanged();
    }
    assert!(!store.live_references_dir().join("forged-obligation.json").exists());
    let removed = store.remove_live_reference(&owned.reference_id);
    writeln!(log.file, "generic remove: {removed:?}").unwrap();
    assert!(matches!(
        removed,
        Err(ActivationStoreError::CheckedObligationReferenceRequired)
    ));
    verify_unchanged();

    let generic = LiveReference::activation_version(
        "unrelated-generic",
        LiveReferenceKind::Runner,
        None,
        version,
        &root,
    );
    store.write_live_reference(&generic).unwrap();
    assert!(store.live_references().unwrap().contains(&generic));
    store.remove_live_reference(&generic.reference_id).unwrap();
    verify_unchanged();
    assert_eq!(
        release(&store, "session", &values, "private-capability").unwrap(),
        1
    );
    let peers = store.live_references().unwrap();
    assert_eq!(
        peers,
        before
            .into_iter()
            .filter(|reference| { reference.metadata["session_id"] == "peer" })
            .collect::<Vec<_>>()
    );
    let peer_path = store.live_references_dir().join(format!("{}.json", peers[0].reference_id));
    let peer_bytes = &snapshots.iter().find(|(path, _)| path == &peer_path).unwrap().1;
    assert_eq!(fs::read(peer_path).unwrap(), *peer_bytes);
    assert_eq!(
        release(&store, "peer", &values, "peer-capability").unwrap(),
        1
    );
    assert!(store.live_references().unwrap().is_empty());
    assert!(root.exists());
    writeln!(log.file, "exact receipt accepted; each altered binding denied; generic bypasses refused without changing pins/peer bytes; ordinary generic lifecycle and authorized terminal release succeeded").unwrap();
}

#[test]
fn test_activation_terminal_fence_binds_capability_and_complete_payload_set() {
    let mut log =
        TestLog::new("test_activation_terminal_fence_binds_capability_and_complete_payload_set");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    for name in ["agent", "runtime"] {
        stage_payload(&store, &VersionId::new(name).unwrap(), name, &mut log);
    }
    let values = vec![payload(&store, "agent"), payload(&store, "runtime")];
    // An unrelated capability can only fence its own digest, including before
    // the real request publishes any reference.
    assert_eq!(
        release(&store, "session", &values, "wrong-capability").unwrap(),
        0
    );
    pin(&store, "session", &values, "private-capability").unwrap();
    pin(&store, "peer", &values, "peer-capability").unwrap();
    let before = store.live_references().unwrap();
    let markers_before = fs::read_dir(store.root().join("terminal-releases")).unwrap().count();
    let peer_reference = before
        .iter()
        .find(|reference| reference.metadata["session_id"] == "peer")
        .unwrap();
    let peer_path = store
        .live_references_dir()
        .join(format!("{}.json", peer_reference.reference_id));
    let peer_bytes = fs::read(&peer_path).unwrap();
    let mut corrupt_peer = peer_reference.clone();
    corrupt_peer.runtime_root.root = PathBuf::from("relative-peer-root");
    fs::write(&peer_path, serde_json::to_vec(&corrupt_peer).unwrap()).unwrap();
    assert!(release(&store, "session", &values, "private-capability").is_err());
    assert_eq!(
        fs::read_dir(store.root().join("terminal-releases")).unwrap().count(),
        markers_before
    );
    fs::write(&peer_path, &peer_bytes).unwrap();
    assert!(release(&store, "session", &values[..1], "private-capability").is_err());
    assert!(release(&store, "session", &values, "other-capability").is_err());
    let mut conflict = values.clone();
    conflict[1].version = "wrong-version".into();
    assert!(release(&store, "session", &conflict, "private-capability").is_err());
    assert_eq!(
        store.live_references().unwrap(),
        before,
        "{}",
        log.failure_hint()
    );
    assert_eq!(
        fs::read_dir(store.root().join("terminal-releases")).unwrap().count(),
        markers_before
    );
    let mut reversed = values.clone();
    reversed.reverse();
    assert_eq!(
        release(&store, "session", &reversed, "private-capability").unwrap(),
        2
    );
    assert_eq!(
        release(&store, "session", &values, "private-capability").unwrap(),
        0
    );
    assert!(release(&store, "session", &conflict, "private-capability").is_err());
    assert!(pin(&store, "session", &values, "private-capability").is_err());
    let peer = store.live_references().unwrap();
    assert_eq!(
        peer,
        before
            .into_iter()
            .filter(|reference| reference.metadata["session_id"] == "peer")
            .collect::<Vec<_>>()
    );
    assert_eq!(
        release(&store, "not-yet-pinned", &values, "never-pinned-capability").unwrap(),
        0
    );
    let reopened = ActivationStore::open(store.root()).unwrap();
    assert!(
        pin(
            &reopened,
            "not-yet-pinned",
            &values,
            "never-pinned-capability"
        )
        .is_err()
    );
    assert_eq!(reopened.live_references().unwrap(), peer);
    writeln!(log.file, "wrong capability harmless; complete batch preflight; order-independent persistent terminal fencing; peer preserved").unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn test_activation_private_lifetime_paths_reject_redirection() {
    let mut log = TestLog::new("test_activation_private_lifetime_paths_reject_redirection");
    for directory in [
        "versions",
        "live-references",
        "terminal-releases",
        ".activation-mutation.lock",
    ] {
        let temp = TempDir::new().unwrap();
        let store = ActivationStore::open(temp.path().join("store")).unwrap();
        stage_payload(
            &store,
            &VersionId::new("version").unwrap(),
            "owned",
            &mut log,
        );
        let values = vec![payload(&store, "version")];
        pin(&store, "session", &values, "capability").unwrap();
        pin(&store, "peer", &values, "peer-capability").unwrap();
        let before = store.live_references().unwrap();
        let original = store.root().join(directory);
        let parked = temp.path().join("parked");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel"), b"untouched").unwrap();
        fs::rename(&original, &parked).unwrap();
        make_directory_redirect(&original, &outside, &mut log);
        assert!(
            pin(&store, "session", &values, "capability").is_err(),
            "pin followed {directory}"
        );
        assert!(
            release(&store, "session", &values, "capability").is_err(),
            "release followed {directory}"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"untouched");
        remove_directory_redirect(&original);
        fs::rename(&parked, &original).unwrap();
        assert_eq!(store.live_references().unwrap(), before);
        assert_eq!(
            release(&store, "session", &values, "capability").unwrap(),
            1
        );
        let peers = store.live_references().unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].metadata["session_id"], "peer");
        writeln!(
            log.file,
            "private pin/release rejected owned redirected {directory}; peer and sentinel preserved"
        )
        .unwrap();
    }
}

#[test]
fn test_activation_typed_payload_requires_existing_exact_version_root() {
    let mut log =
        TestLog::new("test_activation_typed_payload_requires_existing_exact_version_root");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let root = stage_payload(
        &store,
        &VersionId::new("version").unwrap(),
        "owned",
        &mut log,
    );
    let mut forged = payload(&store, "version");
    forged.root = temp.path().to_str().unwrap().into();
    assert!(pin(&store, "forged", &[forged], "forged-capability").is_err());
    assert!(
        pin(
            &store,
            "missing",
            &[payload(&store, "missing")],
            "missing-capability"
        )
        .is_err()
    );
    assert!(store.live_references().unwrap().is_empty());

    let mut nested = payload(&store, "version");
    nested.root = root.join("bin/ah").to_str().unwrap().into();
    assert!(pin(&store, "nested", &[nested], "nested-capability").is_err());
    assert!(store.live_references().unwrap().is_empty());
    writeln!(
        log.file,
        "typed pin rejects missing, unrelated and nested roots without publishing references"
    )
    .unwrap();
}

#[test]
fn test_activation_typed_pin_cleanup_gate_lifetime() {
    super::fs_lifetime::exercise_process_gate(
        "obligation_lifetime::test_activation_typed_pin_cleanup_gate_lifetime",
        "pin",
        |store| pin(store, "session", &[payload(store, "version")], "capability").unwrap(),
    );
}

#[test]
fn test_activation_immutable_publication_preserves_exact_temporary_collision() {
    let mut log =
        TestLog::new("test_activation_immutable_publication_preserves_exact_temporary_collision");
    if let Ok(mode) = std::env::var("AH_ACTIVATION_CHILD_MODE") {
        let directory = PathBuf::from(std::env::var_os("AH_ACTIVATION_CHILD_ROOT").unwrap());
        let store = ActivationStore::open(directory.join("store")).unwrap();
        stage_payload(
            &store,
            &VersionId::new("version").unwrap(),
            "owned",
            &mut log,
        );
        let values = vec![payload(&store, "version")];
        let destination = if mode == "pin-collision" {
            let id = ah_domain_types::session_obligation_payload_reference_id("session", "version")
                .unwrap();
            store.live_references_dir().join(format!("{id}.json"))
        } else {
            assert_eq!(mode, "terminal-collision");
            let digest =
                ah_domain_types::session_obligation_release_authority_digest("capability").unwrap();
            store
                .root()
                .join("terminal-releases")
                .join(format!("{}.json", digest.strip_prefix("sha256:").unwrap()))
        };
        // Only stage_version consumed nonce 0 in this fresh child. This is the
        // OUTER path formerly overwritten by the nested temporary rename.
        let foreign = destination.with_extension(format!("tmp.{}.1", std::process::id()));
        fs::write(&foreign, b"foreign exact immutable temporary").unwrap();
        if mode == "pin-collision" {
            assert!(pin(&store, "session", &values, "capability").is_err());
        } else {
            assert!(release(&store, "session", &values, "capability").is_err());
        }
        assert!(!destination.exists());
        assert_eq!(
            fs::read(&foreign).unwrap(),
            b"foreign exact immutable temporary"
        );
        assert!(store.live_references().unwrap().is_empty());
        pin(&store, "session", &values, "capability").unwrap();
        assert_eq!(
            release(&store, "session", &values, "capability").unwrap(),
            1
        );
        assert!(pin(&store, "session", &values, "capability").is_err());
        assert_eq!(
            fs::read(&foreign).unwrap(),
            b"foreign exact immutable temporary"
        );
        writeln!(log.file, "{mode}: exact owned collision preserved; retry publishes complete pin and permanent terminal fence").unwrap();
        return;
    }
    for mode in ["pin-collision", "terminal-collision"] {
        let temp = TempDir::new().unwrap();
        let mut child = super::fs_lifetime::OwnedChild::spawn(
            "obligation_lifetime::test_activation_immutable_publication_preserves_exact_temporary_collision",
            mode,
            temp.path(),
            &mut log,
        );
        child.finish();
    }
}

/// An idempotent retry of a payload pin must report the references that are
/// persisted, not freshly built ones. The retry runs more than one clock
/// second after the first call so the regression is deterministic: a rebuilt
/// reference carries a later `created_at_unix_seconds` and the receipts differ.
#[test]
fn test_activation_pin_retry_receipt_reports_the_persisted_references() {
    let mut log =
        TestLog::new("test_activation_pin_retry_receipt_reports_the_persisted_references");
    let temp = TempDir::new().unwrap();
    let store = ActivationStore::open(temp.path().join("store")).unwrap();
    let version = VersionId::new("version").unwrap();
    stage_payload(&store, &version, "owned", &mut log);
    let values = vec![payload(&store, "version")];
    let obligation = state("session");
    let request = || {
        SessionObligationPayloadPinRequest::new(
            "obligation",
            "capsule",
            &obligation,
            &values,
            "private-capability",
        )
    };
    let first = store.pin_session_obligation_payloads(request()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let retry = store.pin_session_obligation_payloads(request()).unwrap();
    assert_eq!(first.references(), retry.references());
    writeln!(
        log.file,
        "retry after 1.1s returned the persisted references unchanged"
    )
    .unwrap();
}
