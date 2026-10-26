// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handover objects (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the
//! proxy host): a login sealed to one enrolled device, opened only there.
//!
//! Two devices of one vault are simulated as the other vault suites do: the
//! proxy host creates the vault (its own device identity), and the sending
//! device shares the wrapped UMK and the device roster (not the proxy's
//! `this-device.json`). Every value here is a fake test value.

use std::path::Path;

use ah_vault::{
    Vault, VaultError, handover_account_object_id, handover_object_id, handover_target,
};

const PASSPHRASE: &str = "handover-test-passphrase";
const PLAINTEXT: &[u8] = br#"{"format":"ah-registry-credential/v1","fake":"login"}"#;

fn log_file(test: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-handover-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn copy_vault_files(from: &Path, to: &Path) {
    std::fs::create_dir_all(to.join("vault")).expect("vault dir");
    for file in ["umk.json", "devices.json"] {
        std::fs::copy(from.join("vault").join(file), to.join("vault").join(file)).expect("copy");
    }
}

#[test]
fn handover_ids_name_the_target_and_the_account_object() {
    let id = handover_object_id("0a1b2c", "work", "codex");
    assert_eq!(id, "handover_0a1b2c_acct_work_codex");
    assert_eq!(handover_target(&id), Some("0a1b2c"));
    assert_eq!(handover_account_object_id(&id), Some("acct_work_codex"));
    assert_eq!(handover_target("acct_work_codex"), None);
    ah_vault::validate_object_id(&id).expect("a valid object id");
}

#[test]
fn only_the_target_device_opens_a_handover() {
    let log = log_file("only_the_target_device_opens_a_handover");
    let proxy_dir = tempfile::tempdir().expect("tempdir");
    let device_dir = tempfile::tempdir().expect("tempdir");

    let mut proxy = Vault::open(proxy_dir.path());
    proxy.create_first_device(PASSPHRASE, "proxy-host").expect("proxy vault");
    let proxy_id = proxy.read_this_device().expect("this device").id;
    copy_vault_files(proxy_dir.path(), device_dir.path());

    let mut device = Vault::open(device_dir.path());
    device.unlock(PASSPHRASE).expect("device unlocks the shared vault");
    let id = device
        .seal_handover(&proxy_id, "work", "codex", PLAINTEXT)
        .expect("seal a handover to the proxy host");
    assert!(device.read_sync_state().expect("ledger").get(&id).is_some());

    // The UMK alone does not open it: the outer layer is not under the UMK.
    let sealed = device.read_sealed_object(&id).expect("read").expect("present");
    assert!(device.open_sealed_object(&sealed).is_err());
    // The sending device has no device key for it.
    assert!(device.open_handover(&id).is_err());

    // Deliver it to the proxy host as the relay would (opaque bytes).
    std::fs::create_dir_all(proxy_dir.path().join("vault/objects")).expect("objects");
    proxy.write_sealed_object(&sealed, 1).expect("install");
    let opened = proxy.open_handover(&id).expect("the target opens it");
    assert_eq!(opened, PLAINTEXT);

    // A handover to an unknown device is refused at sealing.
    assert!(matches!(
        device.seal_handover(
            "ffffffffffffffffffffffffffffffff",
            "work",
            "codex",
            PLAINTEXT
        ),
        Err(VaultError::DeviceNotFound(_))
    ));

    // A handover that a non-member wrote (the relay knows the target's
    // public key) cannot be opened: its inner layer is not under this UMK.
    let other_dir = tempfile::tempdir().expect("tempdir");
    let mut other = Vault::open(other_dir.path());
    other.create_first_device("another-vault", "elsewhere").expect("other vault");
    std::fs::copy(
        proxy_dir.path().join("vault/devices.json"),
        other_dir.path().join("vault/devices.json"),
    )
    .expect("roster");
    let forged_id = other.seal_handover(&proxy_id, "work", "codex", PLAINTEXT).expect("forge");
    let forged = other.read_sealed_object(&forged_id).expect("read").expect("present");
    proxy.write_sealed_object(&forged, 2).expect("install forged");
    assert!(
        proxy.open_handover(&forged_id).is_err(),
        "a forged handover is refused"
    );
    std::fs::write(&log, "handover opened by its target only\n").expect("log");
}

#[test]
fn device_revocation_keeps_a_pending_handover_and_rewraps_the_rest() {
    let proxy_dir = tempfile::tempdir().expect("tempdir");
    let mut proxy = Vault::open(proxy_dir.path());
    proxy.create_first_device(PASSPHRASE, "proxy-host").expect("proxy vault");
    let proxy_id = proxy.read_this_device().expect("this device").id;
    proxy.seal_registry_credential("other", "claude", b"{}").expect("seal");
    let id = proxy.seal_handover(&proxy_id, "work", "codex", PLAINTEXT).expect("seal");
    // A second roster entry to revoke (a copy of this device's public
    // record under another id).
    let roster_path = proxy_dir.path().join("vault/devices.json");
    let mut roster: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&roster_path).expect("roster")).expect("json");
    let mut second = roster["devices"][0].clone();
    second["id"] = serde_json::json!("ffffffffffffffffffffffffffffffff");
    roster["devices"].as_array_mut().expect("devices").push(second);
    std::fs::write(&roster_path, serde_json::to_vec(&roster).expect("json")).expect("write");
    // Revoking rotates the UMK and re-wraps every object; it must not fail
    // on the handover, whose DEK is not wrapped under the UMK.
    proxy
        .revoke_device_with_passphrase("ffffffffffffffffffffffffffffffff", PASSPHRASE)
        .expect("revoke and rotate");
    assert!(proxy.read_sealed_object(&id).expect("read").is_some());
    assert_eq!(
        proxy.open_object("acct_other_claude").expect("re-wrapped"),
        b"{}"
    );
}
