// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS20 deliverable 3 contract test: FIDO2 PRF hardware-token unwrap requiring
//! a touch per search session.
//!
//! This is not one of the three named acceptance tests; it proves the
//! platform-neutral touch-per-session contract that the real FIDO2/CTAP2
//! integration (outstanding) will sit behind.
//!
//! ## Mock justification ("Mocks must be justified")
//!
//! The only mock is [`MockToken`], the FIDO2 authenticator. It stands in for a
//! CTAP2 security key, which CI does not have. The mock models the two
//! properties that matter: (1) the `prf` output is produced only after a user
//! gesture (a touch) and fails if the user is not present, and (2) each
//! `assert_prf` call is one assertion, so counting calls counts touches. The
//! PRF output itself is a *real* HMAC-SHA256 of the salt under the credential's
//! secret (only the hardware/touch boundary is mocked, not the primitive), and
//! the archive-key wrap/unwrap it feeds is the real `ah_vault_crypto` AEAD.

use ah_remote_holder::error::{HolderError, Result};
use ah_remote_holder::token::{
    Fido2Authenticator, PRF_SALT_LEN, SearchSession, is_no_presence, wrap_archive_key,
};
use ah_vault_crypto::key::SymmetricKey;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::cell::Cell;

/// A mock FIDO2 authenticator (see the module header).
struct MockToken {
    /// The credential's PRF secret (a real key would live on the token).
    secret: [u8; 32],
    /// Whether the user is present to touch the token.
    present: bool,
    /// How many assertions (touches) have been performed.
    touches: Cell<u32>,
}

impl MockToken {
    fn new(present: bool) -> Self {
        Self {
            secret: [0x5Au8; 32],
            present,
            touches: Cell::new(0),
        }
    }

    fn touches(&self) -> u32 {
        self.touches.get()
    }

    /// The PRF output for `salt`, computed the way `assert_prf` does but
    /// WITHOUT a touch — used only by the test to set up the at-rest wrapped
    /// key the token would later derive.
    fn prf_for_setup(&self, salt: &[u8; PRF_SALT_LEN]) -> [u8; 32] {
        prf(&self.secret, salt)
    }
}

/// HMAC-SHA256(secret, salt), the mock's stand-in for the FIDO2 `prf` output.
fn prf(secret: &[u8; 32], salt: &[u8; PRF_SALT_LEN]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256>>::new_from_slice(secret).expect("HMAC key");
    mac.update(salt);
    mac.finalize().into_bytes().into()
}

impl Fido2Authenticator for MockToken {
    fn assert_prf(&self, salt: &[u8; PRF_SALT_LEN]) -> Result<[u8; 32]> {
        if !self.present {
            return Err(HolderError::NoUserPresence(
                "the user did not touch the token",
            ));
        }
        // One assertion == one touch.
        self.touches.set(self.touches.get() + 1);
        Ok(prf(&self.secret, salt))
    }
}

#[test]
fn touch_is_required_once_per_search_session() {
    let salt = [0x01u8; PRF_SALT_LEN];
    let aad = b"AH/archive/privkey/v1|fixture";

    // The archive's private key, wrapped at rest under the token's PRF output
    // for this salt (invented fixtures; never printed).
    let archive_key = SymmetricKey::generate();
    let token = MockToken::new(true);
    let unwrap_key = SymmetricKey::from_bytes(token.prf_for_setup(&salt));
    let wrapped = wrap_archive_key(&unwrap_key, &archive_key, aad).expect("wrap");

    // --- Session 1: one touch, many unwraps -------------------------------
    assert_eq!(token.touches(), 0);
    let session = SearchSession::begin(&token, &salt).expect("begin session 1");
    assert_eq!(
        token.touches(),
        1,
        "beginning a session takes exactly one touch"
    );

    let first = session.unwrap_archive_key(&wrapped, aad).expect("unwrap 1");
    let second = session.unwrap_archive_key(&wrapped, aad).expect("unwrap 2");
    assert_eq!(
        first.as_bytes(),
        archive_key.as_bytes(),
        "unwrap recovers the archive key"
    );
    assert_eq!(second.as_bytes(), archive_key.as_bytes());
    assert_eq!(
        token.touches(),
        1,
        "further unwraps within the session require no further touch"
    );
    drop(session);

    // --- Session 2: a new session requires a new touch --------------------
    let session2 = SearchSession::begin(&token, &salt).expect("begin session 2");
    assert_eq!(
        token.touches(),
        2,
        "a new search session requires a fresh touch"
    );
    assert_eq!(
        session2.unwrap_archive_key(&wrapped, aad).unwrap().as_bytes(),
        archive_key.as_bytes()
    );

    // --- Negative control (a): no presence, no session, no unwrap ---------
    let absent = MockToken::new(false);
    match SearchSession::begin(&absent, &salt) {
        Err(e) => assert!(is_no_presence(&e), "a session needs a touch to begin"),
        Ok(_) => panic!("a session must not begin without user presence"),
    }
    assert_eq!(
        absent.touches(),
        0,
        "a declined touch performs no assertion"
    );

    // --- Negative control (b): a session for a different salt derives a
    // different unwrap key, so it cannot open this archive's wrapped key -----
    let other_salt = [0x02u8; PRF_SALT_LEN];
    let wrong_session = SearchSession::begin(&token, &other_salt).expect("begin");
    assert!(
        wrong_session.unwrap_archive_key(&wrapped, aad).is_err(),
        "a session keyed to a different salt must not unwrap this archive key"
    );
}
