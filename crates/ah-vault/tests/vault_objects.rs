// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Personal vault objects seen from outside the crate: removing a named
//! service credential, and the modification time the sync client's conflict
//! resolution falls back to.

use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use ah_vault::{Vault, VaultError, svc_object_id};

const PASSPHRASE: &str = "vault-objects-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-vault-objects-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn new_vault(dir: &tempfile::TempDir) -> Vault {
    let mut vault = Vault::open(dir.path().join("credentials"));
    vault.create(PASSPHRASE).expect("create");
    vault
}

/// Removal reports whether an object was there, drops it from the ledger and
/// the listing, leaves every other credential alone, and needs no unlocked
/// session.
#[test]
fn removing_a_service_credential_reports_whether_it_existed() {
    let log = log_file("removing_a_service_credential_reports_whether_it_existed");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let figma = vault
        .seal_service_credential("figma-pat", "figma", b"invented-figma-token")
        .expect("seal");
    let linear = vault
        .seal_service_credential("linear-key", "linear", b"invented-linear-token")
        .expect("seal");
    assert_eq!(figma, svc_object_id("figma-pat", "figma"));
    assert_eq!(
        vault.service_credential_ids().expect("ids"),
        [figma.clone(), linear.clone()]
    );

    assert!(vault.remove_service_credential("figma-pat", "figma").expect("remove"));
    assert!(vault.read_sealed_object(&figma).expect("read").is_none());
    assert!(!vault.read_sync_state().expect("ledger").objects.contains_key(&figma));
    assert_eq!(
        vault.service_credential_ids().expect("ids"),
        std::slice::from_ref(&linear)
    );
    assert!(vault.open_service_credential("figma-pat", "figma").is_err());
    assert!(
        !vault.remove_service_credential("figma-pat", "figma").expect("remove again"),
        "nothing left to remove"
    );
    assert_eq!(
        vault.open_service_credential("linear-key", "linear").expect("open"),
        b"invented-linear-token"
    );

    vault.lock();
    assert!(
        vault
            .remove_service_credential("linear-key", "linear")
            .expect("remove while locked"),
        "removal deletes ciphertext and needs no unlocked session"
    );
    assert!(vault.service_credential_ids().expect("ids").is_empty());
    std::fs::write(&log, format!("removed {figma} and {linear}\n")).expect("log");
}

/// The mtime is the object file's, in whole Unix seconds; an object that is
/// not there has none, and an id that is not one path component is refused.
#[test]
fn an_objects_mtime_is_its_files_in_unix_seconds() {
    let log = log_file("an_objects_mtime_is_its_files_in_unix_seconds");
    let dir = tempfile::tempdir().expect("tempdir");
    let mut vault = new_vault(&dir);
    let id = vault
        .seal_registry_credential("work", "codex", br#"{"token":"invented"}"#)
        .expect("seal");
    let file = vault.paths().object_file(&id);
    let modified = UNIX_EPOCH + Duration::from_millis(1_795_169_707_250);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .expect("open object file")
        .set_modified(modified)
        .expect("set mtime");

    assert_eq!(
        vault.object_mtime_unix(&id).expect("mtime"),
        Some(1_795_169_707)
    );
    assert_eq!(
        vault.object_mtime_unix("cred_work_absent").expect("mtime"),
        None
    );
    assert!(matches!(
        vault.object_mtime_unix("../outside"),
        Err(VaultError::Malformed(_))
    ));
    std::fs::write(&log, format!("{}\n", file.display())).expect("log");
}
