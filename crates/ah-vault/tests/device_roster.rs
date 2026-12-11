// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device roster of a vault (`vault/devices.json`): renaming a device
//! changes only its name, and revoking one rotates the UMK and marks every
//! re-wrapped object as changed, so the next sync pass pushes it.

use std::path::PathBuf;

use ah_vault::{Vault, VaultError, generate_device, new_enrollment_request, object_id};

const PASSPHRASE: &str = "device-roster-test-passphrase";
const SECRET: &[u8] = br#"{"token":"invented-secret-value"}"#;

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-device-roster-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

/// A first device with a second one approved into its roster; returns the
/// vault and the second device's id.
fn vault_with_two_devices(dir: &tempfile::TempDir) -> (Vault, String) {
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create_first_device(PASSPHRASE, "device-a").expect("first device");
    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    vault
        .approve_enrollment_grant(&request, &request.computed_fingerprint())
        .expect("approve");
    (vault, generated.id)
}

#[test]
fn a_renamed_device_keeps_its_keys_and_an_unknown_one_is_refused() {
    let log = log_file("a_renamed_device_keeps_its_keys");
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut vault, device_b) = vault_with_two_devices(&dir);
    let before = vault.read_devices().expect("roster");
    assert_eq!(before.get(&device_b).expect("listed").name, "device-b");

    vault.rename_device(&device_b, "build-box").expect("rename");

    // The rename is on disk: a fresh handle on the same directory reads it.
    let after = Vault::open(dir.path().join("credentials")).read_devices().expect("roster");
    let renamed = after.get(&device_b).expect("still listed");
    let original = before.get(&device_b).expect("listed");
    assert_eq!(renamed.name, "build-box");
    assert_eq!(renamed.x25519_public, original.x25519_public);
    assert_eq!(renamed.ed25519_public, original.ed25519_public);
    assert_eq!(renamed.wrapped_umk, original.wrapped_umk);
    assert_eq!(renamed.inviter_signature, original.inviter_signature);
    assert_eq!(after.devices.len(), before.devices.len());
    for device in before.devices.iter().filter(|device| device.id != device_b) {
        assert_eq!(after.get(&device.id).expect("listed").name, device.name);
    }
    assert_eq!(
        after.umk_epoch, before.umk_epoch,
        "a rename rotates nothing"
    );

    // An id the roster does not list is refused, and the roster is unchanged.
    let roster_file = vault.paths().devices_file();
    let bytes = std::fs::read(&roster_file).expect("roster file");
    match vault.rename_device("no-such-device", "anything") {
        Err(VaultError::DeviceNotFound(id)) => assert_eq!(id, "no-such-device"),
        other => panic!("expected DeviceNotFound, got {other:?}"),
    }
    assert_eq!(std::fs::read(&roster_file).expect("roster file"), bytes);
    std::fs::write(&log, "renamed device-b to build-box\n").expect("log");
}

/// The re-wrapped DEK is a new local version of the object: its ledger entry
/// moves one version past the one the platform confirmed, in the next key
/// epoch, so a sync pass pushes it; its plaintext is unchanged.
#[test]
fn revoking_a_device_marks_every_rewrapped_object_for_the_next_push() {
    let log = log_file("revoking_a_device_marks_every_rewrapped_object");
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut vault, device_b) = vault_with_two_devices(&dir);
    let id = vault.seal_registry_credential("work", "claude", SECRET).expect("seal");
    assert_eq!(id, object_id("work", "claude"));
    // A push stored it, and the platform confirmed version 5.
    vault.set_object_version(&id, 5).expect("stamp");
    let pushed = vault.read_sync_state().expect("ledger").objects[&id].clone();
    assert_eq!(pushed.version, 5);
    assert!(!pushed.changed_since_sync());

    vault.revoke_device_with_passphrase(&device_b, PASSPHRASE).expect("revoke");

    let rotated = vault.read_sync_state().expect("ledger").objects[&id].clone();
    std::fs::write(&log, format!("before {pushed:?}\nafter {rotated:?}\n")).expect("log");
    assert_eq!(rotated.version, 6, "one version past the pushed one");
    assert_eq!(rotated.epoch, pushed.epoch + 1, "the next UMK generation");
    assert_eq!(rotated.synced_version, Some(5));
    assert!(rotated.changed_since_sync(), "the next sync pass pushes it");
    assert!(!vault.read_devices().expect("roster").contains(&device_b));
    assert_eq!(vault.open_object(&id).expect("open"), SECRET);
}
