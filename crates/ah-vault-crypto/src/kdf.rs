// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Argon2id Two-Secret Key Derivation (2SKD) for the Root Unlock Key.
//!
//! The passphrase alone is low-entropy and guessable, so the vault follows the
//! 1Password "Two-Secret Key Derivation" pattern: the passphrase is stretched
//! with **Argon2id**, then **combined with a high-entropy, client-generated
//! Secret Key** that the server never sees. The result is the **Root Unlock Key
//! (RUK)**, whose only job is to unwrap the User Master Key.
//!
//! Because the Secret Key is required and never leaves the device, even a full
//! server breach cannot mount an offline dictionary attack against the
//! passphrase alone — the attacker would also need the ~128-bit Secret Key.
//!
//! Combine step: `RUK = HKDF(salt = pw_salt, ikm = argon2id(passphrase),
//! info = "AH/vault/ruk/v1") XOR HKDF(salt = pw_salt, ikm = secret_key,
//! info = "AH/vault/ruk/v1")`. XOR-of-independent-HKDF-outputs means the RUK
//! depends on *both* inputs and learning one output reveals nothing about the
//! other.
//!
//! All Argon2id parameters are serialized alongside the wrapped blob
//! ([`Argon2Params`]) so cost can be raised over time without breaking old vaults.
//!
//! Defaults follow OWASP / PHC guidance: memory ≥ 64 MiB, iterations ≥ 3,
//! parallelism = 1.
//!
//! References:
//! - Argon2 (PHC) & OWASP password storage: <https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html#argon2id>
//! - 1Password Two-Secret Key Derivation: <https://support.1password.com/secret-key-security/>

use crate::error::{CryptoError, Result};
use crate::hkdf_util::{INFO_HISTORY_KEK, INFO_RUK, hkdf_sha256};
use crate::key::{KEY_LEN, SymmetricKey};
use argon2::{Algorithm, Argon2, Params, Version};
use serde::{Deserialize, Serialize};

/// Minimum Argon2id memory cost in KiB (64 MiB), per the design defaults.
pub const MIN_MEMORY_KIB: u32 = 64 * 1024;
/// Minimum Argon2id iterations, per the design defaults.
pub const MIN_ITERATIONS: u32 = 3;
/// Default parallelism, per the design defaults.
pub const DEFAULT_PARALLELISM: u32 = 1;

/// Serializable Argon2id parameters, stored with the wrapped blob so that costs
/// can be raised later and old material can still be re-derived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Argon2Params {
    /// Memory cost in KiB.
    pub memory_kib: u32,
    /// Number of iterations (time cost).
    pub iterations: u32,
    /// Degree of parallelism (lanes).
    pub parallelism: u32,
    /// Per-vault random salt (hex/base… handled by caller; raw bytes here).
    pub salt: Vec<u8>,
}

impl Argon2Params {
    /// Construct the recommended-default parameters with the given salt. The
    /// salt should be at least 16 random bytes.
    pub fn recommended(salt: Vec<u8>) -> Self {
        Self {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: DEFAULT_PARALLELISM,
            salt,
        }
    }

    /// Reject parameters weaker than the design floor. This is what makes the
    /// derivation "param-bound": the function refuses to run below the minimum
    /// memory/iteration costs, so a downgraded vault cannot be silently produced.
    fn validate(&self) -> Result<()> {
        if self.memory_kib < MIN_MEMORY_KIB {
            return Err(CryptoError::InvalidParameter(
                "Argon2id memory below 64 MiB floor",
            ));
        }
        if self.iterations < MIN_ITERATIONS {
            return Err(CryptoError::InvalidParameter(
                "Argon2id iterations below floor of 3",
            ));
        }
        if self.parallelism < 1 {
            return Err(CryptoError::InvalidParameter(
                "Argon2id parallelism must be >= 1",
            ));
        }
        if self.salt.len() < 8 {
            return Err(CryptoError::InvalidParameter("Argon2id salt too short"));
        }
        Ok(())
    }
}

/// Stretch `passphrase` with Argon2id under `params` to a 32-byte key.
fn argon2id_stretch(passphrase: &[u8], params: &Argon2Params) -> Result<[u8; KEY_LEN]> {
    let p = Params::new(
        params.memory_kib,
        params.iterations,
        params.parallelism,
        Some(KEY_LEN),
    )
    .map_err(|_| CryptoError::KeyDerivation("invalid Argon2id parameters"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, p);
    let mut out = [0u8; KEY_LEN];
    argon
        .hash_password_into(passphrase, &params.salt, &mut out)
        .map_err(|_| CryptoError::KeyDerivation("Argon2id hashing failed"))?;
    Ok(out)
}

/// Derive the Root Unlock Key from a passphrase and a high-entropy Secret Key
/// via Argon2id Two-Secret Key Derivation. The Argon2id `params` are returned to
/// the caller for storage (they should be persisted with the wrapped UMK blob).
///
/// The RUK is `HKDF(argon2id(passphrase)) XOR HKDF(secret_key)`, both HKDFs using
/// the per-vault salt and the same domain-separation label.
pub fn derive_root_unlock_key(
    passphrase: &[u8],
    secret_key: &[u8],
    params: &Argon2Params,
) -> Result<SymmetricKey> {
    params.validate()?;
    if secret_key.len() < 16 {
        return Err(CryptoError::InvalidParameter(
            "Secret Key must be >= 128 bits of entropy",
        ));
    }

    // Stretch the passphrase (this is the expensive memory-hard step).
    let stretched = argon2id_stretch(passphrase, params)?;

    // Two independent HKDF outputs combined by XOR. Both depend on the per-vault
    // salt so the RUK is vault-specific.
    let from_pw = hkdf_sha256::<KEY_LEN>(&params.salt, &stretched, INFO_RUK)?;
    let from_sk = hkdf_sha256::<KEY_LEN>(&params.salt, secret_key, INFO_RUK)?;

    let mut ruk = [0u8; KEY_LEN];
    for i in 0..KEY_LEN {
        ruk[i] = from_pw[i] ^ from_sk[i];
    }

    // Best-effort wipe of the intermediate stretched value.
    use zeroize::Zeroize;
    let mut stretched = stretched;
    stretched.zeroize();
    let mut from_pw = from_pw;
    from_pw.zeroize();
    let mut from_sk = from_sk;
    from_sk.zeroize();

    Ok(SymmetricKey::from_bytes(ruk))
}

/// Derive a **single-secret** Key Encryption Key from a `passphrase` alone via
/// Argon2id, for the Sensitive Data Sources lockable history key (SDS4).
///
/// Unlike [`derive_root_unlock_key`], there is no high-entropy Secret Key: the
/// lockable history key defends an *at-rest* store against an offline guess of
/// the disk, and `specs/Sensitive-Data-Sources.md` (§ "history-passphrase")
/// accepts that a same-user process can read the wrapped blob and guess
/// offline, so the passphrase is "only as strong as itself". Adding a
/// client-stored Secret Key beside the wrapped blob would not change that
/// threat (the same process reads both) — it would only mislead. So this
/// derivation binds a single secret: the passphrase, stretched with the same
/// memory-hard [`argon2id_stretch`] as the 2SKD, then run through HKDF with a
/// distinct domain-separation label so a history KEK can never collide with a
/// vault RUK derived from the same passphrase.
///
/// The Argon2id `params` (including the per-database salt) must be stored with
/// the wrapped blob so the KEK can be re-derived and the cost raised later.
///
/// # Errors
///
/// Rejects sub-floor Argon2id parameters, exactly as [`derive_root_unlock_key`]
/// does, so a downgraded wrap cannot be produced.
pub fn derive_passphrase_kek(passphrase: &[u8], params: &Argon2Params) -> Result<SymmetricKey> {
    params.validate()?;

    // The memory-hard step. The same function the 2SKD uses, so the cost floor
    // and the Argon2id variant/version are shared and cannot drift apart.
    let stretched = argon2id_stretch(passphrase, params)?;

    // One HKDF pass under a history-specific label. Domain separation is what
    // keeps this KEK distinct from a vault RUK built from the same passphrase.
    let kek = hkdf_sha256::<KEY_LEN>(&params.salt, &stretched, INFO_HISTORY_KEK)?;

    use zeroize::Zeroize;
    let mut stretched = stretched;
    stretched.zeroize();

    Ok(SymmetricKey::from_bytes(kek))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The single-secret history KEK is stable for fixed inputs, changes with
    /// the passphrase and with every Argon2id parameter, is param-bound, and is
    /// domain-separated from the 2SKD RUK derived from the same passphrase.
    #[test]
    fn test_passphrase_kek_stable_param_bound_and_domain_separated() {
        let passphrase = b"correct horse battery staple";
        let params = Argon2Params {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: 1,
            salt: b"history-salt-0001".to_vec(),
        };

        // Stable.
        let kek1 = derive_passphrase_kek(passphrase, &params).unwrap();
        let kek2 = derive_passphrase_kek(passphrase, &params).unwrap();
        assert_eq!(kek1.as_bytes(), kek2.as_bytes());

        // Changing the passphrase changes the KEK.
        let kek_pw = derive_passphrase_kek(b"a different passphrase", &params).unwrap();
        assert_ne!(kek1.as_bytes(), kek_pw.as_bytes());

        // Changing iterations, memory or salt changes the KEK.
        let kek_t = derive_passphrase_kek(
            passphrase,
            &Argon2Params {
                iterations: MIN_ITERATIONS + 1,
                ..params.clone()
            },
        )
        .unwrap();
        assert_ne!(kek1.as_bytes(), kek_t.as_bytes());
        let kek_m = derive_passphrase_kek(
            passphrase,
            &Argon2Params {
                memory_kib: MIN_MEMORY_KIB * 2,
                ..params.clone()
            },
        )
        .unwrap();
        assert_ne!(kek1.as_bytes(), kek_m.as_bytes());
        let kek_s = derive_passphrase_kek(
            passphrase,
            &Argon2Params {
                salt: b"history-salt-0002".to_vec(),
                ..params.clone()
            },
        )
        .unwrap();
        assert_ne!(kek1.as_bytes(), kek_s.as_bytes());

        // Param-bound: a sub-floor cost is refused.
        let weak = Argon2Params {
            memory_kib: MIN_MEMORY_KIB / 2,
            ..params.clone()
        };
        assert!(derive_passphrase_kek(passphrase, &weak).is_err());

        // Domain separation: the 2SKD RUK and the history KEK derived from the
        // same passphrase and salt differ (distinct HKDF info labels), so a
        // host that reuses a passphrase for both never reuses key material.
        let ruk = derive_root_unlock_key(passphrase, &[0xA5u8; 16], &params).unwrap();
        assert_ne!(kek1.as_bytes(), ruk.as_bytes());
    }

    /// The derivation is deterministic for fixed inputs; it changes when the
    /// Secret Key or any Argon2id parameter changes; and it is param-bound
    /// (rejects sub-floor costs). Also pins a known-answer vector so accidental
    /// changes to the construction are caught.
    #[test]
    fn test_argon2id_2skd_derivation_stable_and_param_bound() {
        let passphrase = b"correct horse battery staple";
        let secret_key = [0xA5u8; 16];
        let params = Argon2Params {
            memory_kib: MIN_MEMORY_KIB,
            iterations: MIN_ITERATIONS,
            parallelism: 1,
            salt: b"vault-salt-0001".to_vec(),
        };

        // Stable: same inputs -> same RUK.
        let ruk1 = derive_root_unlock_key(passphrase, &secret_key, &params).unwrap();
        let ruk2 = derive_root_unlock_key(passphrase, &secret_key, &params).unwrap();
        assert_eq!(ruk1.as_bytes(), ruk2.as_bytes());

        // Known-answer vector: pin the exact output for these fixed inputs so the
        // construction (Argon2id -> HKDF XOR HKDF) cannot drift silently.
        // Known-answer: first 8 bytes of the RUK for the fixed inputs above
        // (Argon2id v0x13, m=65536 KiB, t=3, p=1 -> HKDF XOR HKDF). Captured from
        // the reference implementation; pins the construction against drift.
        let expected_hex = "e7f1e6c9c66fe666";
        let got = ruk1.as_bytes();
        let got_prefix = hex8(&got[..8]);
        assert_eq!(
            got_prefix,
            expected_hex,
            "Argon2id 2SKD known-answer drifted; got full = {}",
            hex_full(got)
        );

        // Changing the Secret Key changes the RUK.
        let mut sk2 = secret_key;
        sk2[0] ^= 0x01;
        let ruk_sk = derive_root_unlock_key(passphrase, &sk2, &params).unwrap();
        assert_ne!(ruk1.as_bytes(), ruk_sk.as_bytes());

        // Changing the passphrase changes the RUK.
        let ruk_pw = derive_root_unlock_key(b"different passphrase", &secret_key, &params).unwrap();
        assert_ne!(ruk1.as_bytes(), ruk_pw.as_bytes());

        // Changing iterations changes the RUK (params are bound into derivation).
        let params_t = Argon2Params {
            iterations: MIN_ITERATIONS + 1,
            ..params.clone()
        };
        let ruk_t = derive_root_unlock_key(passphrase, &secret_key, &params_t).unwrap();
        assert_ne!(ruk1.as_bytes(), ruk_t.as_bytes());

        // Changing memory changes the RUK.
        let params_m = Argon2Params {
            memory_kib: MIN_MEMORY_KIB * 2,
            ..params.clone()
        };
        let ruk_m = derive_root_unlock_key(passphrase, &secret_key, &params_m).unwrap();
        assert_ne!(ruk1.as_bytes(), ruk_m.as_bytes());

        // Param-bound: sub-floor costs are rejected, not silently accepted.
        let weak_mem = Argon2Params {
            memory_kib: 1024,
            ..params.clone()
        };
        assert!(matches!(
            derive_root_unlock_key(passphrase, &secret_key, &weak_mem),
            Err(CryptoError::InvalidParameter(_))
        ));
        let weak_iter = Argon2Params {
            iterations: 1,
            ..params.clone()
        };
        assert!(matches!(
            derive_root_unlock_key(passphrase, &secret_key, &weak_iter),
            Err(CryptoError::InvalidParameter(_))
        ));

        // A too-short Secret Key is rejected.
        assert!(matches!(
            derive_root_unlock_key(passphrase, &[0u8; 8], &params),
            Err(CryptoError::InvalidParameter(_))
        ));

        // Params serialize and round-trip (so they can be stored with the blob).
        let json = serde_json::to_string(&params).unwrap();
        let back: Argon2Params = serde_json::from_str(&json).unwrap();
        assert_eq!(params, back);
    }

    fn hex8(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn hex_full(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
}
