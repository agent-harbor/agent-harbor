// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-memory session unlock cache for the vault.
//!
//! Mirrors the per-account passphrase/key cache pattern in
//! `ah-credentials::crypto::KeyCache` (bounded TTL, sliding refresh on access,
//! explicit purge), but caches the *unlocked* [`UnlockedVault`] — the UMK and
//! identity keypairs — rather than a derived per-account key. There is one
//! logical UMK per user, so this is a single-slot cache rather than a keyed map.
//!
//! [`SessionCache::lock`] is the explicit, zeroizing logout: it drops the cached
//! [`UnlockedVault`], whose [`ah_vault_crypto::SymmetricKey`] UMK and dalek-backed
//! private keys all zeroize on drop. Expiry past the TTL has the same effect.

use crate::umk::UnlockedVault;
use std::time::{Duration, Instant};

/// Default session TTL: 15 minutes, matching `ah-credentials`'
/// `DEFAULT_CACHE_TTL` so the two caches behave consistently.
pub const DEFAULT_SESSION_TTL: Duration = Duration::from_secs(15 * 60);

/// A single-slot, TTL-bounded cache of the unlocked vault.
///
/// Holding the [`UnlockedVault`] keeps the UMK + identity keys in memory; on
/// expiry or [`lock`](SessionCache::lock) the value is dropped and its secret
/// bytes are zeroized.
#[derive(Debug, Default)]
pub struct SessionCache {
    entry: Option<Entry>,
    ttl: Duration,
}

#[derive(Debug)]
struct Entry {
    unlocked: UnlockedVault,
    expires_at: Instant,
}

impl SessionCache {
    /// Create a cache with the default 15-minute TTL.
    pub fn new() -> Self {
        Self {
            entry: None,
            ttl: DEFAULT_SESSION_TTL,
        }
    }

    /// Create a cache with a custom TTL (useful for tests / short-lived shells).
    pub fn with_ttl(ttl: Duration) -> Self {
        Self { entry: None, ttl }
    }

    /// The configured TTL.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Store a freshly unlocked vault, (re)starting the TTL window.
    pub fn store(&mut self, unlocked: UnlockedVault) {
        self.entry = Some(Entry {
            unlocked,
            expires_at: Instant::now() + self.ttl,
        });
    }

    /// Borrow the unlocked vault if present and unexpired, sliding the TTL
    /// forward on a hit (matching `KeyCache::get_key`'s refresh-on-access). An
    /// expired entry is evicted (and zeroized) and `None` is returned.
    pub fn get(&mut self) -> Option<&UnlockedVault> {
        let expired = matches!(&self.entry, Some(e) if Instant::now() > e.expires_at);
        if expired {
            self.lock();
            return None;
        }
        let ttl = self.ttl;
        if let Some(e) = self.entry.as_mut() {
            e.expires_at = Instant::now() + ttl;
            Some(&e.unlocked)
        } else {
            None
        }
    }

    /// Whether an unexpired session is currently cached. Non-mutating: does not
    /// slide the TTL.
    pub fn is_unlocked(&self) -> bool {
        matches!(&self.entry, Some(e) if Instant::now() <= e.expires_at)
    }

    /// Explicitly lock the session: drop and zeroize the cached UMK + keys.
    pub fn lock(&mut self) {
        // Dropping the Entry drops the UnlockedVault, zeroizing the UMK
        // (SymmetricKey is ZeroizeOnDrop) and the dalek private keys.
        self.entry = None;
    }
}
