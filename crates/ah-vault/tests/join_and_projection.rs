// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M7 (G2): a second device joins an existing vault from an
//! approver's grant, and a launching device seals a projection for one
//! enrolled device.
//!
//! No mocks: two real vault directories in temp dirs, the real device, wrap
//! and AEAD code. The "relay" between them is a JSON round trip of the grant,
//! which is exactly what the relay stores (ciphertext and public keys).

use ah_vault::{
    EnrollmentGrant, Vault, VaultError, generate_device, new_enrollment_request, object_id,
};

const PASS_A: &str = "first-device-passphrase";
const PASS_B: &str = "second-device-own-passphrase";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

/// Device A creates the vault and seals a credential; B requests enrollment, A
/// approves with the fingerprint the operator compared, B joins.
fn joined_pair() -> (tempfile::TempDir, tempfile::TempDir, Vault, Vault, String) {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let generated = generate_device();
    let device_id = generated.id.clone();
    let request = new_enrollment_request(&generated, "device-b");
    let fingerprint = request.computed_fingerprint();
    let grant = a.approve_enrollment_grant(&request, &fingerprint).unwrap();
    // The relay stores and returns the grant as JSON.
    let grant: EnrollmentGrant =
        serde_json::from_slice(&serde_json::to_vec(&grant).unwrap()).unwrap();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    b.join_with_grant(generated, &grant, PASS_B).unwrap();
    (dir_a, dir_b, a, b, device_id)
}

#[test]
fn a_joined_device_unlocks_with_its_own_passphrase_and_opens_the_vaults_objects() {
    let (_a_dir, _b_dir, a, mut b, device_id) = joined_pair();
    assert!(b.is_unlocked());
    assert!(b.read_devices().unwrap().contains(&device_id));
    assert_eq!(a.read_devices().unwrap().devices.len(), 2);

    // B opens an object sealed on A once it holds the bytes (here: a copy of
    // the sealed file, as the sync client would install it).
    let sealed = a.read_sealed_object(&object_id("work", "claude")).unwrap().unwrap();
    let plaintext = b.open_sealed_object(&sealed).unwrap();
    assert!(contains(&plaintext, b"invented-secret-value"));

    // B locks and unlocks with ITS passphrase; A's passphrase does not open B.
    b.lock();
    assert!(b.unlock(PASS_A).is_err());
    b.unlock(PASS_B).unwrap();
    assert!(b.is_unlocked());
}

#[test]
fn a_fingerprint_mismatch_aborts_the_approval() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let request = new_enrollment_request(&generate_device(), "device-b");
    let other = new_enrollment_request(&generate_device(), "device-c").computed_fingerprint();
    assert!(matches!(
        a.approve_enrollment_grant(&request, &other),
        Err(VaultError::FingerprintMismatch)
    ));
    assert_eq!(
        a.read_devices().unwrap().devices.len(),
        1,
        "nothing was enrolled"
    );
}

#[test]
fn a_grant_for_another_device_or_an_existing_vault_is_refused() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();

    // Another keypair cannot use B's grant.
    let dir_c = tempfile::tempdir().unwrap();
    let mut c = Vault::open(dir_c.path().join("credentials"));
    assert!(c.join_with_grant(generate_device(), &grant, PASS_B).is_err());
    assert!(!c.is_initialized(), "a refused join writes nothing");

    // A host that already has a vault never joins over it.
    let mut a_again = Vault::open(dir_a.path().join("credentials"));
    assert!(matches!(
        a_again.join_with_grant(generated, &grant, PASS_B),
        Err(VaultError::AlreadyExists)
    ));
}

/// A host holding a copy of A's `umk.json` (no device record of its own) is
/// initialized but not a device; a grant of A's vault makes it one, under its
/// own passphrase, keeping its sealed objects and its sync ledger
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § The proxy host's vault
/// device, decision Q49).
#[test]
fn a_host_holding_a_copied_vault_joins_that_vault() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    a.seal_registry_credential("work", "claude", br#"{"token":"invented-secret-value"}"#)
        .unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(b_vault.join("objects")).unwrap();
    let a_vault = dir_a.path().join("credentials").join("vault");
    std::fs::copy(a_vault.join("umk.json"), b_vault.join("umk.json")).unwrap();
    let id = object_id("work", "claude");
    std::fs::copy(
        a_vault.join("objects").join(format!("{id}.json")),
        b_vault.join("objects").join(format!("{id}.json")),
    )
    .unwrap();
    let ledger = "# kept by the copied vault\n";
    std::fs::write(b_vault.join("sync-state.toml"), ledger).unwrap();

    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(
        b.is_initialized() && !b.is_device(),
        "a copy is not a device"
    );
    assert_eq!(
        b.vault_fingerprint().unwrap(),
        a.vault_fingerprint().unwrap()
    );

    let generated = generate_device();
    let device_id = generated.id.clone();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    b.join_with_grant(generated, &grant, PASS_B).unwrap();
    assert!(b.is_device());
    assert_eq!(b.read_this_device().unwrap().id, device_id);
    assert!(a.read_devices().unwrap().contains(&device_id), "A knows B");
    assert_eq!(
        std::fs::read_to_string(b_vault.join("sync-state.toml")).unwrap(),
        ledger,
        "the ledger of the copy is kept"
    );
    b.lock();
    assert!(
        b.unlock(PASS_A).is_err(),
        "the copied wrapping was replaced"
    );
    b.unlock(PASS_B).unwrap();
    let plaintext = b.open_object(&id).unwrap();
    assert!(contains(&plaintext, b"invented-secret-value"));

    // Once a device, it never joins again.
    let again = generate_device();
    let request = new_enrollment_request(&again, "device-b-again");
    let grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    assert!(matches!(
        b.join_with_grant(again, &grant, PASS_B),
        Err(VaultError::AlreadyExists)
    ));
}

/// A grant of another vault than the copy a host holds is refused and
/// changes nothing (decision Q49).
#[test]
fn a_host_holding_a_copied_vault_refuses_a_grant_of_another_vault() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let dir_other = tempfile::tempdir().unwrap();
    let mut other = Vault::open(dir_other.path().join("credentials"));
    other.create_first_device("another-vault-passphrase", "other").unwrap();

    let dir_b = tempfile::tempdir().unwrap();
    let b_vault = dir_b.path().join("credentials").join("vault");
    std::fs::create_dir_all(&b_vault).unwrap();
    let copied = dir_a.path().join("credentials").join("vault").join("umk.json");
    std::fs::copy(&copied, b_vault.join("umk.json")).unwrap();
    let before = std::fs::read(b_vault.join("umk.json")).unwrap();

    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let grant = other
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .unwrap();
    let mut b = Vault::open(dir_b.path().join("credentials"));
    let refused = b.join_with_grant(generated, &grant, PASS_B);
    assert!(
        matches!(&refused, Err(VaultError::Malformed(reason)) if reason.contains("another vault")),
        "{refused:?}"
    );
    assert!(!b.is_device());
    assert_eq!(std::fs::read(b_vault.join("umk.json")).unwrap(), before);
    assert!(!b_vault.join("devices.json").exists());
}

#[test]
fn a_tampered_grant_is_refused() {
    let dir_a = tempfile::tempdir().unwrap();
    let mut a = Vault::open(dir_a.path().join("credentials"));
    a.create_first_device(PASS_A, "device-a").unwrap();
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let mut grant = a.approve_enrollment_grant(&request, &request.computed_fingerprint()).unwrap();
    // A relay substituting the identity (its own vault) breaks the inviter
    // signature check.
    grant.upload.identity_ed25519_public[0] ^= 0xff;
    let dir_b = tempfile::tempdir().unwrap();
    let mut b = Vault::open(dir_b.path().join("credentials"));
    assert!(b.join_with_grant(generated, &grant, PASS_B).is_err());
    assert!(!b.is_initialized());
}

#[test]
fn a_projection_opens_only_on_its_device_and_only_for_its_launch() {
    let (_a_dir, _b_dir, mut a, mut b, device_id) = joined_pair();
    let envelope = a
        .seal_projection(&device_id, "launch-1", b"CLAUDE-TOKEN-invented-0001")
        .unwrap();
    assert!(!contains(&envelope, b"CLAUDE-TOKEN-invented-0001"));

    let opened = b.open_projection("launch-1", &envelope).unwrap();
    assert_eq!(opened, b"CLAUDE-TOKEN-invented-0001");

    // Another launch context is refused; so is the sealing device itself.
    assert!(b.open_projection("launch-2", &envelope).is_err());
    assert!(a.open_projection("launch-1", &envelope).is_err());
    // A device that is not in the roster cannot be a target.
    assert!(matches!(
        a.seal_projection("no-such-device", "launch-1", b"x"),
        Err(VaultError::DeviceNotFound(_))
    ));
}
