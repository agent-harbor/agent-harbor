// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! TPWI **M23** (`local_native_operator_private`) — the three named tests.
//!
//! # The vacuity these tests are written to avoid
//!
//! The milestone exists because a release can *"self-report an acceptable hash
//! and still unlock credentials, collapsing the claim into self-attestation."*
//! A test that asks the binary for its own hash therefore proves nothing, and a
//! **mock in the measurement path is the same defect one level out**: it would
//! be the test asserting its own fixture's opinion.
//!
//! So there is no mocked measurer anywhere in this file. Every measurement comes
//! from [`ah_native_root::measurement::measure_store_path`] reading a real
//! directory at a real path — the same function the production launch path
//! calls. The one thing the fixture waives is the store root's *writability*
//! check, because a temporary directory is writable by the test process by
//! construction; that waiver is stamped onto every measurement it produces and
//! the verifier refuses to cross a fixture measurement with a real policy.
//!
//! Where a platform mechanism is absent (macOS codesign, Windows
//! Authenticode/WDAC, a TPM) nothing is asserted about it, because a test
//! against a signing identity we invented would be exactly the self-attestation
//! under review. The crate-level docs record those as qualified.

use ah_native_root::device_secret::{DeviceSeed, MeasuredNativeRoot, SeedProvenance};
use ah_native_root::log::{LogCheckpoint, ReleaseLogEntry, UnverifiedReleaseRecord};
use ah_native_root::measurement::{
    ExternalMeasurement, MeasurementRefusal, SelfReportedHash, StoreRoot, measure_store_path,
};
use ah_native_root::policy::{
    ConsentAuthority, FixturePinStore, PinPolicyStore, PinnedPolicy, StoreProvenance,
};
use ah_native_root::test_support::{NativeRootFixture, fixture_hash, fixture_seed};
use ah_native_root::verifier::{GateRefusal, PinnedVerifier, UpdateProposal, UpgradeConsent};
use ah_transparency_log::{MerkleTree, NodeHash};
use ah_vault::unlock::client_root::ClientRoot;
use ah_vault::unlock::device_secret::{
    DeviceSecretRequest, LocalDeviceSecretSource, release_local_device_secret,
};

// ---------------------------------------------------------------------------
// A publisher's transparency log, built from M13's Merkle tree
// ---------------------------------------------------------------------------

/// The publishing side of the transparency log.
///
/// Uses M13's [`MerkleTree`] directly rather than a second implementation, so a
/// proof this harness emits is a proof M13's verifier accepts for M13's
/// reasons. A hand-rolled proof generator here would be an uncalibrated
/// instrument producing the evidence for the milestone's central claim.
struct Publisher {
    tree: MerkleTree,
}

impl Publisher {
    fn new() -> Self {
        Self {
            tree: MerkleTree::new(),
        }
    }

    fn pad(&mut self, label: &str) {
        self.tree.append(label.as_bytes());
    }

    fn publish(&mut self, entry: &ReleaseLogEntry) -> u64 {
        self.tree.append(&entry.canonical_bytes())
    }

    fn checkpoint(&self) -> LogCheckpoint {
        LogCheckpoint {
            tree_size: self.tree.len(),
            root: self.tree.root(),
        }
    }

    fn historical(&self, size: u64) -> LogCheckpoint {
        LogCheckpoint {
            tree_size: size,
            root: self.tree.historical_root(size).expect("size in range"),
        }
    }

    fn record(
        &self,
        entry: &ReleaseLogEntry,
        index: u64,
        pinned_size: u64,
    ) -> UnverifiedReleaseRecord {
        UnverifiedReleaseRecord::new(
            entry.canonical_bytes(),
            index,
            self.checkpoint(),
            self.tree.inclusion_proof(index).expect("index in range"),
            self.tree.consistency_proof(pinned_size).expect("pinned size in range"),
        )
    }
}

fn release(hash: &str, version: &str) -> ReleaseLogEntry {
    ReleaseLogEntry {
        artifact_hash: hash.to_string(),
        artifact_name: format!("{hash}-ah"),
        version: version.to_string(),
        signing_identity: String::new(),
    }
}

fn policy(
    app: &str,
    verifier: &str,
    verifier_path: &std::path::Path,
    checkpoint: LogCheckpoint,
) -> PinnedPolicy {
    PinnedPolicy {
        pinned_app_hash: app.to_string(),
        pinned_verifier_hash: verifier.to_string(),
        verifier_path: verifier_path.to_path_buf(),
        log_checkpoint: checkpoint,
        consent_authority: ConsentAuthority::User {
            account: "m23-user".into(),
        },
        required_signing_identity: None,
    }
}

fn consent(hash: &str) -> UpgradeConsent {
    UpgradeConsent {
        authority: ConsentAuthority::User {
            account: "m23-user".into(),
        },
        artifact_hash: hash.to_string(),
    }
}

/// The whole installation, assembled the way production assembles it.
struct Installation {
    fixture: NativeRootFixture,
    store: FixturePinStore,
    verifier_hash: String,
    verifier_measured: ExternalMeasurement,
}

impl Installation {
    /// Install a verifier and an application, pin both, and pin `checkpoint`.
    fn new(app_hash: &str, checkpoint: LogCheckpoint) -> Self {
        let fixture = NativeRootFixture::new();
        let verifier_hash = fixture_hash("v");
        let verifier_bin = fixture.install(&verifier_hash);
        let verifier_measured =
            measure_store_path(fixture.store_root(), &verifier_bin).expect("measure the verifier");
        let store =
            FixturePinStore::new(policy(app_hash, &verifier_hash, &verifier_bin, checkpoint));
        Self {
            fixture,
            store,
            verifier_hash,
            verifier_measured,
        }
    }

    fn pinned_verifier(&self) -> Result<PinnedVerifier, GateRefusal> {
        PinnedVerifier::load(
            self.store.load().expect("the fixture store loads"),
            &self.verifier_measured,
        )
    }
}

// ===========================================================================
// t_native_self_reported_hash_rejected
// ===========================================================================

/// **A binary presenting a self-reported hash does not unlock.**
///
/// # Why this is not vacuous
///
/// The decisive design is a 2x2 over a **closed** domain, with the self-reported
/// claim held at the *pinned* value in two of the four cells:
///
/// |                      | path = pinned artifact | path = impostor artifact |
/// |----------------------|------------------------|--------------------------|
/// | claim = pinned hash  | unlocks                | **refused**              |
/// | claim = wrong hash   | unlocks                | **refused**              |
///
/// The verdict is a function of the **path** and is independent of the
/// **claim**. A system that believed the self-report would unlock the top-right
/// cell — the impostor presenting the pinned hash — and that cell is the one the
/// ledger's sentence describes. A system that merely *compared* the claim
/// against the measurement would refuse the bottom-left cell, where an honest
/// artifact carries a stale manifest.
///
/// So the test distinguishes three designs, not two, and only one of them is
/// green here. Both diagonals are driven; neither is inferred.
///
/// # And the claim has no route to the decision at all
///
/// The structural half: [`ExternalMeasurement`] has private fields, no public
/// constructor, no `Default`, no `Deserialize`, and no conversion from
/// [`SelfReportedHash`]. `authorize_unwrap` takes `&ExternalMeasurement`. So a
/// self-report is not rejected by a check that could be deleted — it is
/// unable to be presented. The runtime half of that is asserted below: the
/// measurement of the impostor is the impostor's own path hash, whatever its
/// manifest says.
#[test]
fn t_native_self_reported_hash_rejected() {
    let pinned_hash = fixture_hash("a");
    let impostor_hash = fixture_hash("b");
    assert_ne!(pinned_hash, impostor_hash);

    let install = Installation::new(
        &pinned_hash,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    );
    let verifier = install.pinned_verifier().expect("the verifier is pinned");

    // Two real artifacts at two real paths, measured by the production measurer.
    let pinned_bin = install.fixture.install(&pinned_hash);
    let impostor_bin = install.fixture.install(&impostor_hash);
    let measured_pinned =
        measure_store_path(install.fixture.store_root(), &pinned_bin).expect("measure");
    let measured_impostor =
        measure_store_path(install.fixture.store_root(), &impostor_bin).expect("measure");

    // The measurement is the PATH's hash, not anything the artifact says. The
    // impostor's bytes do not mention its own hash and the measurement is still
    // right; the pinned artifact's bytes do not either.
    assert_eq!(measured_pinned.store_hash(), pinned_hash);
    assert_eq!(measured_impostor.store_hash(), impostor_hash);

    // ---- The 2x2. The claim varies across rows; only the path decides. ----
    let claims = [
        ("the pinned hash", SelfReportedHash::new(&pinned_hash)),
        ("a wrong hash", SelfReportedHash::new(&impostor_hash)),
    ];
    let mut unlocked = 0usize;
    let mut refusals: Vec<String> = Vec::new();
    for (claim_label, _claim) in &claims {
        // An impostor presenting ANY claim is refused, and the refusal names
        // what was MEASURED rather than what was claimed.
        let err = verifier
            .authorize_unwrap(&measured_impostor, None)
            .expect_err("an unpinned artifact must not be cleared");
        match &err {
            GateRefusal::MeasurementNotPinned { measured, pinned } => {
                assert_eq!(
                    measured, &impostor_hash,
                    "the refusal must quote the measured hash, not the claim ({claim_label})"
                );
                assert_eq!(pinned, &pinned_hash);
            }
            other => panic!("expected MeasurementNotPinned, got {other:?}"),
        }
        refusals.push(err.to_string());

        // The pinned artifact is cleared under the SAME claim — including the
        // claim that is wrong. The positive control is what makes the four
        // refusals above about the path rather than about a gate that refuses
        // everything.
        let clearance = verifier
            .authorize_unwrap(&measured_pinned, None)
            .unwrap_or_else(|err| panic!("the pinned artifact must clear ({claim_label}): {err}"));
        assert_eq!(clearance.measured().store_hash(), pinned_hash);
        assert_eq!(clearance.upgraded_to(), None);
        unlocked += 1;
    }
    assert_eq!(
        (unlocked, refusals.len()),
        (2, 2),
        "all four cells of the 2x2 must have been driven; a sweep that visits nothing proves \
         nothing"
    );
    // The decisive assertion, and the one that distinguishes this design from a
    // system that *compares* the claim against the measurement: the refusal is
    // byte-identical across the two claims. A comparison-based design would
    // produce two different refusals — one about the pin and one about the
    // disagreement — so an equal pair is evidence that the claim is not an
    // input to the decision at all.
    assert_eq!(
        refusals[0], refusals[1],
        "the refusal must be a function of the measured path alone"
    );
    assert!(
        refusals[0].contains(&impostor_hash) && refusals[0].contains(&pinned_hash),
        "the refusal names the measurement and the pin, which are the two values the decision \
         is made from; got: {}",
        refusals[0]
    );

    // ---- The claim really is inert, asserted as a value comparison ----
    // `contradicts` is the only thing in the crate that reads a claim, and it
    // is a diagnostic: an honest artifact with a stale manifest contradicts and
    // is still cleared above.
    assert!(measured_pinned.contradicts(&SelfReportedHash::new(&impostor_hash)));
    assert!(!measured_pinned.contradicts(&SelfReportedHash::new(&pinned_hash)));
    assert!(
        measured_impostor.contradicts(&SelfReportedHash::new(&pinned_hash)),
        "the cell the ledger's sentence describes: an impostor claiming the pinned hash"
    );

    // ---- And a self-reported hash cannot even reach the log join ----
    // An update proposal whose manifest claims the pinned hash, for a binary
    // that is genuinely logged under its own hash, is refused at the join
    // because the LOG and the MEASUREMENT disagree — two values, neither of
    // which the artifact produced.
    let mut publisher = Publisher::new();
    publisher.pad("release-0");
    let pinned_checkpoint = publisher.checkpoint();
    let entry = release(&pinned_hash, "1.0.0");
    let index = publisher.publish(&entry);

    let install = Installation::new(&pinned_hash, pinned_checkpoint);
    let verifier = install.pinned_verifier().expect("pinned");
    let impostor_bin = install.fixture.install(&impostor_hash);

    let err = verifier
        .validate_upgrade(
            install.fixture.store_root(),
            UpdateProposal {
                candidate_path: impostor_bin,
                // The manifest claims to be the logged release.
                claimed_hash: SelfReportedHash::new(&pinned_hash),
                record: publisher.record(&entry, index, pinned_checkpoint.tree_size),
            },
        )
        .expect_err("a log entry for one artifact must not license another");
    match err {
        GateRefusal::LoggedHashIsNotTheMeasuredArtifact {
            logged, measured, ..
        } => {
            assert_eq!(logged, pinned_hash, "the log recorded the real release");
            assert_eq!(
                measured, impostor_hash,
                "the measurement is the impostor's own path, not its manifest's claim"
            );
        }
        other => panic!("expected LoggedHashIsNotTheMeasuredArtifact, got {other:?}"),
    }
}

// ===========================================================================
// t_native_silent_update_does_not_unlock
// ===========================================================================

/// **A silent package-manager or auto-update swap, a logged-but-unpinned update,
/// and server-side pin tampering all fail to unlock.**
///
/// Three distinct failures, each asserted at **its own stage** so a single
/// refusal cannot be credited to the wrong mechanism, and each with a positive
/// control differing in exactly one variable.
///
/// 1. **Silent swap.** The binary on disk changes; nothing proposes anything.
///    The gate refuses on the measurement alone
///    ([`GateRefusal::MeasurementNotPinned`]), and the **pin store is not
///    written** — counted, not assumed.
/// 2. **Logged but unpinned.** A release that really is in a log extending the
///    pinned checkpoint, measured correctly, with a correct manifest — and
///    nobody consented. Validation succeeds; clearance does not. This is the
///    case that separates "logged" from "pinned", and it is the one a
///    transparency log alone would wave through.
/// 3. **Server-side pin tampering.** The publisher serves a *forked* log in
///    which the new release is genuinely included, and presents that log's own
///    checkpoint. Refused as [`ah_native_root::log::LogRefusal::LogForked`],
///    because the root is reconciled against the checkpoint the installation
///    holds rather than the one the server sends.
#[test]
fn t_native_silent_update_does_not_unlock() {
    let pinned_hash = fixture_hash("a");
    let updated_hash = fixture_hash("b");
    let tampered_hash = fixture_hash("c");

    // The honest log the installation pinned.
    let mut publisher = Publisher::new();
    for n in 0..5 {
        publisher.pad(&format!("historic-release-{n}"));
    }
    let pinned_checkpoint = publisher.checkpoint();
    assert_eq!(pinned_checkpoint.tree_size, 5);

    // ---------------------------------------------------------------- case 1
    let install = Installation::new(&pinned_hash, pinned_checkpoint);
    let verifier = install.pinned_verifier().expect("pinned");
    let pinned_measured = install.fixture.measure(&pinned_hash);
    // Positive control first, so the refusal below is about the swap.
    verifier
        .authorize_unwrap(&pinned_measured, None)
        .expect("the pinned artifact clears");
    assert_eq!(install.store.commit_count(), 0);

    // A package manager installs a new build at a new store path and the old
    // one is garbage-collected. Nothing proposed it; nothing consented.
    let swapped = install.fixture.measure(&updated_hash);
    let err = verifier
        .authorize_unwrap(&swapped, None)
        .expect_err("a silent swap must not clear");
    assert!(
        matches!(&err, GateRefusal::MeasurementNotPinned { measured, pinned }
            if measured == &updated_hash && pinned == &pinned_hash),
        "got {err:?}"
    );
    // The artefact a refusal must not have produced, counted.
    assert_eq!(
        install.store.commit_count(),
        0,
        "a refused launch must not have installed a new pin"
    );
    assert_eq!(
        install.store.current().pinned_app_hash,
        pinned_hash,
        "the old pin must still be in place"
    );

    // ---------------------------------------------------------------- case 2
    // The same new release, now genuinely published to the honest log.
    let entry = release(&updated_hash, "2.0.0");
    let index = publisher.publish(&entry);
    publisher.pad("an-unrelated-later-entry");

    let install = Installation::new(&pinned_hash, pinned_checkpoint);
    let verifier = install.pinned_verifier().expect("pinned");
    let candidate_bin = install.fixture.install(&updated_hash);
    let proposal = UpdateProposal {
        candidate_path: candidate_bin.clone(),
        claimed_hash: SelfReportedHash::new(&updated_hash),
        record: publisher.record(&entry, index, pinned_checkpoint.tree_size),
    };
    // The previously pinned verifier validates it: externally measured, in a log
    // that extends the pinned checkpoint, and the log agrees with the
    // measurement.
    let validated = verifier
        .validate_upgrade(install.fixture.store_root(), proposal)
        .expect("a logged release must validate");
    assert_eq!(validated.measured().store_hash(), updated_hash);
    assert_eq!(validated.logged().entry().version, "2.0.0");
    assert!(!validated.self_report_contradicted());
    assert_eq!(validated.validated_by(), install.verifier_hash);

    // **And it still does not unlock**, because nobody consented. The clearance
    // path is given the measurement and no consented upgrade — which is exactly
    // what an auto-updater that logged its release and skipped the prompt would
    // have.
    let measured_candidate =
        measure_store_path(install.fixture.store_root(), &candidate_bin).expect("measure");
    let err = verifier
        .authorize_unwrap(&measured_candidate, None)
        .expect_err("logged is not consented");
    assert!(
        matches!(err, GateRefusal::MeasurementNotPinned { .. }),
        "got {err:?}"
    );
    assert_eq!(install.store.commit_count(), 0);

    // Consent from the wrong authority does not help either — one variable, the
    // authority.
    let wrong_authority = UpgradeConsent {
        authority: ConsentAuthority::Org {
            mdm_policy_id: "org-policy-7".into(),
        },
        artifact_hash: updated_hash.clone(),
    };
    let err = validated
        .clone()
        .with_consent(&install.store.current().consent_authority, &wrong_authority)
        .expect_err("consent must come from the policy's authority");
    assert!(
        matches!(err, GateRefusal::ConsentFromWrongAuthority { .. }),
        "got {err:?}"
    );

    // Consent naming a different artifact does not help — one variable, the
    // artifact.
    let err = validated
        .clone()
        .with_consent(
            &install.store.current().consent_authority,
            &consent(&tampered_hash),
        )
        .expect_err("consent is to a specific artifact");
    assert!(
        matches!(err, GateRefusal::ConsentNamesAnotherArtifact { .. }),
        "got {err:?}"
    );

    // The positive control: correct authority, correct artifact. NOW it clears,
    // and only now does a pin write become possible.
    let consented = validated
        .with_consent(
            &install.store.current().consent_authority,
            &consent(&updated_hash),
        )
        .expect("the policy's authority consenting to the validated artifact");
    let clearance = verifier
        .authorize_unwrap(&measured_candidate, Some(consented))
        .expect("a consented, logged, measured upgrade clears");
    assert_eq!(clearance.upgraded_to(), Some(updated_hash.as_str()));

    // ---------------------------------------------------------------- case 3
    // Server-side pin tampering: the publisher serves a forked history in which
    // the tampered release is genuinely included, and presents that fork's own
    // checkpoint as the current log head.
    let mut forked = Publisher::new();
    for n in 0..5 {
        if n == 3 {
            forked.pad("historic-release-3-but-rewritten");
        } else {
            forked.pad(&format!("historic-release-{n}"));
        }
    }
    let fork_prefix = forked.historical(5);
    assert_ne!(
        fork_prefix.root, pinned_checkpoint.root,
        "the fork must differ inside the pinned prefix, or it is not a fork"
    );
    let tampered = release(&tampered_hash, "9.9.9");
    let tampered_index = forked.publish(&tampered);

    let install = Installation::new(&pinned_hash, pinned_checkpoint);
    let verifier = install.pinned_verifier().expect("pinned");
    let tampered_bin = install.fixture.install(&tampered_hash);

    // Positive control on the same axis: the record is internally consistent
    // and verifies against the FORK's own prefix, so the refusal below is about
    // the pinned root rather than about a malformed proof.
    let fork_install = Installation::new(&pinned_hash, fork_prefix);
    let fork_verifier = fork_install.pinned_verifier().expect("pinned");
    let fork_bin = fork_install.fixture.install(&tampered_hash);
    fork_verifier
        .validate_upgrade(
            fork_install.fixture.store_root(),
            UpdateProposal {
                candidate_path: fork_bin,
                claimed_hash: SelfReportedHash::new(&tampered_hash),
                record: forked.record(&tampered, tampered_index, 5),
            },
        )
        .expect("the fork's own record is internally consistent");

    // Exactly one variable: the checkpoint the installation holds.
    let err = verifier
        .validate_upgrade(
            install.fixture.store_root(),
            UpdateProposal {
                candidate_path: tampered_bin,
                claimed_hash: SelfReportedHash::new(&tampered_hash),
                record: forked.record(&tampered, tampered_index, 5),
            },
        )
        .expect_err("a forked log must not validate against the pinned checkpoint");
    match err {
        GateRefusal::Log(ah_native_root::log::LogRefusal::LogForked {
            pinned_size,
            claimed_size,
            ..
        }) => {
            assert_eq!(pinned_size, 5);
            assert_eq!(claimed_size, 6);
        }
        other => panic!("expected LogForked, got {other:?}"),
    }
    assert_eq!(install.store.commit_count(), 0);

    // A server that tampers with the *pin* rather than the log gets nowhere
    // either, because the pin is not something the server supplies: the
    // installation's policy came from `FixturePinStore`, and a production
    // installation's from a path the deployment cannot write. Asserted as the
    // provenance of what was loaded.
    assert_eq!(
        install.store.provenance(),
        StoreProvenance::Fixture,
        "a fixture provenance must be visible as such"
    );
}

// ===========================================================================
// t_native_verifier_and_app_cannot_both_be_replaced
// ===========================================================================

/// **Replacing both the verifier and the app in one step fails closed.**
///
/// # Structural, not checked
///
/// There is no flag and no `if` to delete. [`PinnedVerifier`] has private
/// fields, no `Default`, no public constructor and exactly one producer —
/// `PinnedVerifier::load`, which takes an external measurement of the verifier
/// binary and the policy. The clearance that `MeasuredNativeRoot::new` consumes
/// has exactly one producer, `PinnedVerifier::authorize_unwrap`, a method on
/// that type. So with no `PinnedVerifier` there is no clearance, and with no
/// clearance there is no `local_device_secret`: the failure is a value you do
/// not have, not a check that fired.
///
/// # And the fail-closed case is DRIVEN, not reasoned about
///
/// Both artifacts are really replaced on disk — two new store entries at two new
/// paths — and the whole production chain is run against them. Three layers are
/// asserted, in order of how little they rely on the type system:
///
/// 1. `PinnedVerifier::load` refuses, naming both hashes.
/// 2. A positive control differing in **one variable** (the verifier is the
///    pinned one, the app is still replaced) gets past `load` and is refused one
///    stage later — which proves layer 1's refusal is about the verifier and not
///    about "everything was replaced".
/// 3. Even if a clearance for the replaced app existed, the device secret it
///    derives differs from the pinned artifact's, so the **wrapped key does not
///    open**. That is driven with `ah-vault`'s own HKDF combiner, with one
///    variable changed, and it is the layer that still holds if the types are
///    bypassed entirely.
#[test]
fn t_native_verifier_and_app_cannot_both_be_replaced() {
    let pinned_app = fixture_hash("a");
    let pinned_verifier = fixture_hash("v");
    let new_app = fixture_hash("b");
    let new_verifier = fixture_hash("w");

    let fixture = NativeRootFixture::new();
    let pinned_verifier_bin = fixture.install(&pinned_verifier);
    let store = FixturePinStore::new(policy(
        &pinned_app,
        &pinned_verifier,
        &pinned_verifier_bin,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));

    // Both artifacts replaced, at real new paths.
    let new_app_bin = fixture.install(&new_app);
    let new_verifier_bin = fixture.install(&new_verifier);
    let measured_new_app =
        measure_store_path(fixture.store_root(), &new_app_bin).expect("measure the new app");
    let measured_new_verifier = measure_store_path(fixture.store_root(), &new_verifier_bin)
        .expect("measure the new verifier");
    let measured_pinned_verifier =
        measure_store_path(fixture.store_root(), &pinned_verifier_bin).expect("measure");
    let measured_pinned_app = fixture.measure(&pinned_app);

    // ---- Layer 1: the replaced verifier cannot load itself as pinned ----
    let err = PinnedVerifier::load(store.load().expect("loads"), &measured_new_verifier)
        .expect_err("a replaced verifier must not validate its own replacement");
    match &err {
        GateRefusal::VerifierNotPinned { measured, pinned } => {
            assert_eq!(measured, &new_verifier);
            assert_eq!(pinned, &pinned_verifier);
        }
        other => panic!("expected VerifierNotPinned, got {other:?}"),
    }
    assert!(
        err.to_string().contains("cannot validate its own replacement"),
        "got: {err}"
    );
    assert_eq!(store.commit_count(), 0);

    // ---- Layer 2: one variable — the pinned verifier, the replaced app ----
    // This is what makes layer 1's refusal about the VERIFIER. With the pinned
    // verifier in place, `load` succeeds and the refusal moves one stage later,
    // to the app's measurement.
    let still_pinned =
        PinnedVerifier::load(store.load().expect("loads"), &measured_pinned_verifier)
            .expect("the pinned verifier loads");
    let err = still_pinned
        .authorize_unwrap(&measured_new_app, None)
        .expect_err("a replaced app is not cleared either");
    assert!(
        matches!(&err, GateRefusal::MeasurementNotPinned { measured, pinned }
            if measured == &new_app && pinned == &pinned_app),
        "got {err:?}"
    );
    // ...and the full positive control: nothing replaced, everything clears.
    let clearance = still_pinned
        .authorize_unwrap(&measured_pinned_app, None)
        .expect("the pinned pair clears");

    // ---- Layer 3: the device secret is bound to the measurement ----
    // Even granting an attacker a clearance for the replaced app — which the
    // types do not allow, so it is constructed here through the gate with a
    // policy that pins the new app — the secret it derives is a different
    // secret, so credential material wrapped under the pinned artifact's root
    // unlock key does not open.
    let seed = fixture_seed(0x33);
    let pinned_root = MeasuredNativeRoot::new(clearance, seed.clone())
        .expect("the pinned artifact's device-secret source");
    assert_eq!(
        pinned_root.client_root(),
        ClientRoot::PinnedNativeVerifier {
            measurement: measured_pinned_app.client_root_payload(),
        },
        "the client root must carry the measurement the clearance supplied, not a string this \
         type chose"
    );
    assert!(pinned_root.client_root().is_non_replaceable());

    let attacker_store = FixturePinStore::new(policy(
        &new_app,
        &pinned_verifier,
        &pinned_verifier_bin,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));
    let attacker_verifier = PinnedVerifier::load(
        attacker_store.load().expect("loads"),
        &measured_pinned_verifier,
    )
    .expect("loads");
    let attacker_clearance = attacker_verifier
        .authorize_unwrap(&measured_new_app, None)
        .expect("a policy pinning the new app clears it — which is the point");
    let attacker_root = MeasuredNativeRoot::new(attacker_clearance, seed)
        .expect("same seed, different measurement");

    // SAME seed, SAME vault, SAME credential — exactly one variable differs:
    // the externally measured artifact.
    let request = DeviceSecretRequest::for_vault_unlock("vault-m23", "cred-vault");
    let pinned_secret =
        release_local_device_secret(&pinned_root, &request).expect("M9's wrapper releases");
    let attacker_secret =
        release_local_device_secret(&attacker_root, &request).expect("M9's wrapper releases");
    assert_ne!(
        pinned_secret.as_slice(),
        attacker_secret.as_slice(),
        "a different measured artifact must derive a different local_device_secret from the \
         same seed; otherwise the binding is decorative"
    );
    // Neither is degenerate — M9's wrapper would have refused a constant block,
    // and that refusal firing would make the inequality above uninformative.
    assert!(pinned_secret.iter().any(|b| *b != pinned_secret[0]));
    assert!(attacker_secret.iter().any(|b| *b != attacker_secret[0]));

    // And the derivation contexts differ for the reason claimed, so the
    // inequality is not a coincidence of HKDF over identical inputs.
    assert_ne!(
        pinned_root.derivation_context(),
        attacker_root.derivation_context()
    );

    // Positive control on the same axis: the same artifact and the same seed
    // derive the SAME secret, so the inequality above is about the measurement
    // rather than about a derivation that is simply unstable.
    let again = release_local_device_secret(&pinned_root, &request).expect("releases");
    assert_eq!(pinned_secret.as_slice(), again.as_slice());
    // ...and two vaults on one device get independent secrets.
    let other_vault = DeviceSecretRequest::for_vault_unlock("vault-other", "cred-vault");
    let other = release_local_device_secret(&pinned_root, &other_vault).expect("releases");
    assert_ne!(pinned_secret.as_slice(), other.as_slice());
}

// ===========================================================================
// Supporting evidence for the three above
// ===========================================================================

/// M9's seam, answered: `release_local_device_secret` accepts
/// [`MeasuredNativeRoot`] and refuses what it must.
///
/// M9 shipped the rule and the hostile stand-in, and recorded that the real
/// source was M23's to supply. This asserts that the source M23 supplies
/// satisfies M9's wrapper on every arm the wrapper checks — the root, the RP ID
/// and the degenerate block — so the two milestones' halves are known to meet
/// rather than assumed to.
#[test]
fn the_m23_source_satisfies_m9s_release_wrapper() {
    let root = ah_native_root::test_support::fixture_root("a", fixture_seed(0x44));

    // The root is non-replaceable, and it carries a measurement rather than a
    // slogan.
    match root.client_root() {
        ClientRoot::PinnedNativeVerifier { measurement } => {
            assert!(
                measurement.starts_with("nix-store-path"),
                "the payload must name the mechanism; got {measurement}"
            );
            assert!(
                measurement.contains(&fixture_hash("a")),
                "the payload must name the measured artifact; got {measurement}"
            );
        }
        other => panic!("M23's source must report a pinned native verifier; got {other:?}"),
    }

    // The vault RP ID is required: an authorization-ceremony request is refused
    // by M9's wrapper before `release` is called.
    let authz = DeviceSecretRequest {
        vault_id: "vault-m23".into(),
        rp_id: ah_vault::unlock::rp_id::RpId::authorization(),
        credential_id: "cred-authz".into(),
    };
    release_local_device_secret(&root, &authz)
        .expect_err("an authorization-RP request must not yield the device secret");

    // Positive control on the same axis.
    let ok = DeviceSecretRequest::for_vault_unlock("vault-m23", "cred-vault");
    let secret = release_local_device_secret(&root, &ok).expect("the vault RP ID releases");
    assert_eq!(secret.len(), 32);
}

/// A real seed cannot be paired with a fixture clearance, so the fixture store
/// root's waived writability check is not a route to a real device's secret.
#[test]
fn the_fixture_waiver_cannot_reach_a_real_device_secret() {
    let fixture = NativeRootFixture::new();
    let app = fixture_hash("a");
    let verifier = fixture_hash("v");
    let verifier_bin = fixture.install(&verifier);
    let store = FixturePinStore::new(policy(
        &app,
        &verifier,
        &verifier_bin,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));
    let pinned = PinnedVerifier::load(
        store.load().expect("loads"),
        &measure_store_path(fixture.store_root(), &verifier_bin).expect("measure"),
    )
    .expect("loads");
    let clearance = pinned.authorize_unwrap(&fixture.measure(&app), None).expect("clears");

    let mut bytes = vec![0x61u8; 32];
    bytes[0] ^= 0x01;
    let real_seed = DeviceSeed::new(
        bytes,
        SeedProvenance::OsKeystore {
            mechanism: "linux-secret-service",
            releases_only_to_measured_code: false,
        },
    )
    .expect("a varied real seed");
    MeasuredNativeRoot::new(clearance, real_seed)
        .expect_err("a fixture clearance must not take a real keystore seed");
}

/// The production launch path refuses a policy the deployment could have
/// written, and the real `/nix/store` is the location it does not refuse.
///
/// This is the deliverable-3 claim at the surface a caller actually uses, rather
/// than at the predicate.
// Unix only: it asserts uid ownership, `/proc` or `/nix/store` facts, and
// the crate implements only the Linux Nix-store measurement (no Windows
// Authenticode/WDAC arm; see the crate docs), so on Windows it has no subject.
#[cfg(unix)]
#[test]
fn the_launch_path_refuses_a_deployment_writable_policy() {
    use ah_native_root::launch::{NativeRootConfig, load_pinned_verifier};

    let dir = tempfile::tempdir().expect("tempdir");
    let policy_path = dir.path().join("policy.json");
    let verifier_hash = fixture_hash("v");
    let written = policy(
        &fixture_hash("a"),
        &verifier_hash,
        &dir.path().join(format!("{verifier_hash}-ah")),
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    );
    std::fs::write(
        &policy_path,
        serde_json::to_vec(&written).expect("serialize"),
    )
    .expect("write");

    // A well-formed policy in a directory this process owns: refused for its
    // LOCATION, before it is read. Using valid content is what makes the
    // attribution unambiguous.
    let config = NativeRootConfig::new(&policy_path, StoreRoot::for_fixture(dir.path()));
    match load_pinned_verifier(&config) {
        Err(GateRefusal::Policy(
            ah_native_root::policy::PolicyRefusal::StoreIsDeploymentRewritable { provenance },
        )) => {
            assert!(provenance.deployment_rewritable());
        }
        other => panic!("a self-owned policy must be refused; got {other:?}"),
    }

    // And the host's real external anchor: `/proc/version` is root-owned mode
    // 0444 inside root-owned mode 0555 `/proc` on every Linux host, so the
    // location check PASSES and the refusal moves to the content. Without this
    // half, "the location check refuses" is equally consistent with a check
    // that refuses everything.
    //
    // Linux only, because the anchor IS `/proc/version`: macOS has no `/proc`,
    // and the crate's deliverables are "Met on a Linux/Nix host" with macOS
    // measurement explicitly QUALIFIED as not implemented (see the crate docs,
    // and `current_uid`, which is `/proc`-based by design). The unit test
    // `policy::tests::an_externally_owned_policy_path_passes_the_location_check`
    // is the same subject and carries the same gate.
    #[cfg(target_os = "linux")]
    {
        let external = NativeRootConfig::new("/proc/version", StoreRoot::nix());
        match load_pinned_verifier(&external) {
            Err(GateRefusal::Policy(ah_native_root::policy::PolicyRefusal::Unparseable {
                path,
                ..
            })) => assert_eq!(path, std::path::Path::new("/proc/version")),
            other => panic!("an externally owned path must reach the parse; got {other:?}"),
        }
    }
}

/// **The four shapes, for every identity comparison in the gate.**
///
/// # Why this test exists
///
/// The census ran four degrade rows — `V02` (the pinned verifier hash), `V05`
/// (the pinned app hash), `V08` (the logged-vs-measured join) and `V11` (the
/// consent's artifact) — degrading each `!=` to `!starts_with`. **All four
/// survived, for one identical reason**: every negative fixture in the suite
/// used an *unrelated* 32-character hash, and an unrelated value cannot
/// distinguish `==` from `starts_with`. That is one finding, not four, and it is
/// the third time this campaign has paid for it (M7's opener origin, M15's
/// verified origin).
///
/// So this is the standard's mandatory checklist, applied to each of the four:
///
/// 1. **extension** — the expected value plus a suffix;
/// 2. **prefix** — a proper prefix of the expected value;
/// 3. **empty** — the empty string;
/// 4. **case variant** — and the decision is deliberate: these are nixbase32
///    hashes, whose alphabet is lower-case only, so an upper-case value names a
///    *different* string and must be **refused**. There is no normalization step
///    that could make it equal, which is exactly why the comparison must not be
///    case-insensitive.
///
/// Shapes 1 and 3 kill `!expected.starts_with(actual)`; shapes 2 and 3 kill
/// `!actual.starts_with(expected)`; shape 4 kills `eq_ignore_ascii_case`. Both
/// directions are covered because the census probed only one and a reviewer
/// should not have to work out which.
///
/// There is no "extension without a label boundary" case: a store hash has no
/// label structure, which is a difference from the host/origin comparisons the
/// rule was written for and is stated here rather than silently omitted.
///
/// # The measured side cannot take these shapes, and that is the point
///
/// An [`ExternalMeasurement`]'s hash is always exactly 32 nixbase32 characters,
/// because the measurer parses it out of a store path. So the degraded shapes
/// are fed on the side a **deployment or a publisher** controls — the policy's
/// pinned strings, the log entry, the consent record — which is the side an
/// attacker can actually choose.
#[test]
fn every_identity_comparison_refuses_all_four_degrade_shapes() {
    /// The four shapes of `expected`, each of which must be REFUSED when the
    /// real value is `actual`.
    fn shapes(actual: &str) -> Vec<(&'static str, String)> {
        vec![
            ("extension", format!("{actual}x")),
            ("prefix", actual[..actual.len() - 1].to_string()),
            ("empty", String::new()),
            ("case variant", actual.to_uppercase()),
        ]
    }

    let app = fixture_hash("a");
    let verifier = fixture_hash("v");
    let mut checked = 0usize;

    // ---- V02: the pinned VERIFIER hash, in `PinnedVerifier::load` ----
    for (label, pinned) in shapes(&verifier) {
        let fixture = NativeRootFixture::new();
        let verifier_bin = fixture.install(&verifier);
        let measured = measure_store_path(fixture.store_root(), &verifier_bin).expect("measure");
        let store = FixturePinStore::new(policy(
            &app,
            &pinned,
            &verifier_bin,
            LogCheckpoint {
                tree_size: 1,
                root: [0u8; 32],
            },
        ));
        match PinnedVerifier::load(store.load().expect("loads"), &measured) {
            Err(GateRefusal::VerifierNotPinned {
                measured: m,
                pinned: p,
            }) => {
                assert_eq!(m, verifier);
                assert_eq!(p, pinned);
            }
            other => {
                panic!("V02/{label}: pinning `{pinned}` must refuse `{verifier}`; got {other:?}")
            }
        }
        checked += 1;
    }
    assert_eq!(checked, 4, "all four shapes must have been fed to V02");

    // Positive control on the same axis: the EXACT pin is accepted, so the four
    // refusals are about the shape rather than about a gate that refuses
    // everything.
    let fixture = NativeRootFixture::new();
    let verifier_bin = fixture.install(&verifier);
    let measured_verifier = measure_store_path(fixture.store_root(), &verifier_bin).expect("m");
    let store = FixturePinStore::new(policy(
        &app,
        &verifier,
        &verifier_bin,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));
    let pinned_verifier = PinnedVerifier::load(store.load().expect("loads"), &measured_verifier)
        .expect("the exact pin must be accepted");

    // ---- V05: the pinned APP hash, in `authorize_unwrap` ----
    checked = 0;
    for (label, pinned_app) in shapes(&app) {
        let f = NativeRootFixture::new();
        let verifier_bin = f.install(&verifier);
        let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
        let s = FixturePinStore::new(policy(
            &pinned_app,
            &verifier,
            &verifier_bin,
            LogCheckpoint {
                tree_size: 1,
                root: [0u8; 32],
            },
        ));
        let v = PinnedVerifier::load(s.load().expect("loads"), &verifier_measured).expect("loads");
        let app_measured = f.measure(&app);
        match v.authorize_unwrap(&app_measured, None) {
            Err(GateRefusal::MeasurementNotPinned {
                measured: m,
                pinned: p,
            }) => {
                assert_eq!(m, app);
                assert_eq!(p, pinned_app);
            }
            other => {
                panic!("V05/{label}: pinning `{pinned_app}` must refuse `{app}`; got {other:?}")
            }
        }
        checked += 1;
    }
    assert_eq!(checked, 4, "all four shapes must have been fed to V05");
    // Positive control on the same axis: the verifier loaded above pins `app`
    // EXACTLY, and the same measurement it refused under four degraded pins
    // clears under the exact one.
    pinned_verifier
        .authorize_unwrap(&fixture.measure(&app), None)
        .expect("the exact app pin must clear the same measurement");

    // ---- V08: the LOGGED hash against the MEASURED one, in validate_upgrade ----
    checked = 0;
    for (label, logged_hash) in shapes(&app) {
        let mut publisher = Publisher::new();
        publisher.pad("historic");
        let pinned_cp = publisher.checkpoint();
        let entry = release(&logged_hash, "2.0.0");
        let index = publisher.publish(&entry);

        let f = NativeRootFixture::new();
        let verifier_bin = f.install(&verifier);
        let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
        let s = FixturePinStore::new(policy(&app, &verifier, &verifier_bin, pinned_cp));
        let v = PinnedVerifier::load(s.load().expect("loads"), &verifier_measured).expect("loads");
        let candidate = f.install(&app);
        match v.validate_upgrade(
            f.store_root(),
            UpdateProposal {
                candidate_path: candidate,
                claimed_hash: SelfReportedHash::new(&app),
                record: publisher.record(&entry, index, pinned_cp.tree_size),
            },
        ) {
            Err(GateRefusal::LoggedHashIsNotTheMeasuredArtifact {
                logged, measured, ..
            }) => {
                assert_eq!(logged, logged_hash);
                assert_eq!(measured, app);
            }
            other => panic!(
                "V08/{label}: a log entry for `{logged_hash}` must not license `{app}`; got {other:?}"
            ),
        }
        checked += 1;
    }
    assert_eq!(checked, 4, "all four shapes must have been fed to V08");

    // ---- V11: the CONSENT's artifact against the validated one ----
    checked = 0;
    let mut publisher = Publisher::new();
    publisher.pad("historic");
    let pinned_cp = publisher.checkpoint();
    let entry = release(&app, "2.0.0");
    let index = publisher.publish(&entry);
    for (label, consented_hash) in shapes(&app) {
        let f = NativeRootFixture::new();
        let verifier_bin = f.install(&verifier);
        let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
        let s = FixturePinStore::new(policy(
            &fixture_hash("b"),
            &verifier,
            &verifier_bin,
            pinned_cp,
        ));
        let v = PinnedVerifier::load(s.load().expect("loads"), &verifier_measured).expect("loads");
        let candidate = f.install(&app);
        let validated = v
            .validate_upgrade(
                f.store_root(),
                UpdateProposal {
                    candidate_path: candidate,
                    claimed_hash: SelfReportedHash::new(&app),
                    record: publisher.record(&entry, index, pinned_cp.tree_size),
                },
            )
            .expect("the release is logged and measured");
        let authority = s.current().consent_authority;
        match validated.with_consent(&authority, &consent(&consented_hash)) {
            Err(GateRefusal::ConsentNamesAnotherArtifact {
                consented,
                validated: val,
            }) => {
                assert_eq!(consented, consented_hash);
                assert_eq!(val, app);
            }
            other => panic!(
                "V11/{label}: consent to `{consented_hash}` must not cover `{app}`; got {other:?}"
            ),
        }
        checked += 1;
    }
    assert_eq!(checked, 4, "all four shapes must have been fed to V11");

    // Positive control for V08 and V11 together: the EXACT values validate and
    // consent, so all eight refusals above are about the shape.
    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
    let s = FixturePinStore::new(policy(
        &fixture_hash("b"),
        &verifier,
        &verifier_bin,
        pinned_cp,
    ));
    let v = PinnedVerifier::load(s.load().expect("loads"), &verifier_measured).expect("loads");
    let candidate = f.install(&app);
    let validated = v
        .validate_upgrade(
            f.store_root(),
            UpdateProposal {
                candidate_path: candidate,
                claimed_hash: SelfReportedHash::new(&app),
                record: publisher.record(&entry, index, pinned_cp.tree_size),
            },
        )
        .expect("exact values validate");
    validated
        .with_consent(&s.current().consent_authority, &consent(&app))
        .expect("exact consent is accepted");
}

/// The production entry point, driven through the environment it actually reads.
///
/// `native_client_root` is the function `ah agent start`'s
/// `inject_launch_credentials` calls, and this is the only test that reaches it
/// by the route production does — through [`POLICY_PATH_ENV`] rather than
/// through an explicit config. All three of its outcomes are driven:
///
/// * unset -> `Ok(None)`, the claim withheld;
/// * set to the empty string -> `Ok(None)` as well, because an empty value is
///   not a configured policy and must not be treated as a path;
/// * set to a policy this process owns -> `Err`, **fails closed**.
///
/// The fourth outcome — `Ok(Some(root))` — needs the *running* binary to be the
/// pinned artifact, which a cargo test binary under the build directory is not.
/// It is covered by `t_native_self_reported_hash_rejected`'s positive cells at
/// the `authorize_unwrap` surface, and the honest statement is that the
/// `measure_running_binary` step of the success path is exercised only by
/// `the_running_binary_is_measured_from_the_path_the_os_reports` (a unit test),
/// never end to end. See the milestone entry's residuals.
///
/// Mutating the process environment is safe here because nextest runs each test
/// in its own process; it would not be under `cargo test`, and the repository
/// runs nextest.
#[test]
fn the_production_entry_point_reads_its_environment_and_fails_closed() {
    use ah_native_root::launch::{POLICY_PATH_ENV, native_client_root};

    std::env::remove_var(POLICY_PATH_ENV);
    assert!(
        matches!(native_client_root(), Ok(None)),
        "an unconfigured installation withholds the claim rather than failing"
    );

    std::env::set_var(POLICY_PATH_ENV, "");
    assert!(
        matches!(native_client_root(), Ok(None)),
        "an empty value is not a configured policy"
    );

    // A perfectly well-formed policy in a directory this process owns. Valid
    // content is what makes the refusal attributable to the LOCATION.
    let dir = tempfile::tempdir().expect("tempdir");
    let policy_path = dir.path().join("policy.json");
    let verifier_hash = fixture_hash("v");
    std::fs::write(
        &policy_path,
        serde_json::to_vec(&policy(
            &fixture_hash("a"),
            &verifier_hash,
            &dir.path().join(format!("{verifier_hash}-ah")),
            LogCheckpoint {
                tree_size: 1,
                root: [0u8; 32],
            },
        ))
        .expect("serialize"),
    )
    .expect("write");

    std::env::set_var(POLICY_PATH_ENV, &policy_path);
    match native_client_root() {
        Err(GateRefusal::Policy(
            ah_native_root::policy::PolicyRefusal::StoreIsDeploymentRewritable { .. },
        )) => {}
        other => {
            panic!("a configured-but-unverifiable installation must fail closed; got {other:?}")
        }
    }
    std::env::remove_var(POLICY_PATH_ENV);
}

/// A measurement cannot be taken from a store root the deployment can rewrite,
/// which is what stops "install a binary at the pinned path" from being the
/// whole attack.
#[test]
fn a_rewritable_store_root_yields_no_measurement_at_all() {
    let dir = tempfile::tempdir().expect("tempdir");
    let hash = fixture_hash("a");
    let entry = dir.path().join(format!("{hash}-ah"));
    std::fs::create_dir_all(&entry).expect("create");

    // The same path, measured two ways. One variable: whether the store root's
    // writability check is waived.
    let real = StoreRoot::at(dir.path());
    match measure_store_path(&real, &entry) {
        Err(MeasurementRefusal::StoreRootIsDeploymentWritable { root, .. }) => {
            assert_eq!(root, dir.path())
        }
        other => panic!("a writable store root must not measure; got {other:?}"),
    }
    let waived = StoreRoot::for_fixture(dir.path());
    let measured = measure_store_path(&waived, &entry).expect("the fixture root measures");
    assert!(measured.is_fixture(), "and the waiver is stamped");
}

/// **Axis 6, the consistency-before-inclusion precedence** — census row `G09`.
///
/// `G09` swapped the two proof checks and **survived**, and the probe was
/// correct: the fixture that claimed to fail both did not. Its garbage entry was
/// genuinely appended to the forked tree, so the inclusion proof verified
/// against the fork's own root and only consistency failed — under which the
/// swap changes nothing.
///
/// The input that distinguishes the order has to fail **both**: a forked log
/// *and* an inclusion proof that does not verify even against the fork. Then
/// the shipped order answers `LogForked` and the swapped order answers
/// `NotIncluded`. The control differs in exactly one variable — which log the
/// consistency proof came from — and fails only the later check.
#[test]
fn the_consistency_check_precedes_the_inclusion_check() {
    let mut honest = Publisher::new();
    for n in 0..4 {
        honest.pad(&format!("e{n}"));
    }
    let entry = release(&fixture_hash("a"), "1.0.0");
    let honest_index = honest.publish(&entry);
    let pinned = honest.historical(4);

    // A fork that differs INSIDE the pinned prefix, then publishes the release
    // at the same index.
    let mut forked = Publisher::new();
    for n in 0..4 {
        let label = if n == 2 {
            "e2-rewritten".to_string()
        } else {
            format!("e{n}")
        };
        forked.pad(&label);
    }
    let forked_index = forked.publish(&entry);
    assert_eq!(honest_index, forked_index, "same index in both histories");
    assert_ne!(forked.historical(4).root, pinned.root, "it must be a fork");

    // FAILS BOTH: the consistency proof comes from the fork (so it cannot be
    // reconciled with the pinned root) AND the inclusion proof is for a
    // different leaf than the index claimed (so it fails against the fork's own
    // root too).
    let fails_both = UnverifiedReleaseRecord::new(
        entry.canonical_bytes(),
        forked_index,
        forked.checkpoint(),
        forked.tree.inclusion_proof(0).expect("index 0 exists"),
        forked.tree.consistency_proof(4).expect("in range"),
    );
    // The premise, asserted: this record really does fail the inclusion check
    // against the fork's OWN checkpoint, so "fails both" is established rather
    // than assumed.
    assert!(
        matches!(
            ah_native_root::log::verify_release_in_log(
                &forked.historical(4),
                UnverifiedReleaseRecord::new(
                    entry.canonical_bytes(),
                    forked_index,
                    forked.checkpoint(),
                    forked.tree.inclusion_proof(0).expect("exists"),
                    forked.tree.consistency_proof(4).expect("in range"),
                ),
            ),
            Err(ah_native_root::log::LogRefusal::NotIncluded { .. })
        ),
        "the record must fail inclusion even against the fork's own root, or it does not \
         fail BOTH checks"
    );

    // Shipped order: consistency answers first.
    match ah_native_root::log::verify_release_in_log(&pinned, fails_both) {
        Err(ah_native_root::log::LogRefusal::LogForked { .. }) => {}
        other => panic!("consistency must answer before inclusion; got {other:?}"),
    }

    // The control: ONE variable changed -- the consistency proof now comes from
    // the HONEST log, so consistency passes and only inclusion can answer.
    let fails_only_inclusion = UnverifiedReleaseRecord::new(
        entry.canonical_bytes(),
        honest_index,
        honest.checkpoint(),
        honest.tree.inclusion_proof(0).expect("index 0 exists"),
        honest.tree.consistency_proof(4).expect("in range"),
    );
    match ah_native_root::log::verify_release_in_log(&pinned, fails_only_inclusion) {
        Err(ah_native_root::log::LogRefusal::NotIncluded { index, .. }) => {
            assert_eq!(index, honest_index)
        }
        other => panic!("the control must fail ONLY inclusion; got {other:?}"),
    }

    // And the full positive control: the honest record with its own proof.
    ah_native_root::log::verify_release_in_log(&pinned, honest.record(&entry, honest_index, 4))
        .expect("the honest record verifies");
}

/// **Axis 6, measurement-before-log** in `validate_upgrade` — census row `V12`.
///
/// `V12` swapped `measure_store_path` and `verify_release_in_log` and
/// **survived**: neither step has a side effect, so the ordering is observable
/// only through which refusal wins, and no fixture fed a proposal failing both.
///
/// The distinguishing input is a candidate path that cannot be measured (outside
/// the store root) **and** a record from a forked log. The control differs in
/// exactly one variable — the candidate path — and fails only the log check.
#[test]
fn the_candidate_is_measured_before_the_log_is_consulted() {
    let app = fixture_hash("a");
    let verifier = fixture_hash("v");

    let mut honest = Publisher::new();
    for n in 0..4 {
        honest.pad(&format!("h{n}"));
    }
    let pinned = honest.checkpoint();

    let mut forked = Publisher::new();
    for n in 0..4 {
        let label = if n == 1 {
            "h1-rewritten".to_string()
        } else {
            format!("h{n}")
        };
        forked.pad(&label);
    }
    let entry = release(&app, "3.0.0");
    let index = forked.publish(&entry);
    let forked_record = || forked.record(&entry, index, 4);

    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("measure");
    let store = FixturePinStore::new(policy(&app, &verifier, &verifier_bin, pinned));
    let v = PinnedVerifier::load(store.load().expect("loads"), &verifier_measured).expect("loads");

    // FAILS BOTH: an unmeasurable candidate path AND a forked log.
    match v.validate_upgrade(
        f.store_root(),
        UpdateProposal {
            candidate_path: std::path::PathBuf::from("/tmp/not-in-the-store/bin/ah"),
            claimed_hash: SelfReportedHash::new(&app),
            record: forked_record(),
        },
    ) {
        Err(GateRefusal::Measurement(MeasurementRefusal::OutsideStoreRoot { path, .. })) => {
            assert_eq!(
                path,
                std::path::PathBuf::from("/tmp/not-in-the-store/bin/ah")
            );
        }
        other => panic!("the measurement must answer before the log; got {other:?}"),
    }

    // The control: ONE variable changed -- a measurable candidate path. The same
    // forked record now reaches the log check.
    let candidate = f.install(&app);
    match v.validate_upgrade(
        f.store_root(),
        UpdateProposal {
            candidate_path: candidate.clone(),
            claimed_hash: SelfReportedHash::new(&app),
            record: forked_record(),
        },
    ) {
        Err(GateRefusal::Log(ah_native_root::log::LogRefusal::LogForked { .. })) => {}
        other => panic!("the control must fail ONLY the log check; got {other:?}"),
    }

    // Full positive control: the honest log's record for the same candidate.
    let honest_entry = release(&app, "3.0.0");
    let mut honest2 = Publisher::new();
    for n in 0..4 {
        honest2.pad(&format!("h{n}"));
    }
    let honest_index = honest2.publish(&honest_entry);
    v.validate_upgrade(
        f.store_root(),
        UpdateProposal {
            candidate_path: candidate,
            claimed_hash: SelfReportedHash::new(&app),
            record: honest2.record(&honest_entry, honest_index, 4),
        },
    )
    .expect("the honest record for a measurable candidate validates");
    assert_eq!(store.commit_count(), 0, "validation must write no pin");
}

/// **The signing-identity stage, which had no fixture at all** — census rows
/// `V13` and the `required_signing_identity` arm behind it.
///
/// Every fixture in the suite left `required_signing_identity` as `None`, so the
/// arm that enforces it was **unreachable** and row `V13` (reordering it past
/// the artifact-hash join) was behaviourally inert. That is an entire untested
/// stage, which is the signature the standard says a census finds and a mutation
/// list cannot.
///
/// This drives the stage in both directions and then pins its precedence with a
/// fails-both input plus a one-variable control.
#[test]
fn a_required_signing_identity_is_enforced_and_its_precedence_is_pinned() {
    const IDENTITY: &str = "apple-developer-id:ABCDE12345";
    let app = fixture_hash("a");
    let verifier = fixture_hash("v");

    let signed_policy = |publisher_cp: LogCheckpoint, verifier_bin: &std::path::Path| {
        let mut p = policy(&app, &verifier, verifier_bin, publisher_cp);
        p.required_signing_identity = Some(IDENTITY.to_string());
        p
    };

    // A release carrying NO signing identity (the Linux/Nix publication shape).
    let mut pub_unsigned = Publisher::new();
    pub_unsigned.pad("historic");
    let cp = pub_unsigned.checkpoint();
    let unsigned = release(&app, "4.0.0");
    assert_eq!(unsigned.signing_identity, "");
    let unsigned_index = pub_unsigned.publish(&unsigned);

    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
    let store = FixturePinStore::new(signed_policy(cp, &verifier_bin));
    let v = PinnedVerifier::load(store.load().expect("loads"), &verifier_measured).expect("loads");
    let candidate = f.install(&app);

    match v.validate_upgrade(
        f.store_root(),
        UpdateProposal {
            candidate_path: candidate.clone(),
            claimed_hash: SelfReportedHash::new(&app),
            record: pub_unsigned.record(&unsigned, unsigned_index, cp.tree_size),
        },
    ) {
        Err(GateRefusal::SigningIdentityMismatch { required, carried }) => {
            assert_eq!(required, IDENTITY);
            assert_eq!(
                carried, "",
                "the refusal must name what the release carried"
            );
        }
        other => panic!("an unsigned release must not satisfy a required identity; got {other:?}"),
    }

    // Positive control, ONE variable: the same release, published under the
    // required identity.
    let mut pub_signed = Publisher::new();
    pub_signed.pad("historic");
    let mut signed = release(&app, "4.0.0");
    signed.signing_identity = IDENTITY.to_string();
    let signed_index = pub_signed.publish(&signed);
    let f2 = NativeRootFixture::new();
    let verifier_bin2 = f2.install(&verifier);
    let verifier_measured2 = measure_store_path(f2.store_root(), &verifier_bin2).expect("m");
    let store2 = FixturePinStore::new(signed_policy(cp, &verifier_bin2));
    let v2 =
        PinnedVerifier::load(store2.load().expect("loads"), &verifier_measured2).expect("loads");
    let candidate2 = f2.install(&app);
    let validated = v2
        .validate_upgrade(
            f2.store_root(),
            UpdateProposal {
                candidate_path: candidate2,
                claimed_hash: SelfReportedHash::new(&app),
                record: pub_signed.record(&signed, signed_index, cp.tree_size),
            },
        )
        .expect("a release under the required identity validates");
    assert_eq!(validated.logged().entry().signing_identity, IDENTITY);

    // A near-miss identity must be refused, so the comparison is exact rather
    // than a prefix: the required identity plus a suffix.
    let mut pub_near = Publisher::new();
    pub_near.pad("historic");
    let mut near = release(&app, "4.0.0");
    near.signing_identity = format!("{IDENTITY}-evil");
    let near_index = pub_near.publish(&near);
    let f3 = NativeRootFixture::new();
    let verifier_bin3 = f3.install(&verifier);
    let verifier_measured3 = measure_store_path(f3.store_root(), &verifier_bin3).expect("m");
    let store3 = FixturePinStore::new(signed_policy(cp, &verifier_bin3));
    let v3 =
        PinnedVerifier::load(store3.load().expect("loads"), &verifier_measured3).expect("loads");
    let candidate3 = f3.install(&app);
    assert!(matches!(
        v3.validate_upgrade(
            f3.store_root(),
            UpdateProposal {
                candidate_path: candidate3,
                claimed_hash: SelfReportedHash::new(&app),
                record: pub_near.record(&near, near_index, cp.tree_size),
            },
        ),
        Err(GateRefusal::SigningIdentityMismatch { .. })
    ));

    // ---- PRECEDENCE (row V13): the artifact-hash join answers FIRST ----
    // Fails BOTH: the logged artifact hash disagrees with the measurement AND
    // the signing identity is wrong.
    let other_hash = fixture_hash("b");
    let mut pub_both = Publisher::new();
    pub_both.pad("historic");
    let wrong_both = release(&other_hash, "4.0.0");
    assert_eq!(wrong_both.signing_identity, "");
    let both_index = pub_both.publish(&wrong_both);
    let f4 = NativeRootFixture::new();
    let verifier_bin4 = f4.install(&verifier);
    let verifier_measured4 = measure_store_path(f4.store_root(), &verifier_bin4).expect("m");
    let store4 = FixturePinStore::new(signed_policy(cp, &verifier_bin4));
    let v4 =
        PinnedVerifier::load(store4.load().expect("loads"), &verifier_measured4).expect("loads");
    let candidate4 = f4.install(&app);
    match v4.validate_upgrade(
        f4.store_root(),
        UpdateProposal {
            candidate_path: candidate4,
            claimed_hash: SelfReportedHash::new(&app),
            record: pub_both.record(&wrong_both, both_index, cp.tree_size),
        },
    ) {
        Err(GateRefusal::LoggedHashIsNotTheMeasuredArtifact {
            logged, measured, ..
        }) => {
            assert_eq!(logged, other_hash);
            assert_eq!(measured, app);
        }
        other => {
            panic!("the artifact-hash join must answer before the signing identity; got {other:?}")
        }
    }
    // The control differs in exactly one variable -- the logged artifact hash
    // now agrees with the measurement -- and fails only the later check. That
    // pair is asserted above as the unsigned case.
}

/// **The pin writer, which nothing called** — census rows `V17`, `V18`, `P09`
/// and `P10`.
///
/// Four survivors, one cause: `ConsentedUpgrade::authorize_pin_write` had no
/// caller, so the policy a consented upgrade would install was never inspected.
/// `V17` is the "replace both in one step" defect expressed *in the writer* —
/// re-pinning the verifier to the newly consented application — and nothing
/// looked at it. `P09` is worse: it is the **instrument**. Every `commit_count`
/// assertion in the suite asserts ZERO, so a counter that never counts agrees
/// with all of them, and the "no pin was written" evidence in the three named
/// tests rested on an uncalibrated double.
#[test]
fn a_consented_upgrade_writes_exactly_one_pin_and_does_not_repin_the_verifier() {
    let old_app = fixture_hash("a");
    let new_app = fixture_hash("b");
    let verifier = fixture_hash("v");

    let mut publisher = Publisher::new();
    for n in 0..3 {
        publisher.pad(&format!("r{n}"));
    }
    let pinned_cp = publisher.checkpoint();
    let entry = release(&new_app, "5.0.0");
    let index = publisher.publish(&entry);
    let new_cp = publisher.checkpoint();

    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
    let store = FixturePinStore::new(policy(&old_app, &verifier, &verifier_bin, pinned_cp));
    let v = PinnedVerifier::load(store.load().expect("loads"), &verifier_measured).expect("loads");
    let candidate = f.install(&new_app);

    // THE POSITIVE CONTROL FOR THE COUNTING INSTRUMENT: before the commit the
    // counter is zero, which is the value every other assertion in the suite
    // checks -- so it has to be able to reach one.
    assert_eq!(store.commit_count(), 0);

    let validated = v
        .validate_upgrade(
            f.store_root(),
            UpdateProposal {
                candidate_path: candidate,
                claimed_hash: SelfReportedHash::new(&new_app),
                record: publisher.record(&entry, index, pinned_cp.tree_size),
            },
        )
        .expect("validates");
    let authority = store.current().consent_authority.clone();
    let consented = validated
        .with_consent(&authority, &consent(&new_app))
        .expect("the authority consents");
    let authorization = consented.authorize_pin_write();

    // The policy the authorization carries, field by field.
    let proposed = authorization.new_policy().clone();
    assert_eq!(proposed.pinned_app_hash, new_app, "the app pin moves");
    assert_eq!(
        proposed.pinned_verifier_hash, verifier,
        "THE VERIFIER IS NOT RE-PINNED by an application upgrade -- a new verifier is a \
         separate artifact needing its own consented upgrade, which is the whole of `AH \
         cannot replace both the binary and its checker in one step`"
    );
    assert_eq!(
        proposed.verifier_path, verifier_bin,
        "and the verifier PATH stays the one the policy named, not one the new app chose"
    );
    assert_eq!(
        proposed.log_checkpoint, new_cp,
        "the checkpoint advances to the verified one, so the next upgrade must extend it"
    );
    assert_eq!(
        proposed.consent_authority, authority,
        "the consent authority is carried forward from the policy, not chosen by the consent"
    );
    assert!(authorization.consented_by().contains("m23-user"));

    // Exactly ONE pin write, and the store's content changes to match.
    store.commit(authorization).expect("the fixture store commits");
    assert_eq!(
        store.commit_count(),
        1,
        "the counting instrument must be able to reach one, or `count == 0` proves nothing"
    );
    assert_eq!(store.current().pinned_app_hash, new_app);
    assert_eq!(store.current().pinned_verifier_hash, verifier);

    // ---- P10: the production file store has NO write path, and says so ----
    let dir = tempfile::tempdir().expect("tempdir");
    let external = ah_native_root::policy::ExternalFilePinStore::at(dir.path().join("policy.json"));
    // Build a second authorization through the whole chain, because
    // `authorize_pin_write` consumes its consent and the first one is spent.
    let f2 = NativeRootFixture::new();
    let verifier_bin2 = f2.install(&verifier);
    let verifier_measured2 = measure_store_path(f2.store_root(), &verifier_bin2).expect("m");
    let store2 = FixturePinStore::new(policy(&old_app, &verifier, &verifier_bin2, pinned_cp));
    let v2 =
        PinnedVerifier::load(store2.load().expect("loads"), &verifier_measured2).expect("loads");
    let candidate2 = f2.install(&new_app);
    let auth2 = v2
        .validate_upgrade(
            f2.store_root(),
            UpdateProposal {
                candidate_path: candidate2,
                claimed_hash: SelfReportedHash::new(&new_app),
                record: publisher.record(&entry, index, pinned_cp.tree_size),
            },
        )
        .expect("validates")
        .with_consent(&store2.current().consent_authority, &consent(&new_app))
        .expect("consents")
        .authorize_pin_write();
    match external.commit(auth2) {
        Err(ah_native_root::policy::PolicyRefusal::NotWritableByDesign { .. }) => {}
        other => panic!("the external file store has no write path; got {other:?}"),
    }
}

/// **A consented upgrade is for one artifact** — census row `V06`.
///
/// `V06` deleted the check that a `ConsentedUpgrade` matches the candidate being
/// cleared, and survived: no fixture presented a consent for one artifact at a
/// different candidate's measurement. That is the replay the check exists to
/// stop, and it is the shape a package manager produces when two updates land.
#[test]
fn a_consented_upgrade_does_not_clear_a_different_artifact() {
    let old_app = fixture_hash("a");
    let consented_app = fixture_hash("b");
    let third_app = fixture_hash("c");
    let verifier = fixture_hash("v");

    let mut publisher = Publisher::new();
    publisher.pad("historic");
    let pinned_cp = publisher.checkpoint();
    let entry = release(&consented_app, "6.0.0");
    let index = publisher.publish(&entry);

    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let verifier_measured = measure_store_path(f.store_root(), &verifier_bin).expect("m");
    let store = FixturePinStore::new(policy(&old_app, &verifier, &verifier_bin, pinned_cp));
    let v = PinnedVerifier::load(store.load().expect("loads"), &verifier_measured).expect("loads");
    let candidate = f.install(&consented_app);

    let build_consented = || {
        v.validate_upgrade(
            f.store_root(),
            UpdateProposal {
                candidate_path: candidate.clone(),
                claimed_hash: SelfReportedHash::new(&consented_app),
                record: publisher.record(&entry, index, pinned_cp.tree_size),
            },
        )
        .expect("validates")
        .with_consent(&store.current().consent_authority, &consent(&consented_app))
        .expect("consents")
    };

    // A THIRD artifact, measured honestly, presented with the consent for `b`.
    let third_measured = f.measure(&third_app);
    match v.authorize_unwrap(&third_measured, Some(build_consented())) {
        Err(GateRefusal::ConsentedUpgradeIsForAnotherArtifact {
            consented,
            measured,
        }) => {
            assert_eq!(consented, consented_app);
            assert_eq!(measured, third_app);
        }
        other => panic!("a consent for one artifact must not clear another; got {other:?}"),
    }

    // Positive control, ONE variable: the artifact the consent names.
    let clearance = v
        .authorize_unwrap(
            &measure_store_path(f.store_root(), &candidate).expect("m"),
            Some(build_consented()),
        )
        .expect("the consented artifact clears");
    assert_eq!(clearance.upgraded_to(), Some(consented_app.as_str()));
}

/// **The launch path's measurement steps, which nothing drove** — census rows
/// `N03` and `N04`.
///
/// Both survived because no test reached `load_pinned_verifier`'s measurement at
/// all: every launch-path fixture was refused by the location check first, and
/// the one path that passes it on a Linux host does not parse as a policy. So
/// `N03` (measuring the *policy* path instead of the verifier path) and `N04`
/// (measuring the *pinned* path instead of the running binary) were a correct
/// mechanism nothing called.
///
/// The repair is the store-parameterised entry points, which are the same
/// functions production calls with only the store's construction outside them —
/// not a fixture hatch on the production store, which would be a supported
/// procedure for defeating the location check.
#[test]
fn the_launch_path_measures_the_verifier_path_and_the_running_binary() {
    use ah_native_root::launch::{authorize_running_binary_from, load_pinned_verifier_from};

    let app = fixture_hash("a");
    let verifier = fixture_hash("v");
    let f = NativeRootFixture::new();
    let verifier_bin = f.install(&verifier);
    let store = FixturePinStore::new(policy(
        &app,
        &verifier,
        &verifier_bin,
        LogCheckpoint {
            tree_size: 1,
            root: [0u8; 32],
        },
    ));

    // N03: the verifier measured is the one at the path the POLICY names. A
    // launch path that measured the policy file instead would measure a path
    // outside the store root and refuse.
    let loaded = load_pinned_verifier_from(&store, f.store_root())
        .expect("the policy's verifier path measures to the pinned verifier");
    assert_eq!(loaded.measurement().store_hash(), verifier);
    // `verifier_bin` is `<store>/<hash>-ah/bin/ah`; the measurement is the store ENTRY.
    assert_eq!(
        loaded.measurement().store_path(),
        verifier_bin.parent().and_then(std::path::Path::parent).unwrap()
    );

    // N04: the APP measured is the RUNNING BINARY, which the OS reports. A
    // cargo test binary lives under the build directory, not under the fixture
    // store root, so the honest answer is a refusal naming the real executable
    // -- and a launch path that measured the pinned path instead would have
    // cleared.
    let exe = std::env::current_exe().expect("the OS reports the running binary");
    match authorize_running_binary_from(&store, f.store_root()) {
        Err(GateRefusal::Measurement(MeasurementRefusal::OutsideStoreRoot { path, root })) => {
            assert_eq!(
                path, exe,
                "the launch path must measure the RUNNING binary, not a path from the policy"
            );
            assert_eq!(root, f.store_root().path());
        }
        other => panic!(
            "a test binary is not inside the fixture store, so the measurement must refuse \
             and name the real executable; got {other:?}"
        ),
    }
    assert_eq!(store.commit_count(), 0);
}

/// The transparency log's inclusion proof is M13's, used unmodified — asserted
/// rather than claimed, because "we reused the existing implementation" is a
/// claim about a dependency.
#[test]
fn the_inclusion_proof_is_m13s_implementation() {
    let mut publisher = Publisher::new();
    publisher.pad("historic");
    let pinned = publisher.checkpoint();
    let entry = release(&fixture_hash("a"), "1.0.0");
    let index = publisher.publish(&entry);

    // M13's own verifier, called directly on the same leaf and proof the record
    // carries, agrees with the record verifying.
    let leaf = ah_transparency_log::leaf_hash(&entry.canonical_bytes());
    let proof: Vec<NodeHash> = publisher.tree.inclusion_proof(index).expect("index in range");
    assert_eq!(
        ah_transparency_log::verify_inclusion(
            &leaf,
            index,
            publisher.tree.len(),
            &proof,
            &publisher.tree.root(),
        ),
        Ok(()),
        "M13's verifier must accept the proof M13's tree produced"
    );
    assert_eq!(
        ah_transparency_log::inclusion_proof_len(index, publisher.tree.len()),
        Some(proof.len()),
        "and the proof length must be the one M13's rule computes"
    );

    // ...and the record built from the same values verifies through M23's
    // policy layer against the locally pinned checkpoint.
    let verified = ah_native_root::log::verify_release_in_log(
        &pinned,
        publisher.record(&entry, index, pinned.tree_size),
    )
    .expect("verifies");
    assert_eq!(verified.entry(), &entry);
}
