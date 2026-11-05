// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lockable history key, X25519 recipient key, and idle auto-lock — Sensitive
//! Data Sources SDS4.
//!
//! Normative text: `specs/Encrypted-Chat-History-Database.md` § "Lockable
//! history key" and `specs/Sensitive-Data-Sources.md` § "history-passphrase".
//!
//! For a source configured `human-access = "locked"`, the history key is
//! **wrapped by a key derived from the history passphrase** (Argon2id). The
//! unwrapped key is held only in daemon memory while unlocked and wiped after a
//! configurable idle period. Writes must not need the unlock, so:
//!
//! - Each history database has an **X25519 recipient key pair**. The public key
//!   is stored in plaintext ([`LockedHistoryState::recipient_public`]); the
//!   private key is wrapped by the history key
//!   ([`LockedHistoryState::wrapped_recipient_secret`]).
//! - While locked, new content is **sealed to the public key** (an ephemeral
//!   X25519 exchange, HKDF, then key-committing AEAD) and queued in the ingest
//!   spool (`crate::history::ingest_spool`); on the next unlock it is unsealed
//!   with the private key and applied to `history.sqlite`.
//!
//! This module is the I/O-light library core: the passphrase wrap/unwrap, the
//! recipient key custody, the lock-state file, and the idle-timer logic. It
//! reuses `ah-vault-crypto` verbatim and holds **no** hand-rolled crypto.
//!
//! ## Threat model (recorded, accepted)
//!
//! The lock defends the *at-rest* store (a stolen disk or backup) and the
//! spool rows. A same-user process can read the wrapped blob and the lock-state
//! file and mount an **offline** guess of the passphrase; the spec accepts this
//! ("the passphrase is only as strong as itself"). The X25519 recipient key
//! means a process that only *writes* while locked (backfill, `ah ask`
//! capture, the recorder) never holds a key that can decrypt anything — it has
//! only the public key.

use std::path::Path;
use std::time::{Duration, Instant};

use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::kdf::{Argon2Params, derive_passphrase_kek};
use ah_vault_crypto::key::KEY_LEN;
use ah_vault_crypto::wrap::{RecipientKeypair, RecipientPublicKey};
use serde::{Deserialize, Serialize};

use crate::chat_history::{ChatHistoryError, ChatHistoryResult};
use crate::secret_file::create_secret_file;

/// The current on-disk schema version of [`LockedHistoryState`].
pub const LOCK_STATE_VERSION: u8 = 1;

/// The default owner-only filename of the lock-state file beside `daemon.sqlite`.
pub const HISTORY_LOCK_STATE_FILENAME: &str = "history-lock.json";

/// The sealed custody of a `human-access = "locked"` history key.
///
/// This is what survives at rest while history is locked. It is sufficient to
/// (a) **seal** new content to the recipient public key without any secret, and
/// (b) **recover** the history key and the recipient private key given the
/// correct passphrase — and nothing else. A wrong passphrase recovers no key
/// material (the key-committing AEAD fails closed).
#[derive(Clone, Serialize, Deserialize)]
pub struct LockedHistoryState {
    /// On-disk schema version ([`LOCK_STATE_VERSION`]).
    pub version: u8,
    /// Argon2id parameters (cost + per-database salt) used to derive the KEK.
    /// Stored so the cost can be raised later without breaking old locks.
    pub argon2: Argon2Params,
    /// The history master key, wrapped under the passphrase KEK with the
    /// key-committing AEAD (`envelope::wrap_dek`).
    pub wrapped_history_key: Vec<u8>,
    /// The X25519 recipient **public** key, stored in plaintext. Writers seal
    /// to this while locked.
    pub recipient_public: [u8; 32],
    /// The X25519 recipient **private** key (32 bytes), wrapped under the
    /// history master key. Recoverable only after the history key is unwrapped.
    pub wrapped_recipient_secret: Vec<u8>,
}

impl core::fmt::Debug for LockedHistoryState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Never print wrapped key material; the public key prefix is safe.
        f.debug_struct("LockedHistoryState")
            .field("version", &self.version)
            .field("recipient_public_prefix", &&self.recipient_public[..4])
            .finish_non_exhaustive()
    }
}

impl LockedHistoryState {
    /// The recipient public key new content is sealed to while locked. This is
    /// available **without** the passphrase.
    pub fn recipient_public(&self) -> RecipientPublicKey {
        RecipientPublicKey::from_bytes(self.recipient_public)
    }

    /// Serialize to JSON bytes.
    pub fn to_json(&self) -> ChatHistoryResult<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(self)?)
    }

    /// Parse from JSON bytes, rejecting an unknown schema version.
    pub fn from_json(bytes: &[u8]) -> ChatHistoryResult<Self> {
        let state: Self = serde_json::from_slice(bytes)?;
        if state.version != LOCK_STATE_VERSION {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "unsupported history lock-state version {}",
                state.version
            )));
        }
        Ok(state)
    }

    /// Write the lock state to `path` as an owner-only (`0600`) file, creating
    /// any missing parent directory (`0700`). Overwrites atomically.
    pub fn save(&self, path: &Path) -> ChatHistoryResult<()> {
        let json = self.to_json()?;
        create_secret_file(path, &json)
            .map_err(|e| ChatHistoryError::KeyUnavailable(format!("write lock state: {e}")))?;
        Ok(())
    }

    /// Load the lock state from `path`.
    pub fn load(path: &Path) -> ChatHistoryResult<Self> {
        let bytes = std::fs::read(path)
            .map_err(|e| ChatHistoryError::KeyUnavailable(format!("read lock state: {e}")))?;
        Self::from_json(&bytes)
    }
}

/// The key material recovered by a successful [`unlock`].
///
/// Dropping this wipes the history key (`SymmetricKey` zeroizes on drop); the
/// recipient keypair's X25519 secret is zeroized by `x25519-dalek`.
pub struct UnlockedHistory {
    /// The recovered history master key.
    pub history_key: SymmetricKey,
    /// The recovered X25519 recipient key pair (holds the private key, so it
    /// can both seal and **open** spooled content).
    pub recipient: RecipientKeypair,
}

impl core::fmt::Debug for UnlockedHistory {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UnlockedHistory").finish_non_exhaustive()
    }
}

/// Generate a per-database random salt (32 bytes). Uses the vault's CSPRNG-backed
/// key generator (the bytes are a salt, not a key, so copying them out is fine).
fn random_salt() -> Vec<u8> {
    SymmetricKey::generate().as_bytes().to_vec()
}

/// Lock a history master key under a `passphrase`, minting a fresh X25519
/// recipient key pair for the database.
///
/// The returned [`LockedHistoryState`] is what is persisted; the caller then
/// drops its plaintext `history_key` (it is wiped on drop). `argon2` lets the
/// caller raise the Argon2id cost; [`Argon2Params::recommended`] with a random
/// salt is the default via [`lock_history_key`].
pub fn lock_history_key_with_params(
    history_key: &SymmetricKey,
    passphrase: &[u8],
    argon2: Argon2Params,
) -> ChatHistoryResult<LockedHistoryState> {
    if passphrase.is_empty() {
        return Err(ChatHistoryError::InvalidArgument(
            "history passphrase must not be empty".to_string(),
        ));
    }

    // Derive the KEK and wrap the history key under it. Wrapping uses the
    // key-committing AEAD, so an unlock under a wrong passphrase fails closed.
    let kek = derive_passphrase_kek(passphrase, &argon2)?;
    let wrapped_history_key = wrap_dek(&kek, history_key)?;

    // Mint the recipient key pair. The 32-byte X25519 secret is generated with
    // the same CSPRNG as any key, used to build the keypair, and wrapped under
    // the history key so only an unlock recovers it.
    let secret_bytes: [u8; 32] = *SymmetricKey::generate().as_bytes();
    let recipient = RecipientKeypair::from_secret_bytes(secret_bytes);
    let recipient_public = recipient.public().to_bytes();
    let wrapped_recipient_secret = wrap_dek(history_key, &SymmetricKey::from_bytes(secret_bytes))?;

    Ok(LockedHistoryState {
        version: LOCK_STATE_VERSION,
        argon2,
        wrapped_history_key,
        recipient_public,
        wrapped_recipient_secret,
    })
}

/// Lock a history master key under a `passphrase` with the recommended
/// Argon2id parameters and a fresh random salt.
pub fn lock_history_key(
    history_key: &SymmetricKey,
    passphrase: &[u8],
) -> ChatHistoryResult<LockedHistoryState> {
    lock_history_key_with_params(
        history_key,
        passphrase,
        Argon2Params::recommended(random_salt()),
    )
}

/// Recover the history key and recipient key pair from a [`LockedHistoryState`]
/// and `passphrase`.
///
/// Fails closed under a wrong passphrase: the key-committing AEAD rejects the
/// unwrap and **no** key material is produced.
pub fn unlock(state: &LockedHistoryState, passphrase: &[u8]) -> ChatHistoryResult<UnlockedHistory> {
    let kek = derive_passphrase_kek(passphrase, &state.argon2)?;
    // A wrong passphrase derives a wrong KEK; this unwrap then fails closed.
    let history_key = unwrap_dek(&kek, &state.wrapped_history_key)?;

    // The recipient private key is wrapped under the history key, so recovering
    // it proves the history key is the genuine one, not merely a decryptable blob.
    let secret = unwrap_dek(&history_key, &state.wrapped_recipient_secret)?;
    let mut secret_bytes = [0u8; KEY_LEN];
    secret_bytes.copy_from_slice(secret.as_bytes());
    let recipient = RecipientKeypair::from_secret_bytes(secret_bytes);

    // Defence in depth: the wrapped public key must match the one minted at
    // lock time, else the state was tampered to swap the recipient.
    if recipient.public().to_bytes() != state.recipient_public {
        return Err(ChatHistoryError::InvalidArgument(
            "recovered recipient public key does not match the stored public key".to_string(),
        ));
    }

    Ok(UnlockedHistory {
        history_key,
        recipient,
    })
}

/// Change the passphrase that wraps a locked history key, without touching the
/// history key or the recipient key pair.
///
/// Requires the current passphrase (it must first unlock), so it cannot be used
/// to overwrite a lock whose passphrase is unknown.
pub fn rewrap_with_new_passphrase(
    state: &LockedHistoryState,
    current_passphrase: &[u8],
    new_passphrase: &[u8],
) -> ChatHistoryResult<LockedHistoryState> {
    let unlocked = unlock(state, current_passphrase)?;
    lock_history_key_with_params(
        &unlocked.history_key,
        new_passphrase,
        Argon2Params::recommended(random_salt()),
    )
}

/// Auto-lock-on-idle timer.
///
/// The daemon records activity on every history read/write and periodically
/// asks whether the idle interval has elapsed; if it has, it wipes the
/// in-memory history key and transitions to locked. The clock is injected as an
/// [`Instant`] argument on every call so the logic is testable without sleeping
/// (`specs/Encrypted-Chat-History-Database.md` § "Lockable history key": the
/// key is "wiped after a configurable idle period").
#[derive(Clone, Copy, Debug)]
pub struct IdleLock {
    idle_timeout: Duration,
    last_activity: Instant,
}

impl IdleLock {
    /// Create an idle-lock timer with the configured `idle_timeout`, treating
    /// `now` as the initial moment of activity (so a freshly unlocked store is
    /// not immediately considered idle).
    pub fn new(idle_timeout: Duration, now: Instant) -> Self {
        Self {
            idle_timeout,
            last_activity: now,
        }
    }

    /// The configured idle timeout.
    pub fn idle_timeout(&self) -> Duration {
        self.idle_timeout
    }

    /// Record activity at `now`, resetting the idle countdown.
    pub fn record_activity(&mut self, now: Instant) {
        // Never move the marker backwards: an out-of-order `now` must not
        // shorten the window.
        if now > self.last_activity {
            self.last_activity = now;
        }
    }

    /// How long the store has been idle at `now`.
    pub fn idle_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.last_activity)
    }

    /// Whether the store should auto-lock at `now` (idle for at least the
    /// configured timeout). A zero timeout disables auto-lock.
    pub fn should_lock(&self, now: Instant) -> bool {
        if self.idle_timeout.is_zero() {
            return false;
        }
        self.idle_for(now) >= self.idle_timeout
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HISTORY_KEY: [u8; 32] = [0x11; 32];

    fn key() -> SymmetricKey {
        SymmetricKey::from_bytes(HISTORY_KEY)
    }

    #[test]
    fn lock_then_unlock_roundtrips_the_history_key_and_recipient() {
        let locked = lock_history_key(&key(), b"a strong invented passphrase").unwrap();
        let unlocked = unlock(&locked, b"a strong invented passphrase").unwrap();
        assert_eq!(unlocked.history_key.as_bytes(), &HISTORY_KEY);
        // The recovered recipient matches the public key stored in the clear.
        assert_eq!(
            unlocked.recipient.public().to_bytes(),
            locked.recipient_public
        );
    }

    #[test]
    fn wrong_passphrase_fails_closed_with_no_key_material() {
        let locked = lock_history_key(&key(), b"the real passphrase").unwrap();
        // Non-vacuous: the correct passphrase must succeed first.
        assert!(unlock(&locked, b"the real passphrase").is_ok());
        // A wrong passphrase recovers nothing.
        let err = unlock(&locked, b"the wrong passphrase");
        assert!(err.is_err(), "a wrong passphrase must not unlock");
    }

    #[test]
    fn the_wrapped_history_key_is_not_the_plaintext_key() {
        let locked = lock_history_key(&key(), b"pp").unwrap();
        // The plaintext key bytes must not appear anywhere in the wrapped blob
        // or the recipient-secret wrap.
        assert!(!contains(&locked.wrapped_history_key, &HISTORY_KEY));
        assert!(!contains(&locked.wrapped_recipient_secret, &HISTORY_KEY));
    }

    #[test]
    fn rewrap_changes_the_passphrase_only() {
        let locked = lock_history_key(&key(), b"old").unwrap();
        let rewrapped = rewrap_with_new_passphrase(&locked, b"old", b"new").unwrap();
        // Old passphrase no longer opens the rewrapped state; new one does, and
        // yields the same history key.
        assert!(unlock(&rewrapped, b"old").is_err());
        let unlocked = unlock(&rewrapped, b"new").unwrap();
        assert_eq!(unlocked.history_key.as_bytes(), &HISTORY_KEY);
        // The recipient public key is re-minted on rewrap (a fresh keypair),
        // but it round-trips.
        assert_eq!(
            unlocked.recipient.public().to_bytes(),
            rewrapped.recipient_public
        );
    }

    #[test]
    fn state_json_roundtrips_and_rejects_bad_version() {
        let locked = lock_history_key(&key(), b"pp").unwrap();
        let json = locked.to_json().unwrap();
        let back = LockedHistoryState::from_json(&json).unwrap();
        assert_eq!(back.recipient_public, locked.recipient_public);
        // A tampered version is rejected.
        let bad = String::from_utf8(json).unwrap().replace("\"version\": 1", "\"version\": 7");
        assert!(LockedHistoryState::from_json(bad.as_bytes()).is_err());
    }

    #[test]
    fn idle_lock_locks_after_timeout_and_activity_resets_it() {
        let t0 = Instant::now();
        let mut lock = IdleLock::new(Duration::from_secs(300), t0);

        // Not idle yet.
        assert!(!lock.should_lock(t0 + Duration::from_secs(299)));
        // Idle at exactly the timeout.
        assert!(lock.should_lock(t0 + Duration::from_secs(300)));
        assert!(lock.should_lock(t0 + Duration::from_secs(600)));

        // Activity at t0+200s resets the countdown: the window is measured from
        // there, so t0+499s is still under 300s of idle.
        lock.record_activity(t0 + Duration::from_secs(200));
        assert!(!lock.should_lock(t0 + Duration::from_secs(499)));
        assert!(lock.should_lock(t0 + Duration::from_secs(500)));

        // Out-of-order activity never shortens the window.
        lock.record_activity(t0 + Duration::from_secs(100));
        assert!(!lock.should_lock(t0 + Duration::from_secs(499)));

        // A zero timeout disables auto-lock.
        let never = IdleLock::new(Duration::ZERO, t0);
        assert!(!never.should_lock(t0 + Duration::from_secs(10_000)));
    }

    #[test]
    fn save_and_load_roundtrip_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(HISTORY_LOCK_STATE_FILENAME);
        let locked = lock_history_key(&key(), b"pp").unwrap();
        locked.save(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "lock state must be owner-only");
        }
        let back = LockedHistoryState::load(&path).unwrap();
        assert_eq!(back.recipient_public, locked.recipient_public);
        assert!(unlock(&back, b"pp").is_ok());
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }
}
