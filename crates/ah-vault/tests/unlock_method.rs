// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `--unlock <method>` vocabulary (`ah_vault::unlock::UnlockMethod`,
//! `specs/Platform-Login-and-Credential-Sync.md` § Unlock Paths): every
//! documented spelling parses, case-insensitively, to its method, the
//! canonical kebab-case spelling round-trips, and anything else is refused
//! with the list of valid methods.

use std::path::PathBuf;

use ah_vault::{UnlockMethod, VaultError};

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-unlock-method-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn every_documented_spelling_parses_to_its_method() {
    let log = log_file("every_documented_spelling_parses_to_its_method");
    let cases = [
        ("auto", UnlockMethod::Auto),
        ("password", UnlockMethod::Password),
        ("passphrase", UnlockMethod::Password),
        ("os-keychain", UnlockMethod::OsKeychain),
        ("os-keystore", UnlockMethod::OsKeychain),
        ("keychain", UnlockMethod::OsKeychain),
        ("keyring", UnlockMethod::OsKeychain),
        ("tpm", UnlockMethod::Tpm),
        ("passkey", UnlockMethod::Passkey),
        ("webauthn", UnlockMethod::Passkey),
        ("prf", UnlockMethod::Passkey),
    ];
    let mut record = String::new();
    for (spelling, method) in cases {
        assert_eq!(UnlockMethod::parse(spelling).expect(spelling), method);
        // The CLI spelling is case-insensitive.
        let upper = spelling.to_ascii_uppercase();
        assert_eq!(UnlockMethod::parse(&upper).expect(&upper), method);
        record.push_str(&format!("{spelling} -> {}\n", method.as_str()));
    }
    // The canonical spelling of each method parses back to it.
    for method in [
        UnlockMethod::Auto,
        UnlockMethod::Password,
        UnlockMethod::OsKeychain,
        UnlockMethod::Tpm,
        UnlockMethod::Passkey,
    ] {
        assert_eq!(
            UnlockMethod::parse(method.as_str()).expect("canonical"),
            method
        );
    }
    std::fs::write(&log, record).expect("log");
}

#[test]
fn an_unknown_method_is_refused_with_the_valid_ones() {
    let log = log_file("an_unknown_method_is_refused_with_the_valid_ones");
    for spelling in ["", "pass key", "fido", "touch-id", "passkeys"] {
        match UnlockMethod::parse(spelling) {
            Err(VaultError::Malformed(message)) => {
                assert!(message.contains("passkey"), "{spelling:?}: {message}");
            }
            other => panic!("{spelling:?} must be refused, got {other:?}"),
        }
    }
    std::fs::write(&log, "unknown methods refused\n").expect("log");
}
