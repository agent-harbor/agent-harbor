// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HKDF-SHA-256 helper with a *mandatory* domain-separation `info` string.
//!
//! All non-password key derivation in the vault uses HKDF-SHA-256 (RFC 5869)
//! with an explicit, per-purpose `info` label such as `"AH/vault/umk-wrap/v1"`
//! or `"AH/vault/commit/v1"`. Forcing the label through the function signature
//! makes it impossible to accidentally derive two different keys from the same
//! IKM without domain separation — a common source of cross-protocol key reuse
//! bugs.
//!
//! References:
//! - HKDF: <https://www.rfc-editor.org/info/rfc5869>

use crate::error::{CryptoError, Result};
use hkdf::Hkdf;
use sha2::Sha256;

/// Domain-separation label for the AEAD key-commitment tag derivation.
pub const INFO_COMMIT: &[u8] = b"AH/vault/commit/v1";
/// Domain-separation label for the X25519 sealed-box wrapping key.
pub const INFO_WRAP: &[u8] = b"AH/vault/wrap/v1";
/// Domain-separation label for the Argon2id 2SKD combine step.
pub const INFO_RUK: &[u8] = b"AH/vault/ruk/v1";
/// Domain-separation label for the single-secret history passphrase KEK
/// ([`crate::kdf::derive_passphrase_kek`], Sensitive Data Sources SDS4).
pub const INFO_HISTORY_KEK: &[u8] = b"AH/chat-history/passphrase-kek/v1";

/// Derive `OKM_LEN` bytes from `ikm` using HKDF-SHA-256 with the given `salt`
/// and the mandatory domain-separation `info` label.
///
/// `salt` may be empty (HKDF then uses an all-zero salt per RFC 5869), but
/// `info` must be a non-empty, purpose-specific label.
pub fn hkdf_sha256<const OKM_LEN: usize>(
    salt: &[u8],
    ikm: &[u8],
    info: &[u8],
) -> Result<[u8; OKM_LEN]> {
    if info.is_empty() {
        return Err(CryptoError::InvalidParameter(
            "HKDF info (domain-separation label) must not be empty",
        ));
    }
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut okm = [0u8; OKM_LEN];
    hk.expand(info, &mut okm)
        // expand only fails when OKM_LEN > 255*32; our callers use 32.
        .map_err(|_| CryptoError::KeyDerivation("HKDF expand length out of range"))?;
    Ok(okm)
}
