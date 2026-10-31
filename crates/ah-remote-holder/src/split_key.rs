// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Split read keys: one share local and app-bound, one on the holder.
//!
//! `specs/Sensitive-Data-Sources.md` § "Remote key holders": an archive's read
//! key is split so neither the local device nor the holder can open the archive
//! alone; both shares together reconstruct the key. We use the landed Shamir
//! Secret Sharing over GF(256) ([`ah_vault_crypto::shamir`]) with a 2-of-2
//! threshold, which is information-theoretically secret below the threshold —
//! one share reveals *nothing* about the key.
//!
//! The archive entry itself is sealed under the reconstructed read key with the
//! landed key-committing AEAD ([`ah_vault_crypto::aead`]), so an attempt to open
//! it with a key reconstructed from a single share fails closed (wrong key → the
//! AEAD and its commitment tag both reject).

use crate::error::Result;
use ah_vault_crypto::aead::{DEFAULT_ALG, open, seal};
use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};
use ah_vault_crypto::shamir::{self, Share};

/// A read key split into a local, app-bound share and a holder share. Each is
/// the serialized Shamir share (`x || y...`).
pub struct SplitReadKey {
    /// The share kept on the local device (app-bound in production).
    pub local_share: Vec<u8>,
    /// The share held by the remote holder.
    pub holder_share: Vec<u8>,
}

/// Split `key` into a local share and a holder share with a 2-of-2 threshold.
pub fn split_read_key(key: &SymmetricKey) -> Result<SplitReadKey> {
    let shares = shamir::split(key.as_bytes(), 2, 2)?;
    // `split` yields exactly `n == 2` shares with distinct x-coordinates.
    let mut it = shares.into_iter();
    let local = it.next().expect("2-of-2 split yields two shares");
    let holder = it.next().expect("2-of-2 split yields two shares");
    Ok(SplitReadKey {
        local_share: local.to_bytes(),
        holder_share: holder.to_bytes(),
    })
}

/// Reconstruct a read key from a set of serialized shares. With a single
/// 2-of-2 share this returns a *wrong* key (Shamir interpolation through one
/// point of a degree-1 polynomial), which the AEAD then rejects; only both
/// shares reconstruct the true key.
pub fn reconstruct(shares: &[&[u8]]) -> Result<SymmetricKey> {
    let parsed: Result<Vec<Share>> = shares
        .iter()
        .map(|bytes| Share::from_bytes(bytes).map_err(Into::into))
        .collect();
    let secret = shamir::combine(&parsed?)?;
    let mut bytes = [0u8; KEY_LEN];
    if secret.len() != KEY_LEN {
        return Err(ah_vault_crypto::CryptoError::MalformedInput(
            "reconstructed read key has the wrong length",
        )
        .into());
    }
    bytes.copy_from_slice(&secret);
    Ok(SymmetricKey::from_bytes(bytes))
}

/// Seal an archive entry: mint a fresh read key, seal `plaintext` under it with
/// `aad`, split the read key 2-of-2, and return the two shares and the sealed
/// bytes. The read key is dropped here; only the two shares together recover it.
pub fn seal_entry_with_split_key(plaintext: &[u8], aad: &[u8]) -> Result<(SplitReadKey, Vec<u8>)> {
    let read_key = SymmetricKey::generate();
    let sealed = seal(DEFAULT_ALG, &read_key, plaintext, aad)?;
    let split = split_read_key(&read_key)?;
    Ok((split, sealed))
}

/// Open an archive entry sealed by [`seal_entry_with_split_key`] from a set of
/// shares and the same `aad`. Succeeds only when `shares` reconstructs the true
/// read key (both shares of a 2-of-2 split); any single share yields a wrong
/// key and the AEAD rejects it.
pub fn open_entry_with_shares(shares: &[&[u8]], sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let read_key = reconstruct(shares)?;
    Ok(open(&read_key, sealed, aad)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_shares_reconstruct_and_open() {
        let (split, sealed) = seal_entry_with_split_key(b"an archive entry body", b"aad").unwrap();
        let opened = open_entry_with_shares(
            &[split.local_share.as_slice(), split.holder_share.as_slice()],
            &sealed,
            b"aad",
        )
        .unwrap();
        assert_eq!(opened, b"an archive entry body");
    }
}
