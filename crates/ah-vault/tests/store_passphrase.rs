// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a passphrase opens a store (`Vault::passphrase_opens_store`), the
//! check a passphrase change makes before it re-wraps anything: the UMK
//! wrapping in `umk.json` must open, and on a host that is a device, the
//! device keypair in `this-device.json` must open under the same Root Unlock
//! Key too. A host that holds the vault without being a device has no
//! `this-device.json`, so the UMK alone decides.
//!
//! No mocks: real vaults in temp dirs. Every passphrase is a fake test value.

use std::path::PathBuf;

use ah_vault::Vault;

const PASS_X: &str = "store-passphrase-first-host";
const PASS_Y: &str = "store-passphrase-second-host";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-store-passphrase-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn a_host_that_is_not_a_device_is_opened_by_the_vaults_passphrase() {
    let log = log_file("a_host_that_is_not_a_device_is_opened_by_the_vaults_passphrase");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create(PASS_X).expect("create");
    assert!(!vault.is_device(), "a created vault is not a device");

    assert!(vault.passphrase_opens_store(PASS_X).expect("check"));
    assert!(!vault.passphrase_opens_store(PASS_Y).expect("check"));
    std::fs::write(&log, "opened by its own passphrase only\n").expect("log");
}

/// A device opens only when its own keypair opens too: another device's
/// `this-device.json` put in place of its own does not, though the UMK still
/// opens under the passphrase.
#[test]
fn a_device_is_opened_only_when_its_own_keypair_opens_too() {
    let log = log_file("a_device_is_opened_only_when_its_own_keypair_opens_too");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut x = Vault::open(dir.path().join("x"));
    x.create_first_device(PASS_X, "device-x").expect("first device");
    assert!(x.is_device());
    assert!(x.passphrase_opens_store(PASS_X).expect("check"));
    assert!(!x.passphrase_opens_store(PASS_Y).expect("check"));

    let mut y = Vault::open(dir.path().join("y"));
    y.create_first_device(PASS_Y, "device-y").expect("first device");
    std::fs::copy(y.paths().this_device_file(), x.paths().this_device_file())
        .expect("another device's keypair");
    assert!(
        !x.passphrase_opens_store(PASS_X).expect("check"),
        "the UMK opens, the device keypair does not"
    );
    std::fs::write(&log, "a foreign device keypair does not open\n").expect("log");
}
