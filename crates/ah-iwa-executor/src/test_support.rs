// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore injectively iwa nixbase swbn

//! Fixtures for driving the release chain. **Not in a default build.**
//!
//! # These are instruments, so they are censused
//!
//! The campaign's standard requires test doubles to be mutated like production
//! code, because every verdict was measured with them. Two things here carry
//! decisions and get rows of their own:
//!
//! * [`IwaFixture::log`] builds a **real** RFC 6962 Merkle tree through
//!   `ah-native-root`'s own transparency primitives and produces real inclusion
//!   and consistency proofs. There is no fake prover — a double in the proof path
//!   would make every log-inclusion verdict agree with the fixture rather than
//!   with the code.
//! * [`IwaFixture::monitor`] goes through the production chain
//!   (`PinnedVerifier::load` against a measured artifact in a fixture store
//!   root) rather than constructing a monitor directly. There is no constructor
//!   that would let it shortcut, which is the point.
//!
//! The one thing waived is the store root's writability check, which a temporary
//! directory fails by construction. The waiver is not silent:
//! `ExternalMeasurement::is_fixture` stamps every measurement, the monitor's
//! [`crate::monitor::MonitorIndependence::externally_pinned`] comes back `false`,
//! and [`crate::downgrade::ReleasedCredentialMaterial::may_claim_operator_non_exfiltration`]
//! is therefore `false` for anything a fixture clears. So a fixture cannot
//! establish the production claim on easier terms — it can only establish the
//! fixture one, and the difference is visible in the value.

use ah_native_root::log::{LogCheckpoint, MerkleTree, ReleaseLogEntry, UnverifiedReleaseRecord};
use ah_native_root::measurement::ExternalMeasurement;
use ah_native_root::policy::{FixturePinStore, PinPolicyStore, PinnedPolicy};
use ah_native_root::test_support::{
    NativeRootFixture, fixture_consent, fixture_hash, fixture_policy,
};
use ah_native_root::verifier::{
    ConsentedUpgrade, PinWriteAuthorization, PinnedVerifier, UpdateProposal, UpgradeConsent,
};
use ed25519_dalek::SigningKey;

use crate::bundle::{BundledResource, WebBundleBuilder};
use crate::distribution::{ReleaseRecord, VerifiedDistribution, release_record_for};
use crate::monitor::NativeReferenceMonitor;
use crate::swbn::{SignedWebBundleId, VerifiedSignedBundle, sign, verify};

/// A log of release entries, with real proofs.
pub struct FixtureLog {
    tree: MerkleTree,
    entries: Vec<Vec<u8>>,
}

impl FixtureLog {
    /// An empty log.
    pub fn new() -> Self {
        Self {
            tree: MerkleTree::new(),
            entries: Vec::new(),
        }
    }

    /// Append an entry and return its leaf index.
    pub fn append(&mut self, entry: &ReleaseLogEntry) -> u64 {
        let bytes = entry.canonical_bytes();
        let index = self.entries.len() as u64;
        self.tree.append(&bytes);
        self.entries.push(bytes);
        index
    }

    /// The current checkpoint.
    pub fn checkpoint(&self) -> LogCheckpoint {
        LogCheckpoint {
            tree_size: self.entries.len() as u64,
            root: self.tree.root(),
        }
    }

    /// The inclusion proof for leaf `index`.
    pub fn inclusion_proof_for(&self, index: u64) -> Vec<[u8; 32]> {
        self.tree
            .inclusion_proof(index)
            .expect("a leaf index inside the tree has a proof")
    }

    /// The consistency proof from a tree of `old_size` entries.
    pub fn consistency_proof_from(&self, old_size: u64) -> Vec<[u8; 32]> {
        self.tree
            .consistency_proof(old_size)
            .expect("a prefix size has a consistency proof")
    }

    /// The index of `entry`, if it is in this log.
    pub fn index_of(&self, entry: &ReleaseLogEntry) -> Option<u64> {
        let bytes = entry.canonical_bytes();
        self.entries.iter().position(|candidate| *candidate == bytes).map(|i| i as u64)
    }

    /// A record for `entry` proving inclusion at `self.checkpoint()` and
    /// consistency from `pinned`.
    pub fn record(
        &self,
        entry: &ReleaseLogEntry,
        pinned: &LogCheckpoint,
    ) -> UnverifiedReleaseRecord {
        let index = self
            .index_of(entry)
            .expect("the entry must be in this log for a record to exist");
        UnverifiedReleaseRecord::new(
            entry.canonical_bytes(),
            index,
            self.checkpoint(),
            self.tree
                .inclusion_proof(index)
                .expect("an entry in the tree has an inclusion proof"),
            self.tree
                .consistency_proof(pinned.tree_size)
                .expect("the pinned size is a prefix of this tree"),
        )
    }
}

impl Default for FixtureLog {
    fn default() -> Self {
        Self::new()
    }
}

/// One release: a signed bundle, its distribution record and its log entry.
pub struct FixtureRelease {
    version: String,
    swbn: Vec<u8>,
    record: ReleaseRecord,
    distribution: VerifiedDistribution,
    entry: ReleaseLogEntry,
    /// The same release as M23 sees it: the artifact hash is the **native store
    /// hash**, not the IWA measurement.
    ///
    /// Two entries for one release, because the two chains identify artifacts in
    /// two namespaces and one entry cannot be in both. A fixture that tried to
    /// share one is what produced this crate's first real defect.
    native_entry: ReleaseLogEntry,
    bundle_id: SignedWebBundleId,
    pinned_checkpoint: LogCheckpoint,
}

impl FixtureRelease {
    /// The `.swbn` bytes.
    pub fn swbn(&self) -> &[u8] {
        &self.swbn
    }

    /// The release record a publisher would log.
    pub fn record(&self) -> &ReleaseRecord {
        &self.record
    }

    /// The verified distribution.
    pub fn distribution(&self) -> &VerifiedDistribution {
        &self.distribution
    }

    /// The log entry.
    pub fn entry(&self) -> &ReleaseLogEntry {
        &self.entry
    }

    /// The bundle id, and therefore the origin.
    pub fn bundle_id(&self) -> &SignedWebBundleId {
        &self.bundle_id
    }

    /// The version.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Verify the bundle through the production verifier.
    ///
    /// Re-verified rather than cached, because a cached `VerifiedSignedBundle`
    /// would be a value the fixture asserted rather than one the code produced.
    pub fn verified_bundle(&self) -> VerifiedSignedBundle {
        verify(&self.swbn).expect("a fixture release verifies")
    }

    /// A log record for this release, against the fixture's pinned checkpoint.
    pub fn log_record(&self, log: &FixtureLog) -> UnverifiedReleaseRecord {
        log.record(&self.entry, &self.pinned_checkpoint)
    }

    /// A log record for this release's **native** entry, for M23's chain.
    pub fn native_log_record(&self, log: &FixtureLog) -> UnverifiedReleaseRecord {
        log.record(&self.native_entry, &self.pinned_checkpoint)
    }

    /// The native log entry.
    pub fn native_entry(&self) -> &ReleaseLogEntry {
        &self.native_entry
    }

    /// The record a publisher of an **unlogged** release can actually produce:
    /// the honest entry bytes, the log's real current checkpoint, a real
    /// consistency proof from the pinned checkpoint — and an inclusion proof it
    /// does not have.
    ///
    /// # Why the proof is another entry's rather than garbage
    ///
    /// A random byte string would be refused by anything, including a verifier
    /// that only checked the proof's *shape*. Borrowing the proof for a leaf
    /// that genuinely is in the tree gives a proof of the right length, made of
    /// real node hashes, for the right tree — so the only thing wrong with it is
    /// that it proves a different leaf. That is what a publisher serving an
    /// unlogged release is actually holding.
    pub fn unlogged_record(&self, log: &FixtureLog) -> UnverifiedReleaseRecord {
        UnverifiedReleaseRecord::new(
            self.entry.canonical_bytes(),
            0,
            log.checkpoint(),
            log.inclusion_proof_for(0),
            log.consistency_proof_from(self.pinned_checkpoint.tree_size),
        )
    }

    /// The checkpoint this release's records prove consistency from.
    pub fn pinned_checkpoint(&self) -> LogCheckpoint {
        self.pinned_checkpoint
    }
}

/// The whole fixture: a signing key, a store root, a log, and a pin.
pub struct IwaFixture {
    signing: SigningKey,
    native: NativeRootFixture,
    log: FixtureLog,
    pinned_checkpoint: LogCheckpoint,
    verifier_hash: String,
}

impl IwaFixture {
    /// A fresh fixture.
    ///
    /// The log starts with one unrelated entry so the pinned checkpoint is a
    /// non-empty tree: a consistency proof from an empty log is trivially valid,
    /// which would make every "extends the pinned checkpoint" verdict vacuous.
    /// That is axis 5 applied to a fixture — the thing the standard calls
    /// censusing your instruments.
    pub fn new() -> Self {
        let mut log = FixtureLog::new();
        log.append(&ReleaseLogEntry {
            artifact_hash: "0".repeat(64),
            artifact_name: "an unrelated earlier release".into(),
            version: "0.0.1".into(),
            signing_identity: "fixture-publisher".into(),
        });
        let pinned_checkpoint = log.checkpoint();
        assert_eq!(
            pinned_checkpoint.tree_size, 1,
            "the pinned checkpoint must be non-empty, or consistency is vacuous"
        );
        let native = NativeRootFixture::new();
        let verifier_hash = fixture_hash("v");
        native.install(&verifier_hash);
        Self {
            signing: SigningKey::from_bytes(&[0x2a; 32]),
            native,
            log,
            pinned_checkpoint,
            verifier_hash,
        }
    }

    /// The signing key's bundle id.
    pub fn bundle_id(&self) -> SignedWebBundleId {
        SignedWebBundleId::from_public_key(&self.signing.verifying_key())
    }

    /// The log.
    pub fn log(&self) -> &FixtureLog {
        &self.log
    }

    /// The checkpoint the fixture pins.
    pub fn pinned_checkpoint(&self) -> LogCheckpoint {
        self.pinned_checkpoint
    }

    /// Build, sign and log a release at `version`.
    pub fn release(&mut self, version: &str) -> FixtureRelease {
        self.release_signed_by(version, None)
    }

    /// Build, sign and log a release at `version`, signed by `key` when given.
    ///
    /// The `Some` case is what makes "a validly signed bundle from **another
    /// developer**" drivable: the bundle verifies, and its origin is a different
    /// origin, which is the whole content of the origin-is-the-key claim.
    pub fn release_signed_by(&mut self, version: &str, key: Option<&SigningKey>) -> FixtureRelease {
        let signing = key.unwrap_or(&self.signing);
        let mut builder = WebBundleBuilder::new();
        builder.push(BundledResource::new(
            "/index.html",
            "text/html;charset=utf-8",
            format!("<!doctype html><title>ah byos executor {version}</title>").into_bytes(),
        ));
        builder.push(BundledResource::new(
            "/.well-known/manifest.webmanifest",
            "application/manifest+json",
            format!(
                r#"{{"name":"ah byos executor","version":"{version}","start_url":"/index.html"}}"#
            )
            .into_bytes(),
        ));
        let web_bundle = builder.build().expect("the fixture bundle builds");
        let swbn = sign(signing, &web_bundle);
        let record =
            release_record_for(&swbn, format!("sig-{version}"), format!("deriv-{version}"));
        let distribution = crate::distribution::verify_distribution(&record, &swbn)
            .expect("a fixture release's own record verifies against its own bytes");
        let entry = ReleaseLogEntry {
            artifact_hash: distribution.measurement_hex(),
            artifact_name: "ah-byos-executor.swbn".into(),
            version: version.to_string(),
            signing_identity: "fixture-publisher".into(),
        };
        self.log.append(&entry);
        // The same release in M23's namespace. Derived here rather than by the
        // caller so the two entries cannot drift apart.
        let native_hash: String = distribution
            .measurement_hex()
            .bytes()
            .take(ah_native_root::measurement::STORE_HASH_LEN)
            .map(|byte| {
                let alphabet = ah_native_root::measurement::NIX_BASE32_ALPHABET;
                alphabet[usize::from(byte) % alphabet.len()] as char
            })
            .collect();
        let native_entry = ReleaseLogEntry {
            artifact_hash: native_hash.clone(),
            artifact_name: format!("{native_hash}-ah"),
            version: version.to_string(),
            signing_identity: String::new(),
        };
        self.log.append(&native_entry);
        FixtureRelease {
            version: version.to_string(),
            swbn,
            record,
            distribution,
            entry,
            native_entry,
            bundle_id: SignedWebBundleId::from_public_key(&signing.verifying_key()),
            pinned_checkpoint: self.pinned_checkpoint,
        }
    }

    /// The **native store hash** standing for `release`'s artifact.
    ///
    /// # Why a derivation and not the release's own measurement
    ///
    /// Two namespaces, and conflating them was a real defect this crate's tests
    /// caught. A release measures as `sha256(canonical .swbn bytes)` — 64 hex
    /// characters. A Nix store hash is 32 **nixbase32** characters, and
    /// `measure_store_path` refuses anything else by parsing the path's own
    /// name. So the fixture maps one onto the other injectively: each hex digit
    /// of the first 32 picks a character of the nixbase32 alphabet, so two
    /// releases give two store hashes and the same release always gives the
    /// same one.
    pub fn store_hash_for(&self, release: &FixtureRelease) -> String {
        let measurement = release.distribution.measurement_hex();
        measurement
            .bytes()
            .take(ah_native_root::measurement::STORE_HASH_LEN)
            .map(|byte| {
                let index =
                    usize::from(byte) % ah_native_root::measurement::NIX_BASE32_ALPHABET.len();
                ah_native_root::measurement::NIX_BASE32_ALPHABET[index] as char
            })
            .collect()
    }

    /// The pin policy naming `release` as the pinned application.
    ///
    /// The app pin is the **native store hash** derived from the release (see
    /// [`Self::store_hash_for`]), because this policy is M23's and M23 pins
    /// store paths. The release's own measurement is what
    /// [`crate::downgrade::PinnedIwaRelease`] pins, and the two are deliberately
    /// separate fields of two separate types.
    pub fn pin_policy(&self, release: &FixtureRelease) -> PinnedPolicy {
        let mut policy = fixture_policy(
            &self.store_hash_for(release),
            &self.verifier_hash,
            self.pinned_checkpoint,
        );
        policy.verifier_path =
            self.native.store_root().path().join(format!("{}-ah", self.verifier_hash));
        policy
    }

    /// The externally measured verifier artifact.
    pub fn verifier_measurement(&self) -> ExternalMeasurement {
        self.native.measure_installed(&self.verifier_hash)
    }

    /// A monitor pinned by a policy naming `release`, through the production
    /// chain.
    pub fn monitor(&self, release: &FixtureRelease) -> NativeReferenceMonitor {
        let store = FixturePinStore::new(self.pin_policy(release));
        let verifier = PinnedVerifier::load(
            store.load().expect("the fixture policy loads"),
            &self.verifier_measurement(),
        )
        .expect("the fixture verifier is pinned");
        NativeReferenceMonitor::new(verifier)
    }

    /// The pin a client holds for `release`.
    pub fn pinned_release(&self, release: &FixtureRelease) -> crate::downgrade::PinnedIwaRelease {
        crate::downgrade::PinnedIwaRelease {
            pinned_bundle_id: release.bundle_id.clone(),
            pinned_measurement: release.distribution.measurement_hex(),
            pinned_checkpoint: self.pinned_checkpoint,
        }
    }

    /// A consent record from the fixture policy's authority for `release`'s
    /// **native** artifact — M23's namespace.
    pub fn consent(&self, release: &FixtureRelease) -> UpgradeConsent {
        fixture_consent(&self.store_hash_for(release))
    }

    /// A consent record from the fixture policy's authority for `release`'s
    /// **IWA measurement** — the namespace [`crate::downgrade`] works in.
    ///
    /// Two helpers rather than one, because the two consents name two different
    /// things and a single helper would be the one-`String`-for-two-spaces shape
    /// that produced a real defect here.
    pub fn iwa_consent(&self, release: &FixtureRelease) -> crate::downgrade::IwaUpgradeConsent {
        crate::downgrade::IwaUpgradeConsent {
            authority: ah_native_root::policy::ConsentAuthority::User {
                account: "fixture-user".into(),
            },
            measurement: release.distribution.measurement_hex(),
        }
    }

    /// Run M23's whole chain to consent to `upgraded` on an installation pinned
    /// to `pinned`, returning the authorization.
    ///
    /// Goes through the production chain — load the policy, measure the
    /// verifier, `PinnedVerifier::load`, `validate_upgrade`, `with_consent`,
    /// `authorize_pin_write` — because there is no constructor that would let it
    /// shortcut, and because the premise the monitor's independence rests on is a
    /// property of that chain.
    pub fn consent_to(
        &self,
        pinned: &FixtureRelease,
        upgraded: &FixtureRelease,
    ) -> PinWriteAuthorization {
        self.consented_upgrade_and_authorization(pinned, upgraded).1
    }

    /// The consented upgrade for `upgraded`, plus the authorization it mints.
    pub fn consented_upgrade_and_authorization(
        &self,
        pinned: &FixtureRelease,
        upgraded: &FixtureRelease,
    ) -> (ConsentedUpgrade, PinWriteAuthorization) {
        let policy = self.pin_policy(pinned);
        let authority = policy.consent_authority.clone();
        let store = FixturePinStore::new(policy);
        let verifier = PinnedVerifier::load(
            store.load().expect("the fixture policy loads"),
            &self.verifier_measurement(),
        )
        .expect("the fixture verifier is pinned");
        // The candidate artifact has to be in the fixture store root so the
        // production measurer can measure it, under the NATIVE store hash the
        // release maps to — which is what `install` arranges.
        let candidate_hash = self.store_hash_for(upgraded);
        let candidate = self.native.install(&candidate_hash);
        let proposal = UpdateProposal {
            candidate_path: candidate,
            claimed_hash: ah_native_root::measurement::SelfReportedHash::new(
                candidate_hash.clone(),
            ),
            record: upgraded.native_log_record(&self.log),
        };
        let validated = verifier
            .validate_upgrade(self.native.store_root(), proposal)
            .expect("the fixture upgrade validates");
        let consented = validated
            .with_consent(&authority, &self.consent(upgraded))
            .expect("the fixture authority consents");
        let authorization = consented.clone().authorize_pin_write();
        (consented, authorization)
    }

    /// A **fork** of the log: a second history that shares no prefix beyond the
    /// pinned checkpoint, in which the same releases are genuinely included.
    ///
    /// The distinguishing fixture for "inclusion is checked against the pinned
    /// checkpoint". A record from this log carries a valid proof **against this
    /// log's own checkpoint**, so a monitor reading the record's checkpoint would
    /// accept it.
    pub fn forked_log(&self) -> FixtureLog {
        let mut fork = FixtureLog::new();
        fork.append(&ReleaseLogEntry {
            artifact_hash: "f".repeat(64),
            artifact_name: "a different first entry".into(),
            version: "0.0.1".into(),
            signing_identity: "fixture-publisher".into(),
        });
        for bytes in self.log.entries.iter().skip(1) {
            fork.tree.append(bytes);
            fork.entries.push(bytes.clone());
        }
        fork
    }

    /// The store root, for a test that needs to install an artifact.
    pub fn native(&self) -> &NativeRootFixture {
        &self.native
    }
}

impl Default for IwaFixture {
    fn default() -> Self {
        Self::new()
    }
}

/// A checkpoint root of all-`byte`, for a test that needs a root that is not any
/// real tree's.
///
/// `[u8; 32]` spelled out rather than through a type alias, so this fixture does
/// not need a name from `platform/`.
pub fn fixture_root_hash(byte: u8) -> [u8; 32] {
    [byte; 32]
}
