// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error type for the authenticator services.

use thiserror::Error;

/// Errors returned by [`AuthenticatorService::satisfy`](crate::AuthenticatorService::satisfy)
/// and the provider constructors.
///
/// Error messages are deliberately free of any secret material (seed bytes,
/// derived codes, assertion signatures) so that propagating or logging an error
/// can never leak a factor.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AuthenticatorError {
    /// The provider does not advertise the challenge's [`FactorKind`](crate::FactorKind).
    #[error("provider cannot satisfy factor kind {requested:?} (capabilities: {available:?})")]
    UnsupportedFactor {
        /// The kind that was requested.
        requested: crate::FactorKind,
        /// The kinds this provider advertises.
        available: Vec<crate::FactorKind>,
    },

    /// No registered provider in the [`AuthenticatorRegistry`](crate::AuthenticatorRegistry)
    /// advertised the requested factor kind.
    #[error("no registered authenticator can satisfy factor kind {0:?}")]
    NoProvider(crate::FactorKind),

    /// The 2FA seed / passkey could not be found in the stricter-tier store.
    #[error("no 2FA secret enrolled for account {0}")]
    SecretNotFound(String),

    /// Decryption of a stored 2FA secret failed (wrong key, tamper, malformed).
    /// The underlying [`CryptoError`](ah_vault_crypto::CryptoError) message is
    /// carried but never contains plaintext.
    #[error("failed to decrypt 2FA secret")]
    Decrypt(#[from] ah_vault_crypto::CryptoError),

    /// The stored seed could not be decoded (e.g. invalid Base32).
    #[error("malformed 2FA seed encoding")]
    MalformedSeed,

    /// The human-attention bridge returned a response of the wrong shape, or no
    /// response at all.
    #[error("human-attention response was missing or malformed")]
    HumanResponse,

    /// The underlying notification router failed or the await timed out.
    #[error("human-attention bridge error: {0}")]
    Bridge(String),

    /// The WebAuthn authenticator (hardware or software double) failed to
    /// produce an assertion.
    #[error("webauthn assertion failed: {0}")]
    WebAuthn(String),

    /// The challenge was internally inconsistent (e.g. empty account id).
    #[error("invalid challenge: {0}")]
    InvalidChallenge(&'static str),
}
