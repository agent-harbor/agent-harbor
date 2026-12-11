// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `--unlock <method>` vocabulary (`ah_vault::unlock::UnlockMethod`,
//! `specs/Platform-Login-and-Credential-Sync.md` § Unlock Paths): every
//! documented spelling parses, case-insensitively, to its method, the
//! canonical kebab-case spelling round-trips, and anything else is refused
//! with the list of valid methods.

use std::path::PathBuf;

use ah_vault::{PrfDerivation, UnlockConfig, UnlockMethod, VaultError};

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

/// Only a passkey must be co-enrolled with a non-hardware fallback, and only
/// the passphrase is one (design §"Decryption Configuration": passkey-PRF is
/// never the only path). A set holding a passkey without the passphrase is
/// refused; every other set, the host-bound os-keychain and TPM alone
/// included, is allowed.
#[test]
fn only_a_passkey_must_be_co_enrolled_with_the_passphrase() {
    use UnlockMethod::{Auto, OsKeychain, Passkey, Password, Tpm};

    let log = log_file("only_a_passkey_must_be_co_enrolled_with_the_passphrase");
    let mut record = String::new();
    for method in [Auto, Password, OsKeychain, Tpm, Passkey] {
        assert_eq!(
            method.requires_fallback(),
            method == Passkey,
            "{method:?} requires a fallback"
        );
        assert_eq!(
            method.is_nonhardware_fallback(),
            method == Password,
            "{method:?} is a non-hardware fallback"
        );
    }
    for allowed in [
        &[][..],
        &[Password],
        &[OsKeychain],
        &[Tpm],
        &[OsKeychain, Tpm],
        &[Password, Passkey],
        &[Passkey, OsKeychain, Password],
    ] {
        UnlockConfig::check_coenrollment(allowed)
            .unwrap_or_else(|error| panic!("{allowed:?} must be allowed: {error}"));
        record.push_str(&format!("{allowed:?}: allowed\n"));
    }
    for refused in [&[Passkey][..], &[Passkey, OsKeychain, Tpm]] {
        match UnlockConfig::check_coenrollment(refused) {
            Err(VaultError::UnlockPolicy(reason)) => {
                assert!(reason.contains("passkey"), "{refused:?}: {reason}");
            }
            other => panic!("{refused:?} must be refused, got {other:?}"),
        }
        record.push_str(&format!("{refused:?}: refused\n"));
    }
    std::fs::write(&log, record).expect("log");
}

/// Each PRF derivation's label, which `unlock-method show` and the errors
/// print, is the spelling `unlock.json` stores it under; only the two-factor
/// derivation can back an operator-private claim, and an entry written
/// before the field existed reads as the single-factor one.
#[test]
fn each_prf_derivation_is_labelled_as_unlock_json_spells_it() {
    let log = log_file("each_prf_derivation_is_labelled_as_unlock_json_spells_it");
    let mut record = String::new();
    for (derivation, label, operator_private) in [
        (PrfDerivation::SingleFactorV1, "single-factor-v1", false),
        (PrfDerivation::TwoFactorV2, "two-factor-v2", true),
    ] {
        assert_eq!(derivation.as_str(), label);
        let stored = format!("\"{label}\"");
        assert_eq!(
            serde_json::to_string(&derivation).expect("serialize"),
            stored
        );
        assert_eq!(
            serde_json::from_str::<PrfDerivation>(&stored).expect("parse"),
            derivation
        );
        assert_eq!(
            derivation.is_operator_private(),
            operator_private,
            "{label}"
        );
        record.push_str(&format!("{label}\n"));
    }
    assert_eq!(PrfDerivation::default(), PrfDerivation::SingleFactorV1);
    std::fs::write(&log, record).expect("log");
}
