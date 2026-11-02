// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Errors for the remote key holder.

use thiserror::Error;

/// The result type used throughout this crate.
pub type Result<T> = core::result::Result<T, HolderError>;

/// Errors produced by the remote-holder pairing, protocol, split-key,
/// attestation and token machinery.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HolderError {
    /// A wire line could not be parsed (unknown verb, bad hex, wrong length).
    #[error("malformed protocol line: {0}")]
    Malformed(&'static str),

    /// The OS random source failed while minting a nonce or challenge.
    /// `getrandom::Error` does not implement [`std::error::Error`], so we
    /// capture its `Display` message rather than chain it as a source.
    #[error("random source failed: {0}")]
    Random(String),

    /// A cryptographic operation from the vault toolbox failed.
    #[error(transparent)]
    Crypto(#[from] ah_vault_crypto::CryptoError),

    /// The user did not confirm presence (no FIDO2 touch), so no unwrap key
    /// was produced.
    #[error("hardware-token user presence was not confirmed: {0}")]
    NoUserPresence(&'static str),
}

impl From<getrandom::Error> for HolderError {
    fn from(err: getrandom::Error) -> Self {
        HolderError::Random(err.to_string())
    }
}
