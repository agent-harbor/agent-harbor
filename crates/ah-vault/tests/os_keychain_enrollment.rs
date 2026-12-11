// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OS-keystore unlock backend, against the in-process mock keystore (the
//! test stand-in for Secret Service / Keychain): each vault on a host keeps
//! its own keystore entry, under a stable per-vault id, so enrolling a second
//! vault never takes the first one's root unlock key.
//!
//! The mock store is process-wide, so this binary holds a single test.

use std::path::PathBuf;

use ah_vault::{UnlockMethod, Vault};

const PASSPHRASE: &str = "os-keychain-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-os-keychain-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn keychain_vault_id(vault: &Vault) -> String {
    let config = vault.read_unlock_config().expect("unlock config");
    config.entry(UnlockMethod::OsKeychain).expect("enrolled").vault_id.clone()
}

#[test]
fn two_vaults_on_one_host_keep_separate_keystore_entries() {
    let log = log_file("two_vaults_on_one_host_keep_separate_keystore_entries");
    ah_vault::unlock::install_mock_keystore();
    let dir = tempfile::tempdir().expect("tempdir");
    let mut first = Vault::open(dir.path().join("first"));
    first.create(PASSPHRASE).expect("create");
    first.enroll_os_keychain().expect("enroll");
    let first_id = keychain_vault_id(&first);

    let mut second = Vault::open(dir.path().join("second"));
    second.create(PASSPHRASE).expect("create");
    second.enroll_os_keychain().expect("enroll");
    let second_id = keychain_vault_id(&second);
    std::fs::write(&log, format!("{first_id}\n{second_id}\n")).expect("log");

    for id in [&first_id, &second_id] {
        assert_eq!(id.len(), 32, "a 128-bit hex token: {id:?}");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id:?}");
    }
    assert_ne!(first_id, second_id);

    // Re-enrolling rotates the key but keeps the vault's id.
    first.enroll_os_keychain().expect("re-enroll");
    assert_eq!(keychain_vault_id(&first), first_id);

    // Each vault still unlocks from its own entry.
    for vault in [&mut first, &mut second] {
        vault.lock();
        vault
            .unlock_with_method(UnlockMethod::OsKeychain, None)
            .expect("keystore unlock");
        assert!(vault.is_unlocked());
    }
}
