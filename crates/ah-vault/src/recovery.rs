// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zero-knowledge account recovery (milestone M11): the **Emergency Kit**
//! recovery key, **Shamir** social-recovery sharding, and **opt-in
//! organizational escrow**.
//!
//! Every recovery path here is *another parallel wrapping of the UMK* — it adds
//! **no new cryptography** beyond the M0 [`ah_vault_crypto`] primitives, and the
//! server never gains the ability to decrypt:
//!
//! - **Emergency Kit (baseline).** At vault creation (or via
//!   [`Vault::recovery_export`](crate::vault::Vault::recovery_export)) a separate
//!   high-entropy [`RecoveryKey`] is generated and the UMK is wrapped under it
//!   ([`wrap_dek`]) — exactly the way the passphrase RUK wraps the UMK. The
//!   recovery key is shown **once** (the [`EmergencyKit`]); only its ciphertext
//!   wrapping of the UMK is persisted (`vault/recovery.json`). On a fresh device
//!   the recovery key unwraps the UMK with no server-side decryption.
//! - **Shamir social recovery.** The recovery key is split into `n` shares with
//!   threshold `k` ([`ah_vault_crypto::shamir`]); each share is then encrypted to
//!   a custodian's X25519 public key ([`wrap_to_recipient`]). Any `k` custodians
//!   reconstruct the recovery key (and thus the UMK); `k-1` reveal nothing.
//! - **Organizational escrow (opt-in).** Only when an explicit org policy is
//!   enabled is the UMK *additionally* wrapped to an **org recovery public key**,
//!   making an org admin a decryption path. This changes the trust model, so it
//!   is off by default and every enable/disable is recorded in an audit trail
//!   ([`RecoveryAuditEvent`]).
//!
//! The on-disk [`RecoveryConfig`] (`vault/recovery.json`) holds **only**
//! ciphertext, public keys, non-secret metadata, and the audit trail — never the
//! plaintext recovery key, UMK, or any custodian/org private key.

use crate::error::{Result, VaultError};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{unwrap_dek, wrap_dek};
use ah_vault_crypto::shamir::{Share, combine, split};
use ah_vault_crypto::wrap::{
    RecipientKeypair, RecipientPublicKey, unwrap_with_recipient, wrap_to_recipient,
};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Length in bytes of the high-entropy recovery key (256 bits — comfortably
/// exceeds the design's ≈128-bit floor and matches the UMK width so a Shamir
/// share's per-byte y-vector is itself exactly one [`SymmetricKey`] wide).
pub const RECOVERY_KEY_LEN: usize = 32;

/// Current on-disk format version for [`RecoveryConfig`].
const RECOVERY_CONFIG_VERSION: u8 = 1;

/// Domain-separation prefix for the public recovery-key id (a hash shown for
/// display / rotation bookkeeping — never the key itself).
const RECOVERY_KEY_ID_DOMAIN: &[u8] = b"AH/vault/recovery-key-id/v1";

/// A high-entropy **recovery key**: the "second secret" of the Emergency Kit. It
/// wraps the UMK exactly like the passphrase-derived Root Unlock Key does. The
/// bytes are sensitive and zeroize on drop.
pub struct RecoveryKey {
    bytes: Zeroizing<[u8; RECOVERY_KEY_LEN]>,
}

impl core::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecoveryKey").finish_non_exhaustive()
    }
}

impl RecoveryKey {
    /// Generate a fresh random recovery key.
    pub fn generate() -> Self {
        let mut bytes = [0u8; RECOVERY_KEY_LEN];
        OsRng.fill_bytes(&mut bytes);
        Self {
            bytes: Zeroizing::new(bytes),
        }
    }

    /// Reconstruct a recovery key from raw bytes (e.g. decoded from an Emergency
    /// Kit string, or reassembled from Shamir shares). Rejects a wrong length.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let arr: [u8; RECOVERY_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| VaultError::Malformed("recovery key has wrong length"))?;
        Ok(Self {
            bytes: Zeroizing::new(arr),
        })
    }

    /// The raw key bytes (for export into the Emergency Kit / Shamir splitting).
    pub fn as_bytes(&self) -> &[u8; RECOVERY_KEY_LEN] {
        &self.bytes
    }

    /// Render the recovery key as a lowercase-hex Emergency Kit string. This is
    /// the value the user copies once into offline storage.
    pub fn to_emergency_kit_string(&self) -> String {
        crate::hex::encode(self.bytes.as_slice())
    }

    /// Parse a recovery key back from its Emergency Kit hex string.
    pub fn from_emergency_kit_string(s: &str) -> Result<Self> {
        let bytes = crate::hex::decode(s.trim())
            .map_err(|_| VaultError::Malformed("emergency kit string is not valid hex"))?;
        Self::from_bytes(&bytes)
    }

    /// View the recovery key as a [`SymmetricKey`] so it can wrap/unwrap the UMK
    /// via the standard envelope ([`wrap_dek`]/[`unwrap_dek`]).
    fn as_symmetric_key(&self) -> SymmetricKey {
        SymmetricKey::from_bytes(*self.bytes)
    }

    /// A public, non-secret id for this recovery key: the domain-separated
    /// SHA-256 of the key bytes (hex). Used to label the Emergency Kit and to
    /// detect rotation; reveals nothing usable about the key.
    pub fn public_id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(RECOVERY_KEY_ID_DOMAIN);
        hasher.update(self.bytes.as_slice());
        crate::hex::encode(&hasher.finalize())
    }
}

/// The **Emergency Kit** artifact returned by export/rotate: the recovery key
/// (shown ONCE for the user to store offline) plus its public id. Holding it
/// alone lets a fresh device unwrap the UMK with no server involvement.
#[derive(Debug)]
pub struct EmergencyKit {
    /// The recovery key (zeroizes on drop). Display once via
    /// [`RecoveryKey::to_emergency_kit_string`], then discard from memory.
    pub recovery_key: RecoveryKey,
    /// The public, non-secret id of [`recovery_key`](Self::recovery_key).
    pub key_id: String,
}

/// An encrypted Shamir share handed to a single custodian. Carries the share's
/// Shamir x-coordinate (needed for reconstruction) and the share payload
/// encrypted to the custodian's X25519 public key. Reveals nothing without the
/// custodian's private key, and any `k-1` such shares reveal nothing about the
/// recovery key even if fully decrypted.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustodianShare {
    /// A human label for the custodian (display only; non-authoritative).
    pub custodian: String,
    /// The custodian's X25519 public key the share is encrypted to.
    #[serde(with = "crate::hex::array32")]
    pub custodian_public: [u8; 32],
    /// The Shamir x-coordinate of the underlying share (1..=255).
    pub x: u8,
    /// The Shamir share's y-vector, encrypted to `custodian_public`
    /// ([`wrap_to_recipient`]). Opaque ciphertext.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_share: Vec<u8>,
}

/// The Shamir-sharding policy + the per-custodian encrypted shares recorded on
/// the vault after `recovery shard`. Stored only as metadata + ciphertext.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShardPolicy {
    /// Reconstruction threshold `k`.
    pub threshold: u8,
    /// Total number of shares `n`.
    pub total: u8,
    /// The encrypted shares, one per custodian.
    pub shares: Vec<CustodianShare>,
}

/// An opt-in **organizational escrow** entry: the UMK wrapped to the org's
/// recovery public key. Present only when an org policy explicitly enables
/// escrow; its presence means an org admin holding the matching private key is a
/// decryption path (a trust-model change, surfaced to the operator).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrgEscrowEntry {
    /// A label for the org / policy that owns the escrow key (display only).
    pub org_id: String,
    /// The org recovery X25519 public key the UMK is wrapped to.
    #[serde(with = "crate::hex::array32")]
    pub org_recovery_public: [u8; 32],
    /// The UMK wrapped to `org_recovery_public` ([`wrap_to_recipient`]). Opaque
    /// ciphertext; only the org admin's matching private key can unwrap it.
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
}

/// One entry in the recovery audit trail. Org-escrow enable/disable is the
/// security-relevant trust-model change M11 requires be auditable; export and
/// rotation are recorded too so the recovery surface is fully accountable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryAuditEvent {
    /// The kind of recovery action.
    pub kind: RecoveryAuditKind,
    /// Wall-clock time of the action, Unix seconds.
    pub timestamp: i64,
    /// A non-secret human detail (e.g. the org id, the k-of-n shape, or the new
    /// recovery key's public id). Never any secret material.
    pub detail: String,
}

/// The kind of an audited recovery action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAuditKind {
    /// The Emergency Kit recovery key was (re)generated and exported.
    EmergencyKitExported,
    /// The recovery key was rotated (old wrapping invalidated).
    RecoveryKeyRotated,
    /// The recovery key was Shamir-sharded to custodians.
    ShardsIssued,
    /// Organizational escrow was enabled (a NEW admin decryption path; the
    /// trust-model change M11 mandates be surfaced + audited).
    OrgEscrowEnabled,
    /// Organizational escrow was disabled (the admin decryption path removed).
    OrgEscrowDisabled,
}

/// The on-disk recovery configuration (`vault/recovery.json`): the
/// Emergency-Kit wrapping of the UMK, the optional Shamir shard policy, the
/// optional opt-in org-escrow entry, and the audit trail. Ciphertext + metadata
/// only — never the plaintext recovery key, UMK, or any private key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecoveryConfig {
    /// On-disk format version.
    pub version: u8,
    /// The UMK wrapped under the Emergency-Kit recovery key ([`wrap_dek`]).
    #[serde(with = "crate::hex::vec")]
    pub wrapped_umk: Vec<u8>,
    /// The public, non-secret id of the current recovery key (for display /
    /// rotation detection).
    pub recovery_key_id: String,
    /// The Shamir shard policy + encrypted custodian shares, once `recovery
    /// shard` has been run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shards: Option<ShardPolicy>,
    /// The opt-in org-escrow entry. `None` (the default) means escrow is OFF and
    /// no org admin is a decryption path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_escrow: Option<OrgEscrowEntry>,
    /// The append-only recovery audit trail.
    #[serde(default)]
    pub audit: Vec<RecoveryAuditEvent>,
}

impl RecoveryConfig {
    /// Create a fresh Emergency Kit for `umk`: generate a recovery key, wrap the
    /// UMK under it, and return both the persistable config and the one-time
    /// [`EmergencyKit`]. Org escrow is OFF and no shards exist yet.
    pub fn create(umk: &SymmetricKey, now: i64) -> Result<(Self, EmergencyKit)> {
        let recovery_key = RecoveryKey::generate();
        let wrapped_umk = wrap_dek(&recovery_key.as_symmetric_key(), umk)?;
        let key_id = recovery_key.public_id();

        let config = RecoveryConfig {
            version: RECOVERY_CONFIG_VERSION,
            wrapped_umk,
            recovery_key_id: key_id.clone(),
            shards: None,
            org_escrow: None,
            audit: vec![RecoveryAuditEvent {
                kind: RecoveryAuditKind::EmergencyKitExported,
                timestamp: now,
                detail: format!("recovery_key_id={key_id}"),
            }],
        };
        let kit = EmergencyKit {
            recovery_key,
            key_id,
        };
        Ok((config, kit))
    }

    /// Recover the UMK from the Emergency-Kit recovery key — the zero-knowledge,
    /// no-server path used on a fresh device. A wrong recovery key fails with an
    /// opaque [`VaultError::Crypto`]`(Decryption)`.
    pub fn recover_umk(&self, recovery_key: &RecoveryKey) -> Result<SymmetricKey> {
        if self.version != RECOVERY_CONFIG_VERSION {
            return Err(VaultError::Malformed("unsupported recovery-config version"));
        }
        Ok(unwrap_dek(
            &recovery_key.as_symmetric_key(),
            &self.wrapped_umk,
        )?)
    }

    /// Rotate the recovery key: re-wrap `umk` under a fresh recovery key,
    /// invalidate the old Emergency Kit, and DROP any prior Shamir shards (they
    /// encode the old key and must be re-issued). Returns the new
    /// [`EmergencyKit`]. The caller persists the updated config.
    pub fn rotate(&mut self, umk: &SymmetricKey, now: i64) -> Result<EmergencyKit> {
        let recovery_key = RecoveryKey::generate();
        self.wrapped_umk = wrap_dek(&recovery_key.as_symmetric_key(), umk)?;
        let key_id = recovery_key.public_id();
        self.recovery_key_id = key_id.clone();
        // Old shards encrypt the OLD recovery key; they no longer help and must
        // not linger as a stale recovery path.
        self.shards = None;
        self.audit.push(RecoveryAuditEvent {
            kind: RecoveryAuditKind::RecoveryKeyRotated,
            timestamp: now,
            detail: format!("recovery_key_id={key_id}"),
        });
        Ok(EmergencyKit {
            recovery_key,
            key_id,
        })
    }

    /// Split `recovery_key` into `n` Shamir shares with threshold `k` and encrypt
    /// each to one custodian's X25519 public key. `custodians` is a list of
    /// `(label, x25519_public)`; its length must equal `n`. Records the shard
    /// policy + audit event. Returns the encrypted [`CustodianShare`]s (also
    /// stored on the config).
    pub fn shard(
        &mut self,
        recovery_key: &RecoveryKey,
        k: u8,
        custodians: &[(String, [u8; 32])],
        now: i64,
    ) -> Result<Vec<CustodianShare>> {
        // The recovery key handed in must be the CURRENT one (so reconstructed
        // shares actually unwrap the live UMK wrapping).
        if recovery_key.public_id() != self.recovery_key_id {
            return Err(VaultError::Malformed(
                "recovery key does not match the current Emergency Kit",
            ));
        }
        let n = custodians.len();
        if n == 0 || n > 255 {
            return Err(VaultError::Malformed("custodian count must be 1..=255"));
        }
        let n = n as u8;
        if k == 0 || k > n {
            return Err(VaultError::Malformed(
                "require 1 <= threshold <= custodians",
            ));
        }

        let shares = split(recovery_key.as_bytes().as_slice(), k, n)?;
        let mut out = Vec::with_capacity(shares.len());
        for (share, (label, custodian_public)) in shares.iter().zip(custodians.iter()) {
            // The share's y-vector is exactly RECOVERY_KEY_LEN bytes (one y per
            // secret byte), so it fits a SymmetricKey and reuses the audited
            // X25519 sealed-box wrap — no new crypto.
            let y: [u8; RECOVERY_KEY_LEN] = share
                .y
                .as_slice()
                .try_into()
                .map_err(|_| VaultError::Malformed("unexpected Shamir share width"))?;
            let recipient = RecipientPublicKey::from_bytes(*custodian_public);
            let wrapped_share = wrap_to_recipient(&recipient, &SymmetricKey::from_bytes(y))?;
            out.push(CustodianShare {
                custodian: label.clone(),
                custodian_public: *custodian_public,
                x: share.x,
                wrapped_share,
            });
        }

        self.shards = Some(ShardPolicy {
            threshold: k,
            total: n,
            shares: out.clone(),
        });
        self.audit.push(RecoveryAuditEvent {
            kind: RecoveryAuditKind::ShardsIssued,
            timestamp: now,
            detail: format!("threshold={k} of={n}"),
        });
        Ok(out)
    }

    /// Enable opt-in **organizational escrow**: wrap `umk` to `org_recovery_public`
    /// so an org admin holding the matching private key becomes a decryption path.
    /// This is the explicit, audited trust-model change. Refuses if escrow is
    /// already enabled (rotate/disable first). Records an audit event.
    pub fn enable_org_escrow(
        &mut self,
        umk: &SymmetricKey,
        org_id: &str,
        org_recovery_public: [u8; 32],
        now: i64,
    ) -> Result<()> {
        if self.org_escrow.is_some() {
            return Err(VaultError::AlreadyExists);
        }
        let recipient = RecipientPublicKey::from_bytes(org_recovery_public);
        let wrapped_umk = wrap_to_recipient(&recipient, umk)?;
        self.org_escrow = Some(OrgEscrowEntry {
            org_id: org_id.to_string(),
            org_recovery_public,
            wrapped_umk,
        });
        self.audit.push(RecoveryAuditEvent {
            kind: RecoveryAuditKind::OrgEscrowEnabled,
            timestamp: now,
            detail: format!("org_id={org_id}"),
        });
        Ok(())
    }

    /// Disable org escrow (remove the admin decryption path). Records an audit
    /// event. Returns `true` if escrow was previously enabled.
    pub fn disable_org_escrow(&mut self, now: i64) -> Result<bool> {
        match self.org_escrow.take() {
            Some(entry) => {
                self.audit.push(RecoveryAuditEvent {
                    kind: RecoveryAuditKind::OrgEscrowDisabled,
                    timestamp: now,
                    detail: format!("org_id={}", entry.org_id),
                });
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Whether org escrow is currently enabled (an org admin is a decryption
    /// path). `false` by default.
    pub fn org_escrow_enabled(&self) -> bool {
        self.org_escrow.is_some()
    }
}

/// Reconstruct the recovery key from `>= k` decrypted custodian shares.
///
/// Each custodian first unwraps their own [`CustodianShare`] with their X25519
/// private key ([`open_custodian_share`]); the resulting `(x, y)` pairs are then
/// combined via Shamir. Fewer than `k` shares cannot reconstruct the key
/// (information-theoretic, by Shamir's construction).
pub fn reconstruct_recovery_key(shares: &[(u8, [u8; RECOVERY_KEY_LEN])]) -> Result<RecoveryKey> {
    if shares.is_empty() {
        return Err(VaultError::Malformed("no custodian shares supplied"));
    }
    let shamir_shares: Vec<Share> = shares
        .iter()
        .map(|(x, y)| Share {
            x: *x,
            y: y.to_vec(),
        })
        .collect();
    let secret = Zeroizing::new(combine(&shamir_shares)?);
    RecoveryKey::from_bytes(&secret)
}

/// A custodian decrypts their own [`CustodianShare`] with their X25519 private
/// key, recovering the `(x, y)` Shamir pair to contribute to reconstruction. A
/// share encrypted to a different custodian fails here.
pub fn open_custodian_share(
    custodian_keypair: &RecipientKeypair,
    share: &CustodianShare,
) -> Result<(u8, [u8; RECOVERY_KEY_LEN])> {
    let key = unwrap_with_recipient(custodian_keypair, &share.wrapped_share)?;
    Ok((share.x, *key.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emergency_kit_string_roundtrips() {
        let key = RecoveryKey::generate();
        let s = key.to_emergency_kit_string();
        let back = RecoveryKey::from_emergency_kit_string(&s).expect("parse");
        assert_eq!(key.as_bytes(), back.as_bytes());
        assert_eq!(key.public_id(), back.public_id());
        // A wrong-length / garbage string is rejected (no panic).
        assert!(RecoveryKey::from_emergency_kit_string("zz").is_err());
        assert!(RecoveryKey::from_emergency_kit_string("ab").is_err());
    }

    /// test_emergency_kit_recovers_umk — the recovery key unwraps the UMK on a
    /// fresh device with NO server-side decryption: the exported recovery key
    /// reconstructs the exact UMK (and identity session), while a wrong recovery
    /// key fails opaquely. Exercised end-to-end through the on-disk [`Vault`]
    /// (persisted `recovery.json` + `umk.json`, re-read by a fresh instance).
    #[test]
    fn test_emergency_kit_recovers_umk() {
        use crate::vault::Vault;
        use ah_vault_crypto::CryptoError;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");
        let passphrase = "correct horse battery staple";

        // Create the vault (UMK + identity), then export the Emergency Kit.
        let mut v = Vault::open(&creds);
        v.create(passphrase).expect("create vault");
        let original_umk = v.debug_umk_bytes().expect("umk bytes");

        let kit = v.recovery_export().expect("export emergency kit");
        let kit_string = kit.recovery_key.to_emergency_kit_string();
        // The persisted recovery config holds ONLY ciphertext + metadata, never
        // the plaintext recovery key or UMK.
        let cfg = v.read_recovery_config().expect("read cfg").expect("cfg present");
        assert!(!cfg.wrapped_umk.is_empty());
        assert_eq!(cfg.recovery_key_id, kit.key_id);
        let raw = std::fs::read(v.paths().recovery_config_file()).expect("read recovery.json");
        assert!(
            !contains_subslice(&raw, &original_umk),
            "recovery.json must not contain plaintext UMK"
        );
        assert!(
            !contains_subslice(&raw, kit.recovery_key.as_bytes()),
            "recovery.json must not contain the plaintext recovery key"
        );

        // FRESH DEVICE: a brand-new Vault instance over the SAME on-disk vault
        // (no shared in-memory state, no server). The recovery key alone unlocks.
        let recovered_key = RecoveryKey::from_emergency_kit_string(&kit_string).expect("parse kit");
        let mut fresh = Vault::open(&creds);
        assert!(!fresh.is_unlocked(), "fresh instance starts locked");
        fresh
            .unlock_with_recovery_key(&recovered_key)
            .expect("recovery key unlocks on a fresh device");
        assert!(fresh.is_unlocked());

        // The recovered UMK equals the original (the whole point: full access
        // restored with no server-side decryption).
        let recovered_umk = fresh.debug_umk_bytes().expect("recovered umk");
        assert_eq!(
            recovered_umk, original_umk,
            "recovery key reconstructs the EXACT original UMK"
        );

        // Direct UMK recovery (no identity unwrap) also matches.
        let direct = cfg.recover_umk(&recovered_key).expect("recover umk directly");
        assert_eq!(direct.as_bytes().as_slice(), original_umk.as_slice());

        // A WRONG recovery key fails opaquely (no oracle) and does not unlock.
        let wrong = RecoveryKey::generate();
        let mut fresh2 = Vault::open(&creds);
        let err = fresh2
            .unlock_with_recovery_key(&wrong)
            .expect_err("wrong recovery key must fail");
        assert!(
            matches!(err, VaultError::Crypto(CryptoError::Decryption)),
            "expected opaque decryption failure, got {err:?}"
        );
        assert!(!fresh2.is_unlocked(), "failed recovery leaves vault locked");

        // Rotation rolls the recovery key: the OLD kit no longer recovers, the
        // NEW one does, and the UMK is unchanged (recovery is a re-wrap only).
        let new_kit = v.recovery_rotate().expect("rotate recovery key");
        assert_ne!(new_kit.key_id, kit.key_id, "rotation yields a fresh key id");
        let mut fresh3 = Vault::open(&creds);
        assert!(
            matches!(
                fresh3.unlock_with_recovery_key(&recovered_key),
                Err(VaultError::Crypto(CryptoError::Decryption))
            ),
            "the OLD recovery key must not open the rotated config"
        );
        let mut fresh4 = Vault::open(&creds);
        fresh4
            .unlock_with_recovery_key(&new_kit.recovery_key)
            .expect("the NEW recovery key opens the rotated config");
        assert_eq!(
            fresh4.debug_umk_bytes().expect("umk"),
            original_umk,
            "rotation re-wraps the SAME UMK under a fresh recovery key"
        );
    }

    /// test_shamir_shards_threshold_recovery — k-of-n custodian shares reconstruct
    /// the recovery key (and thus the UMK); fewer than k FAIL to reconstruct it
    /// (and so cannot open the vault). Each share is encrypted to its custodian's
    /// X25519 key, so a foreign key cannot even decrypt a share.
    #[test]
    fn test_shamir_shards_threshold_recovery() {
        use crate::vault::Vault;
        use ah_vault_crypto::wrap::RecipientKeypair;

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");

        let mut v = Vault::open(&creds);
        v.create("a strong vault passphrase").expect("create vault");
        let original_umk = v.debug_umk_bytes().expect("umk");
        let kit = v.recovery_export().expect("export kit");

        // Five custodians, threshold 3.
        let k = 3u8;
        let n = 5usize;
        let custodian_keys: Vec<RecipientKeypair> =
            (0..n).map(|_| RecipientKeypair::generate()).collect();
        let custodians: Vec<(String, [u8; 32])> = custodian_keys
            .iter()
            .enumerate()
            .map(|(i, kp)| (format!("custodian-{i}"), kp.public().to_bytes()))
            .collect();

        let shares = v
            .recovery_shard(&kit.recovery_key, k, &custodians)
            .expect("shard the recovery key");
        assert_eq!(shares.len(), n);

        // The persisted shard policy is recorded; no plaintext share leaks.
        let cfg = v.read_recovery_config().expect("cfg").expect("present");
        let policy = cfg.shards.as_ref().expect("shard policy recorded");
        assert_eq!(policy.threshold, k);
        assert_eq!(policy.total, n as u8);
        let raw = std::fs::read(v.paths().recovery_config_file()).expect("read recovery.json");
        assert!(
            !contains_subslice(&raw, kit.recovery_key.as_bytes()),
            "sharded recovery.json must not contain the plaintext recovery key"
        );

        // A custodian can only decrypt THEIR OWN share, not someone else's.
        let opened0 = open_custodian_share(&custodian_keys[0], &shares[0]).expect("own share");
        assert_eq!(opened0.0, shares[0].x);
        assert!(
            open_custodian_share(&custodian_keys[1], &shares[0]).is_err(),
            "a custodian must not decrypt another custodian's share"
        );

        // Any k custodians (3 here) reconstruct the recovery key → the UMK.
        let pick = [0usize, 2, 4];
        let reconstructed: Vec<(u8, [u8; RECOVERY_KEY_LEN])> = pick
            .iter()
            .map(|&i| open_custodian_share(&custodian_keys[i], &shares[i]).expect("open share"))
            .collect();
        let rk = reconstruct_recovery_key(&reconstructed).expect("reconstruct from k shares");
        assert_eq!(
            rk.as_bytes(),
            kit.recovery_key.as_bytes(),
            "k shares rebuild the EXACT recovery key"
        );
        // And the reconstructed key actually opens a fresh-device session.
        let mut fresh = Vault::open(&creds);
        fresh.unlock_with_recovery_key(&rk).expect("reconstructed key unlocks");
        assert_eq!(fresh.debug_umk_bytes().expect("umk"), original_umk);

        // A DIFFERENT k-subset also reconstructs (not just the first/specific k).
        let pick2 = [1usize, 2, 3];
        let recon2: Vec<(u8, [u8; RECOVERY_KEY_LEN])> = pick2
            .iter()
            .map(|&i| open_custodian_share(&custodian_keys[i], &shares[i]).expect("open"))
            .collect();
        assert_eq!(
            reconstruct_recovery_key(&recon2).expect("reconstruct").as_bytes(),
            kit.recovery_key.as_bytes()
        );

        // FEWER THAN k (here k-1 = 2) FAIL: the reconstructed key is NOT the
        // recovery key (Shamir leaks nothing below threshold), so it cannot open
        // the vault.
        let below = [0usize, 1];
        let recon_below: Vec<(u8, [u8; RECOVERY_KEY_LEN])> = below
            .iter()
            .map(|&i| open_custodian_share(&custodian_keys[i], &shares[i]).expect("open"))
            .collect();
        let guess = reconstruct_recovery_key(&recon_below).expect("combine below threshold");
        assert_ne!(
            guess.as_bytes(),
            kit.recovery_key.as_bytes(),
            "k-1 shares must NOT reconstruct the recovery key"
        );
        // The below-threshold guess does not open the vault either.
        let mut fresh_below = Vault::open(&creds);
        assert!(
            fresh_below.unlock_with_recovery_key(&guess).is_err(),
            "a below-threshold reconstruction must not unlock the vault"
        );
    }

    /// test_org_escrow_is_opt_in_and_audited — org escrow wraps the UMK ONLY when
    /// policy is enabled (default OFF → no escrow wrapping at all), and enabling
    /// it emits an audit event. When enabled, the org's recovery private key
    /// recovers the UMK (the admin decryption path) — the surfaced trust-model
    /// change. Disabling removes the path and is also audited.
    #[test]
    fn test_org_escrow_is_opt_in_and_audited() {
        use crate::vault::Vault;
        use ah_vault_crypto::wrap::{RecipientKeypair, unwrap_with_recipient};

        let dir = tempfile::tempdir().expect("tempdir");
        let creds = dir.path().join("credentials");

        let mut v = Vault::open(&creds);
        v.create("org-escrow vault passphrase").expect("create vault");
        let original_umk = v.debug_umk_bytes().expect("umk");
        v.recovery_export().expect("export kit");

        // OPT-IN GATE: by default escrow is OFF — no org wrapping exists and no
        // enable/disable event is in the audit trail.
        let cfg = v.read_recovery_config().expect("cfg").expect("present");
        assert!(!cfg.org_escrow_enabled(), "escrow is OFF by default");
        assert!(cfg.org_escrow.is_none(), "no escrow wrapping by default");
        assert!(
            !cfg.audit.iter().any(|e| e.kind == RecoveryAuditKind::OrgEscrowEnabled),
            "no enable event before opting in"
        );

        // The org admin holds an X25519 recovery keypair; the org publishes only
        // the public key.
        let org_admin = RecipientKeypair::generate();
        let org_public = org_admin.public().to_bytes();

        // ENABLE under explicit org policy (the opt-in action).
        v.recovery_enable_org_escrow("acme-corp", org_public)
            .expect("enable org escrow");
        let cfg = v.read_recovery_config().expect("cfg").expect("present");
        assert!(cfg.org_escrow_enabled(), "escrow ON after explicit opt-in");
        let entry = cfg.org_escrow.as_ref().expect("escrow entry present");
        assert_eq!(entry.org_id, "acme-corp");
        assert!(!entry.wrapped_umk.is_empty(), "UMK wrapped to org key");

        // AUDIT: enabling emitted exactly one OrgEscrowEnabled event naming the org.
        let enabled_events: Vec<_> = cfg
            .audit
            .iter()
            .filter(|e| e.kind == RecoveryAuditKind::OrgEscrowEnabled)
            .collect();
        assert_eq!(enabled_events.len(), 1, "exactly one enable audit event");
        assert!(
            enabled_events[0].detail.contains("acme-corp"),
            "audit event records the org id"
        );

        // TRUST-MODEL CHANGE realized: the org admin's PRIVATE key recovers the
        // UMK (the admin is now a decryption path) — with no server involvement.
        let admin_umk = unwrap_with_recipient(&org_admin, &entry.wrapped_umk)
            .expect("org admin unwraps the escrowed UMK");
        assert_eq!(
            admin_umk.as_bytes().as_slice(),
            original_umk.as_slice(),
            "org admin recovers the EXACT UMK via escrow"
        );
        // A different (non-org) key cannot unwrap the escrowed UMK.
        let outsider = RecipientKeypair::generate();
        assert!(
            unwrap_with_recipient(&outsider, &entry.wrapped_umk).is_err(),
            "only the org recovery key opens the escrowed UMK"
        );

        // Enabling twice is refused (no silent double-escrow).
        assert!(
            matches!(
                v.recovery_enable_org_escrow("acme-corp", org_public),
                Err(VaultError::AlreadyExists)
            ),
            "escrow cannot be enabled twice"
        );

        // DISABLE removes the admin path and is audited.
        assert!(v.recovery_disable_org_escrow().expect("disable"));
        let cfg = v.read_recovery_config().expect("cfg").expect("present");
        assert!(!cfg.org_escrow_enabled(), "escrow OFF after disable");
        assert!(cfg.org_escrow.is_none(), "escrow wrapping removed");
        assert_eq!(
            cfg.audit
                .iter()
                .filter(|e| e.kind == RecoveryAuditKind::OrgEscrowDisabled)
                .count(),
            1,
            "disabling emitted an audit event"
        );
        // Disabling again is a no-op (returns false).
        assert!(!v.recovery_disable_org_escrow().expect("idempotent disable"));
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        if needle.is_empty() || needle.len() > haystack.len() {
            return false;
        }
        haystack.windows(needle.len()).any(|w| w == needle)
    }
}
