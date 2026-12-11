// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AES-256-GCM token cipher.
//!
//! [`TokenCipher`] is the server's master **K**ey **E**ncryption **K**ey
//! (KEK).  It wraps and unwraps short secrets (per-tenant DEKs and, in
//! single-tenant deployments where envelope encryption is bypassed, raw
//! bot tokens) under a 32-byte master key loaded from a file on disk.
//!
//! # Key file convention
//!
//! `TokenCipher::load_from_file` accepts **either**:
//!
//! - exactly **32 raw bytes** (binary), or
//! - exactly **64 ASCII hex characters** (case-insensitive, optional
//!   trailing newline).
//!
//! Pick one when provisioning the deployment.  Leading/trailing ASCII
//! whitespace is stripped before length-checking the hex form.  Anything
//! else returns [`BotManagerError::MasterKey`] at startup.
//!
//! # Envelope format
//!
//! Every wrap operation generates a fresh 96-bit nonce via `OsRng`.  The
//! returned [`WrappedSecret`] carries the nonce alongside the ciphertext
//! (which in AES-GCM is `plaintext.len() + 16 bytes` of authentication
//! tag appended).  Persistence-layer callers store the nonce and
//! ciphertext as separate `BLOB` columns; this keeps the schema free of
//! any cipher-specific serialization concern.

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, OsRng, rand_core::RngCore},
};
use std::path::Path;
use zeroize::Zeroizing;

use crate::error::{BotManagerError, BotManagerResult};

/// AES-256-GCM key length in bytes.
pub const KEY_LEN: usize = 32;
/// AES-GCM nonce length in bytes (96 bits).
pub const NONCE_LEN: usize = 12;

/// One AES-GCM wrap result: random nonce + ciphertext-with-tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrappedSecret {
    /// The fresh 96-bit nonce used for this wrap.
    pub nonce: Vec<u8>,
    /// Ciphertext including the 16-byte authentication tag appended at the
    /// end by `aes-gcm`.
    pub ciphertext: Vec<u8>,
}

impl WrappedSecret {
    /// Construct a [`WrappedSecret`] from raw bytes.  Used by storage layers
    /// that load the nonce and ciphertext from separate columns.
    pub fn new(nonce: Vec<u8>, ciphertext: Vec<u8>) -> Self {
        Self { nonce, ciphertext }
    }
}

/// AES-256-GCM key-encryption helper.
///
/// `Clone` is intentionally not derived — the raw key is zeroized on drop
/// and the cipher instance is meant to be wrapped in `Arc` at the
/// application layer.
pub struct TokenCipher {
    cipher: Aes256Gcm,
    /// Plaintext copy retained for `rotate`-style operations that need to
    /// re-construct fresh `TokenCipher` instances under a new key.
    /// Wrapped in `Zeroizing` so it never lingers in deallocated memory.
    key_material: Zeroizing<[u8; KEY_LEN]>,
}

impl std::fmt::Debug for TokenCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the key material — only the type name and key length.
        f.debug_struct("TokenCipher").field("key_len", &KEY_LEN).finish()
    }
}

impl TokenCipher {
    /// Build a [`TokenCipher`] from raw key bytes.  Length must be exactly
    /// [`KEY_LEN`] (32 bytes).
    pub fn from_key_bytes(key: &[u8]) -> BotManagerResult<Self> {
        if key.len() != KEY_LEN {
            return Err(BotManagerError::MasterKey(format!(
                "master key must be exactly {KEY_LEN} bytes, got {}",
                key.len()
            )));
        }
        let cipher = Aes256Gcm::new_from_slice(key)
            .map_err(|_| BotManagerError::MasterKey("AES-GCM key init failed".to_string()))?;
        let mut key_material = Zeroizing::new([0u8; KEY_LEN]);
        key_material.copy_from_slice(key);
        Ok(Self {
            cipher,
            key_material,
        })
    }

    /// Load a [`TokenCipher`] from a file path, accepting either 32 raw
    /// bytes or 64 ASCII hex characters (with optional trailing newline).
    ///
    /// See module-level docs for the convention.
    pub fn load_from_file(path: &Path) -> BotManagerResult<Self> {
        let raw = std::fs::read(path)?;
        Self::from_file_contents(&raw)
    }

    /// Parse master key bytes the same way [`Self::load_from_file`] does,
    /// from a buffer the caller already has in memory.
    pub fn from_file_contents(raw: &[u8]) -> BotManagerResult<Self> {
        // Raw 32 bytes — accept verbatim.
        if raw.len() == KEY_LEN {
            return Self::from_key_bytes(raw);
        }

        // Otherwise interpret the buffer as ASCII hex with optional
        // leading/trailing whitespace.  Reject anything that isn't valid
        // 64-hex-char output.
        let trimmed = std::str::from_utf8(raw)
            .map_err(|_| {
                BotManagerError::MasterKey(
                    "master key file is neither 32 raw bytes nor valid UTF-8 hex".to_string(),
                )
            })?
            .trim();

        if trimmed.len() != 2 * KEY_LEN {
            return Err(BotManagerError::MasterKey(format!(
                "master key file must contain either 32 raw bytes or 64 hex chars; got {} chars",
                trimmed.len()
            )));
        }

        let bytes = hex::decode(trimmed).map_err(|e| {
            BotManagerError::MasterKey(format!("invalid hex in master key file: {e}"))
        })?;
        Self::from_key_bytes(&bytes)
    }

    /// Generate a fresh random 32-byte key and return a [`TokenCipher`]
    /// built from it.  Useful for tests and for rotation flows that mint
    /// the new key in-process.
    pub fn generate() -> Self {
        let mut key = Zeroizing::new([0u8; KEY_LEN]);
        OsRng.fill_bytes(&mut *key);
        // Safe to unwrap: `key.len() == KEY_LEN` by construction.
        Self::from_key_bytes(&*key).expect("generate: fresh key must be valid")
    }

    /// AES-GCM-encrypt `plaintext` under the master key.  A fresh random
    /// 96-bit nonce is generated for every call.
    pub fn wrap(&self, plaintext: &[u8]) -> BotManagerResult<WrappedSecret> {
        let mut nonce_bytes = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = self
            .cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| BotManagerError::other("AES-GCM encrypt failed"))?;
        Ok(WrappedSecret {
            nonce: nonce_bytes.to_vec(),
            ciphertext,
        })
    }

    /// AES-GCM-decrypt and authenticate a [`WrappedSecret`].  Returns
    /// [`BotManagerError::AuthFailure`] if the ciphertext or tag has been
    /// tampered with, or the wrong key was used.
    pub fn unwrap(&self, wrapped: &WrappedSecret) -> BotManagerResult<Vec<u8>> {
        if wrapped.nonce.len() != NONCE_LEN {
            return Err(BotManagerError::other(format!(
                "wrapped secret has bad nonce length: {} (expected {NONCE_LEN})",
                wrapped.nonce.len()
            )));
        }
        let nonce = Nonce::from_slice(&wrapped.nonce);
        self.cipher
            .decrypt(nonce, wrapped.ciphertext.as_slice())
            .map_err(|_| BotManagerError::AuthFailure)
    }

    /// Build a new [`TokenCipher`] holding `new_key` and return it.
    ///
    /// Callers responsible for re-wrapping all data encrypted under the
    /// previous instance.  The "old cipher" parameter is consumed (and
    /// dropped, zeroizing its key) but its raw key bytes are not exposed.
    ///
    /// This is the master-KEK rotation seam: the deployment swaps in a new
    /// key file, calls `rotate`, then iterates over `tenant_data_keys` and
    /// re-wraps every per-tenant DEK under the returned cipher.  The
    /// per-tenant DEK re-wrap logic lives in [`crate::TenantDataKeyManager`].
    pub fn rotate(old_cipher: Self, new_key: &[u8]) -> BotManagerResult<Self> {
        // The `old_cipher` argument is consumed deliberately: by the time
        // `rotate` returns, callers must use the new instance.  Drop runs
        // the `Zeroizing` destructor on the old key material.
        drop(old_cipher);
        Self::from_key_bytes(new_key)
    }

    /// Raw key material — exposed only for tests that need to round-trip
    /// the master key through a file.  Hidden from docs to discourage
    /// accidental persistence outside the dedicated cipher constructors.
    #[doc(hidden)]
    pub fn key_bytes_for_test(&self) -> &[u8] {
        &*self.key_material
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `token_cipher_round_trip` — AES-GCM wrap then unwrap returns the
    /// plaintext; tampering with the ciphertext or tag returns an auth-
    /// failure error.
    #[test]
    fn token_cipher_round_trip() {
        let cipher = TokenCipher::generate();
        let plaintext = b"bot-token-1234567890abcdef".to_vec();

        let wrapped = cipher.wrap(&plaintext).expect("wrap");
        assert_eq!(wrapped.nonce.len(), NONCE_LEN);
        assert_ne!(
            wrapped.ciphertext, plaintext,
            "ciphertext must differ from plaintext"
        );

        let recovered = cipher.unwrap(&wrapped).expect("unwrap");
        assert_eq!(recovered, plaintext, "round-trip must preserve plaintext");

        // Tamper with the ciphertext — AES-GCM authentication must reject.
        let mut tampered_ct = wrapped.clone();
        tampered_ct.ciphertext[0] ^= 0x01;
        let result = cipher.unwrap(&tampered_ct);
        assert!(
            matches!(result, Err(BotManagerError::AuthFailure)),
            "tampered ciphertext must produce AuthFailure, got {result:?}"
        );

        // Tamper with the tag (last byte of `ciphertext`) — also rejected.
        let mut tampered_tag = wrapped.clone();
        let last = tampered_tag.ciphertext.len() - 1;
        tampered_tag.ciphertext[last] ^= 0x01;
        let result = cipher.unwrap(&tampered_tag);
        assert!(
            matches!(result, Err(BotManagerError::AuthFailure)),
            "tampered tag must produce AuthFailure, got {result:?}"
        );

        // Tamper with the nonce — also rejected.
        let mut tampered_nonce = wrapped;
        tampered_nonce.nonce[0] ^= 0x01;
        let result = cipher.unwrap(&tampered_nonce);
        assert!(
            matches!(result, Err(BotManagerError::AuthFailure)),
            "tampered nonce must produce AuthFailure, got {result:?}"
        );
    }

    /// `token_cipher_rotation` — `rotate()` with an old key re-wraps an
    /// existing secret and the new wrapper unwraps correctly.
    #[test]
    fn token_cipher_rotation() {
        let old_key = [0x11u8; KEY_LEN];
        let old_cipher = TokenCipher::from_key_bytes(&old_key).expect("old cipher");
        let plaintext = b"team-A-bot-token".to_vec();
        let wrapped_under_old = old_cipher.wrap(&plaintext).expect("wrap under old");

        // Rotate to a new master key.
        let new_key = [0x22u8; KEY_LEN];
        let new_cipher = TokenCipher::rotate(old_cipher, &new_key).expect("rotate");

        // Rebuild an `old_cipher` for the migration step (mirrors what a
        // real rotation runbook would do: keep the old key around until
        // all secrets have been re-wrapped).
        let old_cipher_again = TokenCipher::from_key_bytes(&old_key).expect("old cipher");
        let recovered = old_cipher_again.unwrap(&wrapped_under_old).expect("unwrap old");
        let wrapped_under_new = new_cipher.wrap(&recovered).expect("rewrap under new");

        // The freshly-wrapped secret unwraps under the new cipher.
        let final_plain = new_cipher.unwrap(&wrapped_under_new).expect("unwrap new");
        assert_eq!(final_plain, plaintext);

        // And cross-key decryption is rejected (defence in depth).
        let cross_result = new_cipher.unwrap(&wrapped_under_old);
        assert!(
            matches!(cross_result, Err(BotManagerError::AuthFailure)),
            "decrypting an old-key wrapper under the new cipher must fail; got {cross_result:?}"
        );
    }

    #[test]
    fn from_file_contents_accepts_raw_32_bytes() {
        let key = [0x33u8; KEY_LEN];
        let cipher = TokenCipher::from_file_contents(&key).expect("raw bytes");
        let pt = b"hi".to_vec();
        let wrapped = cipher.wrap(&pt).unwrap();
        assert_eq!(cipher.unwrap(&wrapped).unwrap(), pt);
    }

    #[test]
    fn from_file_contents_accepts_hex_with_newline() {
        let key = [0x44u8; KEY_LEN];
        let mut hex_with_nl = hex::encode(key).into_bytes();
        hex_with_nl.push(b'\n');
        let cipher = TokenCipher::from_file_contents(&hex_with_nl).expect("hex bytes");
        assert_eq!(cipher.key_bytes_for_test(), &key);
    }

    #[test]
    fn from_file_contents_rejects_wrong_length() {
        let too_short = [0u8; 16];
        let err = TokenCipher::from_file_contents(&too_short).unwrap_err();
        assert!(matches!(err, BotManagerError::MasterKey(_)));
    }

    #[test]
    fn from_file_contents_rejects_garbage_hex() {
        let bad = "zzzz".repeat(16); // 64 chars, all invalid hex
        let err = TokenCipher::from_file_contents(bad.as_bytes()).unwrap_err();
        assert!(matches!(err, BotManagerError::MasterKey(_)));
    }

    /// `TokenCipher`'s `Debug` output identifies the cipher but never
    /// renders the key material, so a cipher reached through `{:?}` in a
    /// log line does not leak the master key.
    #[test]
    fn debug_output_identifies_the_cipher_without_the_key() {
        let cipher = TokenCipher::from_key_bytes(&[0xA5; KEY_LEN]).expect("cipher");
        let rendered = format!("{cipher:?}");
        assert!(rendered.starts_with("TokenCipher"), "{rendered:?}");
        assert!(
            !rendered.to_ascii_lowercase().contains("a5") && !rendered.contains("165"),
            "Debug must not render the key bytes: {rendered:?}"
        );
    }
}
