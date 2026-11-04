// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session credentials: the secret one agent session was started with, sealed
//! like every personal object, local to this device (never in the sync
//! ledger), opened only with the vault unlocked, and removable without it.

use ah_vault::{Vault, VaultError, session_credential_object_id};

const PASS: &str = "session-credential-test-passphrase";

#[test]
fn a_session_credential_round_trips_stays_local_and_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path());
    vault.create(PASS).expect("create vault");

    let id = vault.seal_session_credential("sess-1", b"sk-session-key").expect("seal");
    assert_eq!(id, session_credential_object_id("sess-1"));
    let file = dir.path().join("vault").join("objects").join(format!("{id}.json"));
    assert!(file.is_file(), "the sealed object is on disk");
    let on_disk = std::fs::read(&file).unwrap();
    assert!(
        !on_disk.windows(b"sk-session-key".len()).any(|w| w == b"sk-session-key"),
        "the object holds ciphertext, not the key"
    );
    assert!(
        !vault.read_sync_state().unwrap().objects.contains_key(&id),
        "a session credential is never in the sync ledger"
    );
    assert_eq!(
        vault.open_session_credential("sess-1").unwrap(),
        b"sk-session-key"
    );

    // Locked: not opened.
    vault.lock();
    assert!(matches!(
        vault.open_session_credential("sess-1"),
        Err(VaultError::Locked)
    ));
    // Removal needs no unlock, and is idempotent.
    assert!(vault.remove_session_credential("sess-1").unwrap());
    assert!(!file.exists());
    assert!(!vault.remove_session_credential("sess-1").unwrap());
    vault.unlock(PASS).unwrap();
    assert!(matches!(
        vault.open_session_credential("sess-1"),
        Err(VaultError::ObjectNotFound(_))
    ));
}

#[test]
fn session_credential_ids_are_one_safe_path_component_in_their_own_namespace() {
    let id = session_credential_object_id("../../etc/passwd");
    assert!(!id.contains('/'), "{id}");
    assert!(id.starts_with("session_"), "{id}");
    assert_ne!(
        session_credential_object_id("a"),
        session_credential_object_id("b")
    );
}

#[test]
fn the_sessions_a_credential_is_held_for_are_listed_without_an_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path());
    vault.create(PASS).expect("create vault");
    assert!(vault.session_credential_ids().unwrap().is_empty());
    vault.seal_session_credential("b-session", b"k1").unwrap();
    vault.seal_session_credential("a-session", b"k2").unwrap();
    vault.seal_service_credential("svc", "figma", b"{}").unwrap();
    vault.lock();
    assert_eq!(
        vault.session_credential_ids().unwrap(),
        vec!["a-session".to_string(), "b-session".to_string()]
    );
}
