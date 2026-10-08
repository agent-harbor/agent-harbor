// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! Fixtures for driving the native root of trust, for this crate's own tests and
//! for the integration tests in `tests/`.
//!
//! # These fixtures are instruments, so they are censused
//!
//! The campaign's standard requires test doubles to be mutated like production
//! code, because every verdict was measured with them. Two things here carry
//! decisions and are therefore probed by rows of their own:
//!
//! * [`NativeRootFixture::install`] creates a real directory at a real path, so
//!   the measurement a fixture produces comes from the same
//!   [`crate::measurement::measure_store_path`] production uses. There is no
//!   "fake measurer" — a double in the measurement path would be the
//!   self-attestation this milestone exists to refuse, one level out.
//! * [`crate::policy::FixturePinStore`] reports
//!   [`crate::policy::StoreProvenance::Fixture`] and **counts commits**, so a
//!   refusal can be shown not to have written a pin.
//!
//! The one thing waived is the store root's writability check — a temporary
//! directory is writable by the test process by construction. The waiver is not
//! silent: [`crate::measurement::StoreRoot::for_fixture`] stamps every
//! measurement it produces, and
//! [`crate::verifier::PinnedVerifier::load`] refuses to pair a fixture
//! measurement with a real policy or a real measurement with a fixture policy.
//! So the waiver cannot be used to admit a real artifact.
//!
//! # This module is NOT in a default build (M24, closing M23 residual 8)
//!
//! M23 declared `pub mod test_support;` with no `#[cfg(test)]` and no feature
//! gate, so [`NativeRootFixture::measure`] — a `pub` function taking a
//! **caller-chosen** hash string and returning an
//! [`crate::measurement::ExternalMeasurement`] — shipped in the `ah` binary,
//! and `tempfile` was a regular dependency to match.
//!
//! M24 puts the module behind a `test-support` feature with `tempfile`
//! optional. Gating this module **alone** would not have delivered the
//! property, because [`crate::measurement::StoreRoot::for_fixture`] plus three
//! lines of `mkdir` reaches the same place — so the constructor that *stamps* a
//! measurement as a fixture is gated too, and with it
//! [`crate::policy::FixturePinStore`], the only producer of a
//! fixture-provenance policy. In the build that ships as `ah` there is
//! therefore no `pub` route at all from a string to an
//! `ExternalMeasurement`, and the containment is structural rather than three
//! deletable runtime cross-checks.
//!
//! Asserted from a **build** rather than from a run, because no runtime
//! assertion can express the absence of a symbol:
//! `crates/ah-native-root/tests/tpwi_m24_fixture_gating.rs` drives `cargo` twice
//! over `crates/ah-native-root-gate-probe/src/main.rs` with the feature as the
//! one variable, asserts the failure **names** `test_support`, and runs the
//! feature-enabled binary so the positive control shows the route exists there.

use std::fs;
use std::path::PathBuf;

use tempfile::TempDir;

use crate::device_secret::{DeviceSeed, MeasuredNativeRoot, SeedProvenance};
use crate::measurement::{ExternalMeasurement, StoreRoot, measure_store_path};
use crate::policy::{ConsentAuthority, PinnedPolicy};
use crate::verifier::{PinnedVerifier, UpgradeConsent};

/// A 32-character nixbase32 hash built from a tag, so fixtures can name
/// artifacts readably.
///
/// The tag characters are checked against the alphabet, so a fixture cannot
/// accidentally use `e`, `o`, `u` or `t` and then wonder why the measurement
/// refused.
pub fn fixture_hash(tag: &str) -> String {
    assert!(!tag.is_empty(), "a fixture hash needs a tag");
    for byte in tag.bytes() {
        assert!(
            crate::measurement::NIX_BASE32_ALPHABET.contains(&byte),
            "`{}` is not in the nixbase32 alphabet, so a fixture using it would be refused by \
             the parser rather than by the check under test",
            byte as char
        );
    }
    tag.bytes()
        .cycle()
        .take(crate::measurement::STORE_HASH_LEN)
        .map(|b| b as char)
        .collect()
}

/// A fixture store root in a temporary directory, with helpers to install and
/// measure artifacts.
pub struct NativeRootFixture {
    dir: TempDir,
    root: StoreRoot,
}

impl Default for NativeRootFixture {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeRootFixture {
    /// A fresh fixture store.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir for the fixture store");
        let root = StoreRoot::for_fixture(dir.path());
        Self { dir, root }
    }

    /// The store root.
    pub fn store_root(&self) -> &StoreRoot {
        &self.root
    }

    /// Install an artifact at `<store>/<hash>-ah/bin/ah` and return the binary's
    /// path.
    ///
    /// The bytes are deliberately *not* the hash: the measurement is the
    /// externally assigned path name, and writing a content digest here would
    /// quietly make these fixtures test a different mechanism.
    pub fn install(&self, hash: &str) -> PathBuf {
        let entry = self.dir.path().join(format!("{hash}-ah"));
        fs::create_dir_all(entry.join("bin")).expect("create store entry");
        let bin = entry.join("bin/ah");
        fs::write(&bin, format!("an artifact that does not know it is {hash}"))
            .expect("write artifact");
        bin
    }

    /// Install `hash` and measure it, through the production measurer.
    pub fn measure(&self, hash: &str) -> ExternalMeasurement {
        let bin = self.install(hash);
        measure_store_path(&self.root, bin).expect("the fixture store measures")
    }

    /// Measure an already-installed artifact without reinstalling it.
    pub fn measure_installed(&self, hash: &str) -> ExternalMeasurement {
        measure_store_path(&self.root, self.dir.path().join(format!("{hash}-ah")))
            .expect("the artifact is installed")
    }
}

/// A non-degenerate fixture device seed derived from `byte`.
///
/// Every distinct `byte` gives a distinct seed, so a fixture that needs "two
/// different devices" gets one without tripping the constant-block refusal.
pub fn fixture_seed(byte: u8) -> DeviceSeed {
    let mut bytes = vec![byte; crate::device_secret::MIN_DEVICE_SEED_LEN];
    bytes[0] ^= 0x01;
    DeviceSeed::new(bytes, SeedProvenance::Fixture).expect("a varied fixture seed")
}

/// A policy pinning `app` and `verifier`, with a user consent authority and the
/// given log checkpoint.
///
/// `verifier_path` defaults to `<verifier>-ah`, relative, because a fixture that
/// does not go through [`crate::launch`] never resolves it. Tests that do go
/// through the launch path build the policy themselves with a real path.
pub fn fixture_policy(
    app: &str,
    verifier: &str,
    log_checkpoint: crate::log::LogCheckpoint,
) -> PinnedPolicy {
    PinnedPolicy {
        pinned_app_hash: app.to_string(),
        pinned_verifier_hash: verifier.to_string(),
        verifier_path: PathBuf::from(format!("{verifier}-ah")),
        log_checkpoint,
        consent_authority: ConsentAuthority::User {
            account: "fixture-user".into(),
        },
        required_signing_identity: None,
    }
}

/// A consent record from the fixture policy's authority for `artifact_hash`.
pub fn fixture_consent(artifact_hash: &str) -> UpgradeConsent {
    UpgradeConsent {
        authority: ConsentAuthority::User {
            account: "fixture-user".into(),
        },
        artifact_hash: artifact_hash.to_string(),
    }
}

/// A [`MeasuredNativeRoot`] for the artifact tagged `tag`, through the whole
/// real chain: install, measure, load the pinned verifier, authorize, construct.
///
/// Used by tests that need a device-secret source and are not themselves about
/// the gate. It cannot shortcut the gate — there is no constructor that would
/// let it.
pub fn fixture_root(tag: &str, seed: DeviceSeed) -> MeasuredNativeRoot {
    let fixture = NativeRootFixture::new();
    let app = fixture_hash(tag);
    let verifier = fixture_hash("v");
    let measured = fixture.measure(&app);
    let verifier_measured = fixture.measure(&verifier);
    let store = crate::policy::FixturePinStore::new(fixture_policy(
        &app,
        &verifier,
        crate::log::LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));
    let pinned = PinnedVerifier::load(
        crate::policy::PinPolicyStore::load(&store).expect("fixture policy loads"),
        &verifier_measured,
    )
    .expect("the fixture verifier is pinned");
    let clearance = pinned.authorize_unwrap(&measured, None).expect("the fixture app is pinned");
    MeasuredNativeRoot::new(clearance, seed).expect("fixture measurement and fixture seed")
}
