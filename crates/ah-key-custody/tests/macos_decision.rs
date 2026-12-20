// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS decision key store (`ah_key_custody::macos::decision`;
//! `specs/Interactive-Login-Requests.md` APR-AREQ12, piece 2): a Secure
//! Enclave key whose access control requires user presence, kept as the
//! enclave's wrapped blob in a `0600` file (provisional manager decision,
//! Note 1219).
//!
//! These run unattended on a Mac with a Secure Enclave: nothing here may
//! prompt. Signing is exercised with user interaction disallowed, which the
//! enclave must refuse; the prompted path is the spec's Observed check, run
//! with a person at the Mac.
//!
//! Run (macOS): `cargo nextest run -p ah-key-custody --test macos_decision`

#![cfg(target_os = "macos")]

use ah_key_custody::macos::decision::{Interaction, MacDecisionKeys};

fn store() -> (tempfile::TempDir, MacDecisionKeys) {
    let dir = tempfile::tempdir().expect("tempdir");
    let keys = MacDecisionKeys::new(&dir.path().join("decision-keys")).expect("store");
    (dir, keys)
}

/// A key is created once per name; its public half is an uncompressed SEC1
/// P-256 point; its file is the user's alone; deleting is idempotent.
///
/// @tag ah-key-custody approvals macos
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[test]
fn a_secure_enclave_key_is_created_once_and_its_public_half_is_sec1() {
    use std::os::unix::fs::PermissionsExt as _;
    let (dir, keys) = store();
    let public = keys.create("codetracer").expect("create");
    assert_eq!(public.len(), 65);
    assert_eq!(public[0], 0x04);
    p256::ecdsa::VerifyingKey::from_sec1_bytes(&public).expect("a P-256 point");

    let again = keys.create("codetracer");
    assert!(again.is_err(), "a name is created once");
    let file = dir.path().join("decision-keys").join("codetracer.se");
    let mode = std::fs::metadata(&file).expect("key file").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        keys.public_key("codetracer").expect("reload"),
        public,
        "the first key is kept and reloads from its file"
    );

    keys.delete("codetracer").expect("delete");
    assert!(keys.public_key("codetracer").is_err(), "deleted");
    keys.delete("codetracer").expect("deleting again is fine");
}

/// The key is held by the Secure Enclave, its private half cannot be
/// exported, and its access control requires user presence.
///
/// @tag ah-key-custody approvals macos
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[test]
fn the_key_is_enclave_held_not_exportable_and_presence_gated() {
    let (_dir, keys) = store();
    keys.create("codetracer").expect("create");
    let facts = keys.inspect("codetracer").expect("inspect");
    assert!(facts.secure_enclave, "{facts:?}");
    assert!(!facts.private_exportable, "{facts:?}");
    assert!(facts.requires_user_presence, "{facts:?}");
}

/// Without the person, nothing is signed: with user interaction disallowed
/// the enclave refuses, and the error names user presence.
///
/// @tag ah-key-custody approvals macos
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[test]
fn signing_without_a_person_is_refused() {
    let (_dir, keys) = store();
    keys.create("codetracer").expect("create");
    let refused = keys
        .sign_with(
            "codetracer",
            b"ah-approval-decision-v1\nreq\nchallenge\ndigest",
            "Approve approval request req for front-end codetracer",
            Interaction::NotAllowed,
        )
        .expect_err("no person, no signature");
    assert!(refused.to_string().contains("user presence"), "{refused}");
}

/// Each name reaches its own key, and a name that is not a plain front-end
/// name reaches no file.
///
/// @tag ah-key-custody approvals macos
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[test]
fn names_reach_only_their_own_key() {
    let (dir, keys) = store();
    let first = keys.create("codetracer").expect("create");
    let second = keys.create("editor").expect("create");
    assert_ne!(first, second);
    for bad in ["", "..", "../escape", "a/b", "naïve"] {
        assert!(keys.create(bad).is_err(), "{bad:?}");
    }
    let stray: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name != "decision-keys")
        .collect();
    assert!(stray.is_empty(), "{stray:?}");
}

/// A key file someone made looser is refused and not read; it can still be
/// deleted. A key directory made looser is refused when the store opens,
/// not tightened again (APR-AREQ14, owner-only key files, SEC-761).
///
/// @tag ah-key-custody approvals macos security
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_looser_key_file_or_directory_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;
    let (dir, keys) = store();
    let public = keys.create("codetracer").expect("create");
    // The vacuity guard: the owner-only file reloads.
    assert_eq!(keys.public_key("codetracer").expect("reload"), public);

    let keys_dir = dir.path().join("decision-keys");
    let file = keys_dir.join("codetracer.se");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let refused = keys.public_key("codetracer").expect_err("a looser key file");
    assert!(refused.to_string().contains("owner-only"), "{refused}");
    keys.delete("codetracer").expect("a looser key file can still be deleted");

    std::fs::set_permissions(&keys_dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let refused = MacDecisionKeys::new(&keys_dir).map(drop).expect_err("a looser key directory");
    assert!(refused.to_string().contains("owner-only"), "{refused}");
}
