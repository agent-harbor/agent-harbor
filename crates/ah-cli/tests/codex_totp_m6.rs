// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Operator-provided TOTP factors for a Codex account, stored in a real vault (CXR M6).
//!
//! No mock: the vault, its sealing, its sync ledger and the file system are real. The
//! tests check storage only. No code is generated or submitted, and no provider page is
//! touched, which is the AUP boundary for this milestone.

use ah_cli::credentials::codex_totp::{add_factor, list_factors, remove_factor};
use ah_credentials::codex_factor::{CodexTotpDoc, seed_service};
use ah_vault::Vault;
use chrono::Utc;

const PASS: &str = "correct-horse-battery-staple";
const ACCOUNT: &str = "codex-work";
const SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const OTHER_SEED: &str = "JBSWY3DPEHPK3PXP";

fn vault_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.create_first_device(PASS, "codex-totp-test").unwrap();
    dir
}

fn all_bytes(dir: &std::path::Path) -> Vec<u8> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                out.extend(bytes);
            }
        }
    }
    out
}

fn seed_object_present(dir: &std::path::Path, label: &str) -> bool {
    let vault = Vault::open(dir.to_path_buf());
    vault
        .read_sealed_object(&ah_vault::svc_object_id(ACCOUNT, &seed_service(label)))
        .unwrap()
        .is_some()
}

#[test]
fn an_added_factor_is_listed_and_its_seed_is_sealed_and_synced() {
    let dir = vault_dir();
    add_factor(dir.path(), PASS, ACCOUNT, "totp", SEED, Utc::now()).unwrap();

    let listed = list_factors(dir.path(), PASS, ACCOUNT).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].label, "totp");

    // The seed object is in the sync ledger, so `push` carries it to the server.
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.unlock(PASS).unwrap();
    let ledger = vault.read_sync_state().unwrap();
    assert!(
        ledger
            .objects
            .contains_key(&ah_vault::svc_object_id(ACCOUNT, &seed_service("totp")))
    );
    assert!(
        ledger
            .objects
            .contains_key(&ah_vault::svc_object_id(ACCOUNT, "codex-totp-index"))
    );
    vault.lock();

    // The seed is recoverable only as a sealed document for this account and label.
    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.unlock(PASS).unwrap();
    let bytes = vault.open_service_credential(ACCOUNT, &seed_service("totp")).unwrap();
    let doc = CodexTotpDoc::from_bytes(&bytes, ACCOUNT, "totp").unwrap();
    assert_eq!(doc.seed(), SEED);
}

#[test]
fn the_seed_never_appears_in_plaintext_on_disk() {
    let dir = vault_dir();
    add_factor(dir.path(), PASS, ACCOUNT, "totp", SEED, Utc::now()).unwrap();
    let on_disk = all_bytes(dir.path());
    assert!(
        !on_disk.windows(SEED.len()).any(|w| w == SEED.as_bytes()),
        "the seed must only exist sealed"
    );
}

#[test]
fn a_duplicate_label_is_refused_and_the_original_seed_survives() {
    let dir = vault_dir();
    add_factor(dir.path(), PASS, ACCOUNT, "totp", SEED, Utc::now()).unwrap();
    let err = add_factor(dir.path(), PASS, ACCOUNT, "totp", OTHER_SEED, Utc::now()).unwrap_err();
    assert!(err.to_string().contains("already exists"), "{err}");

    let mut vault = Vault::open(dir.path().to_path_buf());
    vault.unlock(PASS).unwrap();
    let bytes = vault.open_service_credential(ACCOUNT, &seed_service("totp")).unwrap();
    assert_eq!(
        CodexTotpDoc::from_bytes(&bytes, ACCOUNT, "totp").unwrap().seed(),
        SEED
    );
    assert_eq!(list_factors(dir.path(), PASS, ACCOUNT).unwrap().len(), 1);
}

#[test]
fn an_invalid_seed_writes_nothing() {
    let dir = vault_dir();
    let err = add_factor(
        dir.path(),
        PASS,
        ACCOUNT,
        "totp",
        "not base32!!",
        Utc::now(),
    )
    .unwrap_err();
    assert!(
        !err.to_string().contains("not base32"),
        "the seed is never echoed: {err}"
    );
    assert!(list_factors(dir.path(), PASS, ACCOUNT).unwrap().is_empty());
    assert!(!seed_object_present(dir.path(), "totp"));
}

#[test]
fn a_wrong_passphrase_is_refused() {
    let dir = vault_dir();
    add_factor(dir.path(), PASS, ACCOUNT, "totp", SEED, Utc::now()).unwrap();
    assert!(list_factors(dir.path(), "not-the-passphrase", ACCOUNT).is_err());
}

#[test]
fn removing_a_factor_clears_its_index_entry_and_its_seed() {
    let dir = vault_dir();
    add_factor(dir.path(), PASS, ACCOUNT, "totp", SEED, Utc::now()).unwrap();
    add_factor(dir.path(), PASS, ACCOUNT, "phone-2", OTHER_SEED, Utc::now()).unwrap();

    remove_factor(dir.path(), PASS, ACCOUNT, "totp").unwrap();
    let labels: Vec<_> = list_factors(dir.path(), PASS, ACCOUNT)
        .unwrap()
        .into_iter()
        .map(|e| e.label)
        .collect();
    assert_eq!(labels, ["phone-2"]);
    assert!(!seed_object_present(dir.path(), "totp"));
    assert!(
        seed_object_present(dir.path(), "phone-2"),
        "other factors are untouched"
    );
}

#[test]
fn removing_an_unknown_factor_is_an_error() {
    let dir = vault_dir();
    let err = remove_factor(dir.path(), PASS, ACCOUNT, "nope").unwrap_err();
    assert!(err.to_string().contains("no factor"), "{err}");
}
