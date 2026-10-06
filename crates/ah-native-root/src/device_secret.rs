// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! `local_device_secret`, bound to the measured artifact (TPWI **M23**
//! deliverables 5 and 6).
//!
//! # Deliverable 6: M9's seam, implemented
//!
//! M9 owns the rule — the second factor of the passkey-PRF root unlock key is
//! released only by a non-replaceable client root — and declares the seam
//! [`LocalDeviceSecretSource`]. Until this module, that trait had **no
//! implementation that releases a secret, and no production caller anywhere in
//! the workspace**. [`MeasuredNativeRoot`] is the implementation M9's
//! `device_secret.rs` names M23 as the owner of.
//!
//! The precise form of that claim matters, because the loose form is false.
//! There *was* one non-`#[cfg(test)]` implementation before this one:
//! [`ah_vault::unlock::device_secret::WebOriginDeviceSecretSource`], which
//! models the case the spec names — an HTTPS web origin asking for
//! `local_device_secret` — and whose `release` **unconditionally refuses** with
//! `ReplaceableClientRoot`. Nothing in production constructs it either. So the
//! seam had a refusing implementation and no releasing one; counting a refusal
//! as an absent implementation would overstate what this module adds.
//!
//! The construction is the point:
//!
//! ```ignore
//! MeasuredNativeRoot::new(clearance, seed)
//! //                     ^^^^^^^^^ CredentialUnwrapClearance, by value
//! ```
//!
//! There is no other constructor. So a source of `local_device_secret` cannot
//! exist unless [`crate::verifier::PinnedVerifier::authorize_unwrap`] issued a
//! clearance, which it does only for the pinned artifact or for a consented,
//! log-verified upgrade. `client_root()` reports
//! [`ClientRoot::PinnedNativeVerifier`] with the **measurement the clearance
//! carries** — not a string this type chose — so M9's `require_non_replaceable`
//! is answered by a fact the OS supplied.
//!
//! # Deliverable 5: a different binary gets a different secret
//!
//! The deliverable asks for *"keystore release bound to the measured artifact
//! hash and signing identity where the OS supports it, so a different binary
//! cannot obtain the plaintext on the same machine."*
//!
//! On Linux without a TPM there is no OS mechanism that will refuse to hand a
//! keystore item to an unmeasured process — a Secret Service item is released to
//! the logged-in session. So the binding here is **cryptographic rather than
//! OS-enforced**:
//!
//! ```text
//!   local_device_secret = HKDF-SHA-256(
//!       salt = vault_id,
//!       ikm  = device_seed,
//!       info = "AH/native-root/local-device-secret/v1" ‖ measured_store_hash
//!                                                       ‖ signing_identity )
//! ```
//!
//! A binary at a different store path measures differently, so it derives a
//! different secret, so `HKDF(PRF ‖ local_device_secret)` yields a different
//! root unlock key and the wrapped UMK does not open. That is a real property
//! and it is driven end-to-end by
//! `t_native_verifier_and_app_cannot_both_be_replaced`.
//!
//! **What it does not buy, stated plainly:** a replaced binary that reads the
//! seed out of the keystore and then derives with the *pinned* hash instead of
//! its own measurement gets the right answer. Nothing in a userspace library can
//! stop that; only a keystore that refuses the read — macOS's ACL bound to a
//! code signature, Windows DPAPI under WDAC, or a TPM policy — can, and this
//! host has none of the three (`/dev/tpm0` and `/dev/tpmrm0` are both absent).
//! The binding therefore raises the cost from "run any binary" to "extract the
//! seed and reimplement the derivation", and the milestone's entry records it as
//! qualified rather than met. See [`crate`].

use ah_vault::error::{Result as VaultResult, VaultError};
use ah_vault::unlock::client_root::ClientRoot;
use ah_vault::unlock::device_secret::{
    DeviceSecretRequest, LOCAL_DEVICE_SECRET_LEN, LocalDeviceSecretSource,
};
use ah_vault_crypto::hkdf_util::hkdf_sha256;
use zeroize::Zeroizing;

use crate::measurement::ExternalMeasurement;
use crate::verifier::CredentialUnwrapClearance;

/// The domain-separation label the device secret is derived under.
///
/// The measured artifact hash is appended to it, so two artifacts never share a
/// derivation context even with the same seed and the same vault.
pub const INFO_LOCAL_DEVICE_SECRET_V1: &[u8] = b"AH/native-root/local-device-secret/v1";

/// Where a device seed came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SeedProvenance {
    /// The OS keystore, via `ah-vault`'s existing backend. The mechanism string
    /// is the platform's, and `releases_only_to_measured_code` records whether
    /// that platform's keystore can bind the item to a code identity — which on
    /// Linux it cannot.
    OsKeystore {
        /// The platform mechanism.
        mechanism: &'static str,
        /// Whether the OS itself refuses the read to an unmeasured process.
        releases_only_to_measured_code: bool,
    },
    /// A fixture seed. Paired with a fixture measurement by
    /// [`crate::verifier::PinnedVerifier`], so it cannot be combined with a real
    /// artifact's clearance.
    Fixture,
}

/// A per-device seed: high-entropy material held by the platform keystore, from
/// which the per-vault, per-artifact `local_device_secret` is derived.
///
/// Zeroized on drop. Refuses a degenerate block at construction, because an
/// all-equal seed is what a failed keystore read looks like and HKDF would turn
/// it into a *non*-degenerate-looking secret that M9's
/// `release_local_device_secret` could no longer recognise as a stub.
#[derive(Clone)]
pub struct DeviceSeed {
    seed: Zeroizing<Vec<u8>>,
    provenance: SeedProvenance,
}

impl std::fmt::Debug for DeviceSeed {
    /// Renders the provenance and the length, never the bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceSeed")
            .field("provenance", &self.provenance)
            .field("len", &self.seed.len())
            .field("seed", &"«zeroizing, not rendered»")
            .finish()
    }
}

/// The shortest seed accepted.
///
/// 32 bytes, matching the secret it derives: a seed shorter than its output is a
/// ceiling on the entropy of every secret derived from it.
pub const MIN_DEVICE_SEED_LEN: usize = 32;

impl DeviceSeed {
    /// Wrap seed bytes read from a keystore.
    ///
    /// Refuses a seed shorter than [`MIN_DEVICE_SEED_LEN`] and an all-equal
    /// block. Both refusals are about a *failed read* rather than about an
    /// attacker: a keystore that returns zeros or a truncated item must not
    /// silently produce a plausible-looking secret.
    pub fn new(seed: impl Into<Vec<u8>>, provenance: SeedProvenance) -> VaultResult<Self> {
        let seed: Vec<u8> = seed.into();
        if seed.len() < MIN_DEVICE_SEED_LEN {
            return Err(VaultError::WeakDeviceSecret(
                "the device seed is shorter than the secret it derives, which caps the entropy \
                 of every secret derived from it",
            ));
        }
        if seed.iter().all(|b| *b == seed[0]) {
            return Err(VaultError::WeakDeviceSecret(
                "the device seed is a constant block; a failed keystore read looks exactly like \
                 this, and HKDF would turn it into a secret that no longer looks degenerate",
            ));
        }
        Ok(Self {
            seed: Zeroizing::new(seed),
            provenance,
        })
    }

    /// Where the seed came from.
    pub fn provenance(&self) -> SeedProvenance {
        self.provenance
    }

    /// Whether this seed is a fixture.
    pub fn is_fixture(&self) -> bool {
        matches!(self.provenance, SeedProvenance::Fixture)
    }
}

/// M23's implementation of M9's [`LocalDeviceSecretSource`].
///
/// # Holding one is the guarantee
///
/// The only constructor is [`Self::new`], which consumes a
/// [`CredentialUnwrapClearance`] by value. There is no `Default`, no
/// `Deserialize`, and no constructor taking a measurement, a hash or a string.
/// A caller that has a `MeasuredNativeRoot` has necessarily been through
/// [`crate::verifier::PinnedVerifier`].
pub struct MeasuredNativeRoot {
    measured: ExternalMeasurement,
    /// The signing identity the release carried, folded into the derivation
    /// context. Empty on a Linux/Nix publication.
    signing_identity: String,
    seed: DeviceSeed,
    /// Whether the clearance was issued for a newly consented upgrade.
    upgraded_to: Option<String>,
}

impl std::fmt::Debug for MeasuredNativeRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeasuredNativeRoot")
            .field("measured", &self.measured)
            .field("signing_identity", &self.signing_identity)
            .field("upgraded_to", &self.upgraded_to)
            .field("seed", &self.seed)
            .finish()
    }
}

impl MeasuredNativeRoot {
    /// Build the root from a clearance the pinned verifier issued.
    ///
    /// `clearance` is consumed, so one clearance yields one root and a clearance
    /// cannot be kept for a second artifact. The measurement is taken *from the
    /// clearance*, so this type cannot choose what it is measured as.
    pub fn new(clearance: CredentialUnwrapClearance, seed: DeviceSeed) -> VaultResult<Self> {
        // A fixture seed with a real measurement, or the reverse, would let a
        // fixture derive a real device's secret. Refused here as well as in the
        // verifier, because this constructor is reachable with any seed.
        if clearance.measured().is_fixture() != seed.is_fixture() {
            return Err(VaultError::ReplaceableClientRoot(format!(
                "a {} measurement cannot be combined with a {} device seed",
                if clearance.measured().is_fixture() {
                    "fixture"
                } else {
                    "real"
                },
                if seed.is_fixture() { "fixture" } else { "real" }
            )));
        }
        Ok(Self {
            measured: clearance.measured().clone(),
            signing_identity: String::new(),
            upgraded_to: clearance.upgraded_to().map(str::to_string),
            seed,
        })
    }

    /// Record the OS code-signing identity the release carried, where the
    /// platform has one. Folded into the derivation context, so a release
    /// published under a different identity derives a different secret even at
    /// the same measured path.
    pub fn with_signing_identity(mut self, identity: impl Into<String>) -> Self {
        self.signing_identity = identity.into();
        self
    }

    /// The measurement this root is bound to.
    pub fn measurement(&self) -> &ExternalMeasurement {
        &self.measured
    }

    /// `Some(hash)` when the clearance came from a consented upgrade.
    pub fn upgraded_to(&self) -> Option<&str> {
        self.upgraded_to.as_deref()
    }

    /// The HKDF `info` for this root: the label, the measured hash, and the
    /// signing identity.
    ///
    /// Separately callable so the binding can be asserted directly: two roots
    /// differing only in their measurement must have different contexts, and a
    /// test can check that without deriving a secret.
    pub fn derivation_context(&self) -> Vec<u8> {
        let mut info = Vec::with_capacity(
            INFO_LOCAL_DEVICE_SECRET_V1.len() + self.measured.store_hash().len() + 2,
        );
        info.extend_from_slice(INFO_LOCAL_DEVICE_SECRET_V1);
        info.push(b':');
        info.extend_from_slice(self.measured.store_hash().as_bytes());
        info.push(b':');
        info.extend_from_slice(self.signing_identity.as_bytes());
        info
    }
}

impl LocalDeviceSecretSource for MeasuredNativeRoot {
    /// [`ClientRoot::PinnedNativeVerifier`], carrying the measurement the
    /// clearance was issued against.
    ///
    /// M9 requires the arm to name *what makes it non-replaceable*. The payload
    /// is [`ExternalMeasurement::client_root_payload`] — the mechanism plus the
    /// externally assigned store path — so a reader of an audit record can tell
    /// a real Nix measurement from a fixture, and this type cannot report a
    /// measurement it did not receive.
    fn client_root(&self) -> ClientRoot {
        ClientRoot::PinnedNativeVerifier {
            measurement: self.measured.client_root_payload(),
        }
    }

    /// Derive the per-vault, per-artifact device secret.
    ///
    /// The salt is the vault id, so two vaults on one device get independent
    /// secrets from one seed; the `info` carries the measured hash and the
    /// signing identity, so two artifacts get independent secrets from the same
    /// seed and vault.
    fn release(
        &self,
        request: &DeviceSecretRequest,
    ) -> VaultResult<Zeroizing<[u8; LOCAL_DEVICE_SECRET_LEN]>> {
        let okm: [u8; LOCAL_DEVICE_SECRET_LEN] = hkdf_sha256(
            request.vault_id.as_bytes(),
            &self.seed.seed,
            &self.derivation_context(),
        )?;
        Ok(Zeroizing::new(okm))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{fixture_root, fixture_seed};

    /// A degenerate or short seed is refused, and the refusal is about the read
    /// rather than about the attacker.
    #[test]
    fn a_failed_keystore_read_is_not_a_seed() {
        for byte in [0x00u8, 0xff] {
            let err = DeviceSeed::new(vec![byte; MIN_DEVICE_SEED_LEN], SeedProvenance::Fixture)
                .expect_err("a constant block must be refused");
            assert!(
                matches!(err, VaultError::WeakDeviceSecret(_)),
                "got {err:?}"
            );
        }
        // Exactly at the bound parses; exactly one under it does not. The pair
        // is derived from the same value so it cannot separate.
        let at_bound = {
            let mut bytes = vec![0x5au8; MIN_DEVICE_SEED_LEN];
            bytes[0] ^= 0x01;
            bytes
        };
        assert_eq!(at_bound.len(), MIN_DEVICE_SEED_LEN);
        DeviceSeed::new(at_bound.clone(), SeedProvenance::Fixture).expect("at the bound");
        let under = at_bound[..MIN_DEVICE_SEED_LEN - 1].to_vec();
        assert!(matches!(
            DeviceSeed::new(under, SeedProvenance::Fixture),
            Err(VaultError::WeakDeviceSecret(_))
        ));
        // The Debug impl renders the length and never the bytes.
        let rendered = format!("{:?}", fixture_seed(0x11));
        assert!(rendered.contains("not rendered"), "got {rendered}");
        assert!(rendered.contains("len: 32"), "got {rendered}");
    }

    /// The derivation context separates two artifacts and two signing
    /// identities, and does not collide with the bare label.
    #[test]
    fn the_derivation_context_separates_artifacts_and_identities() {
        let root = fixture_root("a", fixture_seed(0x11));
        let other = fixture_root("b", fixture_seed(0x11));
        assert_ne!(
            root.derivation_context(),
            other.derivation_context(),
            "two artifacts must not share a derivation context"
        );
        let signed = fixture_root("a", fixture_seed(0x11)).with_signing_identity("apple:ABCD");
        assert_ne!(
            root.derivation_context(),
            signed.derivation_context(),
            "the signing identity is part of the context"
        );
        assert!(root.derivation_context().starts_with(INFO_LOCAL_DEVICE_SECRET_V1));
        assert_ne!(root.derivation_context(), INFO_LOCAL_DEVICE_SECRET_V1);
    }

    /// A fixture seed cannot be paired with a real measurement, which is the
    /// only route by which a fixture could derive a real device's secret.
    ///
    /// Driven from the real side: the `/nix/store` measurement of the running
    /// test binary is a *real* measurement wherever the test runs from the
    /// store, and a tempdir measurement is a fixture one. Rather than depending
    /// on where the binary lives, the pairing is driven through the constructor
    /// with a real seed and a fixture clearance — the direction that is
    /// constructible on any host.
    #[test]
    fn a_fixture_measurement_cannot_be_paired_with_a_real_seed() {
        let fixture = crate::test_support::NativeRootFixture::new();
        let app = crate::test_support::fixture_hash("a");
        let verifier = crate::test_support::fixture_hash("v");
        let measured = fixture.measure(&app);
        let verifier_measured = fixture.measure(&verifier);
        let store = crate::policy::FixturePinStore::new(crate::test_support::fixture_policy(
            &app,
            &verifier,
            crate::log::LogCheckpoint {
                tree_size: 1,
                root: [0u8; 32],
            },
        ));
        let pinned = crate::verifier::PinnedVerifier::load(
            crate::policy::PinPolicyStore::load(&store).expect("loads"),
            &verifier_measured,
        )
        .expect("pinned");
        let clearance = pinned.authorize_unwrap(&measured, None).expect("authorized");
        assert!(clearance.measured().is_fixture());

        let mut real_bytes = vec![0x7eu8; MIN_DEVICE_SEED_LEN];
        real_bytes[0] ^= 0x01;
        let real_seed = DeviceSeed::new(
            real_bytes,
            SeedProvenance::OsKeystore {
                mechanism: "linux-secret-service",
                releases_only_to_measured_code: false,
            },
        )
        .expect("a varied real seed");
        assert!(!real_seed.is_fixture());
        let err = MeasuredNativeRoot::new(clearance, real_seed)
            .expect_err("a fixture clearance must not take a real seed");
        assert!(
            matches!(err, VaultError::ReplaceableClientRoot(_)),
            "got {err:?}"
        );

        // Positive control on the same axis, one variable changed: the same
        // clearance with a fixture seed is accepted.
        let clearance = pinned.authorize_unwrap(&measured, None).expect("authorized");
        MeasuredNativeRoot::new(clearance, fixture_seed(0x7e)).expect("fixture with fixture");
    }
}
