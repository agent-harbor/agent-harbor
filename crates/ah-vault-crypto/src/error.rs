// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the vault crypto layer.
//!
//! Every fallible operation returns [`CryptoError`]; no function in this crate
//! panics, unwraps, or expects on attacker-influenced input. Error variants are
//! deliberately coarse so that a caller cannot use them as a decryption oracle
//! (e.g. a tampered AEAD tag and a failed commitment check both surface as a
//! generic decryption failure rather than revealing *which* check failed first).

use thiserror::Error;

/// The result type used throughout this crate.
pub type Result<T> = core::result::Result<T, CryptoError>;

/// Errors produced by the vault crypto primitives.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CryptoError {
    /// Authenticated decryption failed: a bad key, tampered ciphertext, tampered
    /// associated data, or a failed key-commitment check. Deliberately opaque.
    #[error("decryption failed (authentication, commitment, or integrity check failed)")]
    Decryption,

    /// A signature did not verify against the provided public key / message.
    #[error("signature verification failed")]
    SignatureVerification,

    /// The ciphertext header / blob could not be parsed (truncated or malformed).
    #[error("malformed ciphertext or blob: {0}")]
    MalformedInput(&'static str),

    /// A vault object in format 1, whose associated data binds none of its
    /// vault id, object id, version or tombstone flag, reached an operation
    /// that needs format 2 (`specs/Platform-Login-and-Credential-Sync.md`
    /// § "Object binding"), and opened under the KEK with the format-1
    /// associated data. A device that has not migrated the vault reads it as
    /// format 1; one that has refuses it as a format downgrade. The format byte
    /// is public, so this reveals nothing secret.
    #[error(
        "vault object is in format 1, which binds no vault id, object id, version or tombstone flag"
    )]
    LegacyFormat,

    /// A vault object in format 1 reached the migration of a vault that the
    /// device has migrated to format 2, or treats as migrated: its format
    /// marker says the step completed
    /// ([`crate::vault_format::MarkerVerdict::Migrated`]), or fails closed
    /// ([`crate::vault_format::MarkerVerdict::Missing`],
    /// [`crate::vault_format::MarkerVerdict::Invalid`]). It was neither opened
    /// nor re-sealed: outside the running step, a format-1 object is refused
    /// and alerted, and only an explicit adoption
    /// ([`crate::envelope::adopt_object`]) takes one over.
    #[error(
        "vault object is in format 1, but this device has migrated its vault to format 2 or treats it as migrated"
    )]
    FormatDowngrade,

    /// An unknown or unsupported algorithm id appeared in a header.
    #[error("unsupported algorithm id: {0}")]
    UnsupportedAlgorithm(u8),

    /// Key derivation failed (e.g. Argon2id rejected the parameters).
    #[error("key derivation failed: {0}")]
    KeyDerivation(&'static str),

    /// Shamir split/combine failed (bad threshold, duplicate/short shares, …).
    #[error("secret sharing failed: {0}")]
    SecretSharing(&'static str),

    /// A supplied parameter was out of range or invalid.
    #[error("invalid parameter: {0}")]
    InvalidParameter(&'static str),
}
