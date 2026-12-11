// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device enrollment request a host posted and has not joined with yet
//! (`vault/pending-enrollment.json`): saving and reading it back, and that
//! clearing it treats only an absent request as nothing to do.

use std::path::PathBuf;

use ah_vault::{
    PendingDeviceEnrollment, Vault, VaultError, generate_device, new_enrollment_request,
};

const PASSPHRASE: &str = "pending-enrollment-test-passphrase";

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-pending-enrollment-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn a_pending_request_is_cleared_and_only_its_absence_is_no_error() {
    let log = log_file("a_pending_request_is_cleared");
    let dir = tempfile::tempdir().expect("tempdir");
    let vault = Vault::open(dir.path().join("credentials"));
    vault.clear_pending_enrollment().expect("nothing pending is nothing to clear");
    assert!(vault.pending_enrollment().expect("read").is_none());

    let generated = generate_device();
    let request = new_enrollment_request(&generated, "device-b");
    let pending = PendingDeviceEnrollment::seal(
        &generated,
        &request,
        "https://relay.invalid",
        None,
        1_795_169_707_000,
        PASSPHRASE,
    )
    .expect("seal");
    vault.save_pending_enrollment(&pending).expect("save");
    let saved = vault.pending_enrollment().expect("read").expect("saved");
    assert_eq!(saved.request.id, generated.id);
    assert_eq!(saved.open(PASSPHRASE).expect("open").id, generated.id);

    vault.clear_pending_enrollment().expect("clear");
    assert!(vault.pending_enrollment().expect("read").is_none());
    assert!(!vault.pending_enrollment_path().exists());
    vault.clear_pending_enrollment().expect("clearing twice is fine");

    // Something that cannot be removed is an error, not "nothing pending".
    std::fs::create_dir_all(vault.pending_enrollment_path()).expect("fault");
    match vault.clear_pending_enrollment() {
        Err(VaultError::Io { path, .. }) => assert_eq!(path, vault.pending_enrollment_path()),
        other => panic!("expected an I/O error naming the path, got {other:?}"),
    }
    std::fs::write(&log, "cleared, and refused a directory\n").expect("log");
}
