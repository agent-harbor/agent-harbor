// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How a keystore failure is classified (`ah_vault::keystore_prompt`): the
//! macOS Security-framework statuses that mean "the keystore refused to
//! release an item" map to their refusals, whichever store error carries
//! them, and nothing else does. The statuses are written out as Apple
//! documents them, not taken from the crate's constants, so a wrong constant
//! fails here.
//!
//! The classification runs on every host: test doubles report a status with
//! `OsStatusError`, as the module documents.

use std::path::PathBuf;

use ah_vault::keystore_prompt::{KeystoreRefusal, OsStatusError, keystore_refusal};

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-keystore-status-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn platform_failure(status: i32) -> keyring_core::Error {
    keyring_core::Error::PlatformFailure(Box::new(OsStatusError(status)))
}

#[test]
fn apple_refusal_statuses_classify_as_their_refusals() {
    let log = log_file("apple_refusal_statuses_classify_as_their_refusals");
    // errSecInteractionNotAllowed, errSecAuthFailed, errSecUserCanceled.
    let documented = [
        (-25308, KeystoreRefusal::InteractionNotAllowed),
        (-25293, KeystoreRefusal::AuthFailed),
        (-128, KeystoreRefusal::UserCanceled),
    ];
    for (status, refusal) in documented {
        assert_eq!(
            keystore_refusal(&platform_failure(status)),
            Some(refusal),
            "status {status}"
        );
        let no_access = keyring_core::Error::NoStorageAccess(Box::new(OsStatusError(status)));
        assert_eq!(
            keystore_refusal(&no_access),
            Some(refusal),
            "status {status}"
        );
    }

    // Any other status, a sign-flipped one among them, is not a refusal.
    for status in [0, -1, 128, 25293, 25308, -25300] {
        assert_eq!(
            keystore_refusal(&platform_failure(status)),
            None,
            "status {status}"
        );
    }
    // Nor is an error without a status, or one of another kind.
    let plain = keyring_core::Error::PlatformFailure(Box::new(std::io::Error::other("fake")));
    assert_eq!(keystore_refusal(&plain), None);
    assert_eq!(keystore_refusal(&keyring_core::Error::NoEntry), None);
    std::fs::write(&log, format!("{documented:?}\n")).expect("log");
}
