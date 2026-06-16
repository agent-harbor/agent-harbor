// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A 256-bit symmetric key that zeroizes its bytes on drop.
//!
//! Used for DEKs, KEKs, the UMK, the Root Unlock Key, and recovery keys. The
//! type deliberately does *not* implement `Clone`/`Copy` carelessly: it derives
//! `Zeroize`/`ZeroizeOnDrop` so the secret bytes are wiped from memory when the
//! value goes out of scope (defence-in-depth against memory-scraping).

use rand_core::{OsRng, RngCore};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Length of every symmetric key in this crate, in bytes (256 bits).
pub const KEY_LEN: usize = 32;

/// A 256-bit symmetric key. Bytes are zeroized on drop.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SymmetricKey {
    bytes: [u8; KEY_LEN],
}

impl SymmetricKey {
    /// Construct a key from raw bytes (e.g. a key just unwrapped).
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self { bytes }
    }

    /// Generate a fresh random 256-bit key from the OS CSPRNG.
    pub fn generate() -> Self {
        let mut bytes = [0u8; KEY_LEN];
        OsRng.fill_bytes(&mut bytes);
        Self { bytes }
    }

    /// Borrow the raw key bytes. Callers must not copy these into long-lived,
    /// non-zeroizing storage.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.bytes
    }
}

impl core::fmt::Debug for SymmetricKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Never print key material.
        f.debug_struct("SymmetricKey").finish_non_exhaustive()
    }
}
