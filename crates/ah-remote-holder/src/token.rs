// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hardware-token (FIDO2 PRF) unwrap of an archive's private key, requiring a
//! touch per search session.
//!
//! `specs/Sensitive-Data-Sources.md` § "Remote key holders": an archive's
//! private key is wrapped under a key the hardware token derives through the
//! FIDO2 `prf` extension, and a user **touch** is required once per search
//! session. The WebAuthn `prf` extension yields its output only as part of an
//! assertion that the authenticator gates on a user gesture, so:
//!
//! * [`Fido2Authenticator::assert_prf`] models one assertion: it requires user
//!   presence (a touch) and returns the 32-byte PRF output for a salt. It is the
//!   seam a real CTAP2 authenticator sits behind.
//! * [`SearchSession::begin`] performs exactly **one** assertion (one touch) and
//!   caches the PRF-derived unwrap key for the life of the session;
//!   [`SearchSession::unwrap_archive_key`] then unwraps as many of that
//!   archive's entry keys as the session needs **without** a further touch. A
//!   new search session begins with a fresh assertion, so a new session requires
//!   a new touch.
//!
//! The real FIDO2/CTAP2 transport and the real `prf` extension are outstanding
//! (CI has no token); this module is the platform-neutral contract and the
//! `Fido2Authenticator` seam a real authenticator and a test mock both
//! implement.

use crate::error::{HolderError, Result};
use ah_vault_crypto::aead::{DEFAULT_ALG, open, seal};
use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};

/// Length of a FIDO2 PRF salt (the WebAuthn `prf` extension uses a 32-byte
/// salt input).
pub const PRF_SALT_LEN: usize = 32;

/// A FIDO2 authenticator that can evaluate the `prf` extension. Each call is
/// one assertion and requires a user gesture (a touch); it fails with
/// [`HolderError::NoUserPresence`] if the user is not present.
pub trait Fido2Authenticator {
    /// Perform one assertion over `salt` and return the 32-byte PRF output.
    /// Requires a fresh touch.
    fn assert_prf(&self, salt: &[u8; PRF_SALT_LEN]) -> Result<[u8; 32]>;
}

/// Wrap an archive's private key under a PRF-derived `unwrap_key` with the
/// key-committing AEAD, binding `aad`. The inverse of
/// [`SearchSession::unwrap_archive_key`]; used to set up the at-rest wrapped key.
pub fn wrap_archive_key(
    unwrap_key: &SymmetricKey,
    archive_key: &SymmetricKey,
    aad: &[u8],
) -> Result<Vec<u8>> {
    Ok(seal(DEFAULT_ALG, unwrap_key, archive_key.as_bytes(), aad)?)
}

/// A search session: one hardware-token touch obtained at [`SearchSession::begin`]
/// gates every unwrap done through it. The cached unwrap key zeroizes when the
/// session is dropped.
pub struct SearchSession {
    /// The PRF-derived unwrap key, cached for the session. Zeroizes on drop
    /// (`SymmetricKey` is `ZeroizeOnDrop`).
    unwrap_key: SymmetricKey,
}

impl SearchSession {
    /// Begin a session by performing one assertion (one touch) for `salt` and
    /// caching the PRF-derived unwrap key. Fails if the user is not present.
    pub fn begin(token: &dyn Fido2Authenticator, salt: &[u8; PRF_SALT_LEN]) -> Result<Self> {
        let prf = token.assert_prf(salt)?;
        Ok(Self {
            unwrap_key: SymmetricKey::from_bytes(prf),
        })
    }

    /// Unwrap an archive private key wrapped by [`wrap_archive_key`], using the
    /// session's cached unwrap key. No further touch is required within the
    /// session. Fails closed if the wrapped blob was produced under a different
    /// PRF output (wrong token, wrong salt) or tampered.
    pub fn unwrap_archive_key(&self, wrapped: &[u8], aad: &[u8]) -> Result<SymmetricKey> {
        let bytes = open(&self.unwrap_key, wrapped, aad)?;
        if bytes.len() != KEY_LEN {
            return Err(ah_vault_crypto::CryptoError::MalformedInput(
                "unwrapped archive key has the wrong length",
            )
            .into());
        }
        let mut arr = [0u8; KEY_LEN];
        arr.copy_from_slice(&bytes);
        Ok(SymmetricKey::from_bytes(arr))
    }
}

/// A convenience so a caller can tell a presence failure from other errors
/// without matching the error variant inline.
pub fn is_no_presence(err: &HolderError) -> bool {
    matches!(err, HolderError::NoUserPresence(_))
}
