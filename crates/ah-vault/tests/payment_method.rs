// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Payment methods (APR-AREQ5 of `specs/Interactive-Login-Requests.md`): the
//! details Agent Harbor fills into a checkout, sealed like every personal
//! object, local to this device (never in the sync ledger), opened only with
//! the vault unlocked, and removable without it. The card number below is a
//! public test number.

use ah_vault::{Vault, VaultError, payment_method_object_id};

const PASS: &str = "payment-method-test-passphrase";
const CARD: &[u8] = b"{\"number\":\"4242424242424242\"}";

#[test]
fn a_payment_method_round_trips_stays_local_and_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path());
    vault.create(PASS).expect("create vault");

    let id = vault.seal_payment_method("virtual-1", CARD).expect("seal");
    assert_eq!(id, payment_method_object_id("virtual-1"));
    let file = dir.path().join("vault").join("objects").join(format!("{id}.json"));
    let on_disk = std::fs::read(&file).unwrap();
    assert!(
        !on_disk.windows(b"4242".len()).any(|w| w == b"4242"),
        "the object holds ciphertext, not the card number"
    );
    assert!(
        !vault.read_sync_state().unwrap().objects.contains_key(&id),
        "a payment method is never in the sync ledger"
    );
    assert_eq!(vault.open_payment_method("virtual-1").unwrap(), CARD);

    vault.lock();
    assert!(matches!(
        vault.open_payment_method("virtual-1"),
        Err(VaultError::Locked)
    ));
    assert!(vault.remove_payment_method("virtual-1").unwrap());
    assert!(!file.exists());
    assert!(!vault.remove_payment_method("virtual-1").unwrap());
    vault.unlock(PASS).unwrap();
    assert!(matches!(
        vault.open_payment_method("virtual-1"),
        Err(VaultError::ObjectNotFound(_))
    ));
}

#[test]
fn payment_method_ids_are_one_safe_path_component_in_their_own_namespace() {
    let id = payment_method_object_id("../../etc/passwd");
    assert!(!id.contains('/'), "{id}");
    assert!(id.starts_with("payment_"), "{id}");
    assert_ne!(payment_method_object_id("a"), payment_method_object_id("b"));
}

#[test]
fn the_payment_methods_held_are_listed_without_an_unlock_and_apart_from_other_objects() {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path());
    vault.create(PASS).expect("create vault");
    assert!(vault.payment_method_ids().unwrap().is_empty());
    vault.seal_payment_method("b-card", CARD).unwrap();
    vault.seal_payment_method("a-transfer", b"{}").unwrap();
    vault.seal_session_credential("sess", b"k").unwrap();
    vault.seal_service_credential("svc", "figma", b"{}").unwrap();
    vault.lock();
    assert_eq!(
        vault.payment_method_ids().unwrap(),
        vec!["a-transfer".to_string(), "b-card".to_string()]
    );
    assert_eq!(
        vault.session_credential_ids().unwrap(),
        vec!["sess".to_string()]
    );
}
