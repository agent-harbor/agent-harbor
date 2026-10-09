// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore abcdfghijklmnpqrsvwxyz nixbase refusable unconsented unreachability unwritable

#![allow(clippy::disallowed_methods)] // same: the production-plane test prints why it was not driven when there is no nix

//! TPWI **M24** — closing **M23 residuals 6 and 7**: the pin **write path**, and
//! the claim that it is reachable only through the previously pinned verifier.
//!
//! # What M23 left
//!
//! > **Residual 7.** `ExternalFilePinStore` has no write path at all. … the
//! > authorization is minted, consumed and discarded, so consenting to an
//! > upgrade is a decision nothing records.
//!
//! > **Residual 6.** Nothing forces a future updater through the gate. … A
//! > packaging step that wrote a new policy file directly, bypassing `commit`,
//! > would not be caught by anything in M23.
//!
//! # How this file argues, and what it does NOT claim
//!
//! "Reachable only through the old verifier" is an **ownership** claim, so the
//! load-bearing part is structural and is checked by the compiler rather than by
//! an assertion: `OutOfBandPinChannel::publish` takes a `PinWriteAuthorization`
//! **by value**, that type has private fields, a private unit field, no
//! `Default`, no `Deserialize` and exactly one producer
//! (`ConsentedUpgrade::authorize_pin_write`), and the only route to a
//! `ConsentedUpgrade` runs through `PinnedVerifier::validate_upgrade`. A test
//! cannot demonstrate the absence of a second route; a type can make one
//! unwritable.
//!
//! What the tests here add is the half a type cannot give:
//!
//! * that every refusal happens **before** anything is published, counted
//!   rather than inferred — `publish_count()` and the destination directory's
//!   contents, because a verdict alone cannot distinguish "refused before
//!   writing" from "wrote, then refused";
//! * that the **channel precondition is checked first**, driven with an
//!   otherwise-perfect consented upgrade so the only reason nothing was written
//!   is the position of the check;
//! * that a successful install is **persisted**, read back through the
//!   production store at a location the deployment cannot rewrite, and that the
//!   new pin then clears the new artifact with no consent at all — which is
//!   what "survives a restart" means.
//!
//! **Residual 6 is closed only for the updaters that exist in code.** A
//! packaging step that hand-writes JSON at the policy's location is still
//! outside this crate's reach, for the reason M23 gave: a file carries no
//! evidence of how it got there. That is disclosed, not claimed closed.

use std::path::Path;

use ah_native_root::installer::{
    DirectoryPinChannel, NixStorePinChannel, OutOfBandPinChannel, PinInstaller,
};
use ah_native_root::log::{LogCheckpoint, MerkleTree, ReleaseLogEntry, UnverifiedReleaseRecord};
use ah_native_root::measurement::{SelfReportedHash, measure_store_path};
// Only the Unix-gated `the_channel_destination_rule_is_the_measurements_rule`
// names `StoreRoot`.
#[cfg(unix)]
use ah_native_root::measurement::StoreRoot;
use ah_native_root::policy::{
    ConsentAuthority, ExternalFilePinStore, FixturePinStore, PinPolicyStore, PinnedPolicy,
    PolicyRefusal, StoreProvenance,
};
use ah_native_root::test_support::{NativeRootFixture, fixture_hash};
use ah_native_root::verifier::{GateRefusal, PinnedVerifier, UpdateProposal, UpgradeConsent};

// ---------------------------------------------------------------------------
// The publishing side, using M13's Merkle tree rather than a second one
// ---------------------------------------------------------------------------

struct Publisher {
    tree: MerkleTree,
}

impl Publisher {
    fn new() -> Self {
        Self {
            tree: MerkleTree::new(),
        }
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

    /// The inclusion proof for leaf `index` — exposed so a test can present a
    /// *real* proof for the *wrong* leaf, which is the record a publisher who
    /// never logged a release actually holds. A garbage byte string would be
    /// refused by anything, including a verifier that only checked a shape.
    fn inclusion_proof(&self, index: u64) -> Vec<[u8; 32]> {
        self.tree.inclusion_proof(index).expect("index in range")
    }

    fn consistency_proof(&self, old_size: u64) -> Vec<[u8; 32]> {
        self.tree.consistency_proof(old_size).expect("pinned size in range")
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

fn release_entry(hash: &str, version: &str) -> ReleaseLogEntry {
    ReleaseLogEntry {
        artifact_hash: hash.to_string(),
        artifact_name: format!("{hash}-ah"),
        version: version.to_string(),
        signing_identity: String::new(),
    }
}

fn policy_for(
    app: &str,
    verifier: &str,
    verifier_path: &Path,
    checkpoint: LogCheckpoint,
) -> PinnedPolicy {
    PinnedPolicy {
        pinned_app_hash: app.to_string(),
        pinned_verifier_hash: verifier.to_string(),
        verifier_path: verifier_path.to_path_buf(),
        log_checkpoint: checkpoint,
        consent_authority: ConsentAuthority::User {
            account: "m24-user".into(),
        },
        required_signing_identity: None,
    }
}

/// A content hash of every file in `dir`, as `(name, sha256-ish)` pairs.
///
/// # Why a content hash and not `git status`
///
/// The campaign's rule: *verify a restore against a snapshot, never against
/// `git` — new files are untracked*. The same reasoning applies to a
/// before/after assertion about a directory the test created: `git` knows
/// nothing about it, and a `read_dir` count would miss a file **rewritten** in
/// place. The digest is the only thing that catches both.
fn directory_fingerprint(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let bytes = std::fs::read(entry.path()).unwrap_or_default();
        // A simple FNV-1a over the bytes: this is a change detector for a test's
        // own scratch directory, not a security digest, and saying so beats
        // pulling a crypto dependency into a fingerprint helper.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in &bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        out.push((
            entry.file_name().to_string_lossy().to_string(),
            format!("{hash:016x}:{}", bytes.len()),
        ));
    }
    out.sort();
    out
}

/// One refusal case: a label and a closure that builds the inputs for it.
///
/// An alias rather than the inline type, because clippy is right that the
/// spelled-out `Vec<(&str, Box<dyn Fn(&Scenario) -> (PinnedPolicy,
/// UpdateProposal, UpgradeConsent)>)>` is unreadable -- and the reason the cases
/// are closures at all is that each has to be built against a FRESH scenario so
/// no case can observe another's side effects.
type CaseBuilder = Box<dyn Fn(&Scenario) -> (PinnedPolicy, UpdateProposal, UpgradeConsent)>;

/// Everything one scenario needs: a fixture store, a log, an installed policy,
/// and a candidate upgrade.
struct Scenario {
    fixture: NativeRootFixture,
    publisher: Publisher,
    pinned_app: String,
    verifier: String,
    candidate: String,
    candidate_path: std::path::PathBuf,
    candidate_entry: ReleaseLogEntry,
    pinned_checkpoint: LogCheckpoint,
    policy: PinnedPolicy,
}

impl Scenario {
    fn new() -> Self {
        let fixture = NativeRootFixture::new();
        let pinned_app = fixture_hash("a");
        let verifier = fixture_hash("v");
        let candidate = fixture_hash("b");
        fixture.install(&pinned_app);
        fixture.install(&verifier);
        let candidate_path = fixture.install(&candidate);
        let verifier_path = fixture.store_root().path().join(format!("{verifier}-ah"));

        let mut publisher = Publisher::new();
        // One earlier entry, so the pinned checkpoint is a non-empty tree: a
        // consistency proof from an empty log is trivially valid, which would
        // make every "extends the pinned checkpoint" verdict vacuous. That is
        // axis 5 applied to the instrument.
        publisher.publish(&release_entry(&pinned_app, "1.0.0"));
        let pinned_checkpoint = publisher.checkpoint();
        assert_eq!(pinned_checkpoint.tree_size, 1);
        let candidate_entry = release_entry(&candidate, "2.0.0");
        publisher.publish(&candidate_entry);

        let policy = policy_for(&pinned_app, &verifier, &verifier_path, pinned_checkpoint);
        Self {
            fixture,
            publisher,
            pinned_app,
            verifier,
            candidate,
            candidate_path,
            candidate_entry,
            pinned_checkpoint,
            policy,
        }
    }

    fn store(&self) -> FixturePinStore {
        FixturePinStore::new(self.policy.clone())
    }

    fn proposal(&self) -> UpdateProposal {
        UpdateProposal {
            candidate_path: self.candidate_path.clone(),
            // The self-report, held at the TRUTH, so a system that believed it
            // would behave identically on the honest path — which is what makes
            // the refusals below about the path rather than about the claim.
            claimed_hash: SelfReportedHash::new(self.candidate.clone()),
            record: self.publisher.record(
                &self.candidate_entry,
                1,
                self.pinned_checkpoint.tree_size,
            ),
        }
    }

    fn consent(&self, artifact: &str) -> UpgradeConsent {
        UpgradeConsent {
            authority: ConsentAuthority::User {
                account: "m24-user".into(),
            },
            artifact_hash: artifact.to_string(),
        }
    }
}

/// **M24 verification (M23 residuals 6 and 7):** the installer's new-pin path
/// refuses unless the previously pinned verifier validated the release and the
/// policy's consent authority consented — asserted by running the installer
/// against an **unconsented** release and checking the destination on disk is
/// byte-identical to before — and, for residual 7, that a consented upgrade's
/// `PinWriteAuthorization` is actually **persisted**, so the new pin survives a
/// restart rather than being minted and discarded.
#[test]
fn t_a_pin_write_is_reachable_only_through_the_old_verifier() {
    let scenario = Scenario::new();
    let destination = tempfile::tempdir().expect("tempdir for the channel destination");
    let before = directory_fingerprint(destination.path());
    assert!(
        before.is_empty(),
        "the destination starts empty, or 'byte-identical to before' means nothing"
    );

    // ---- Every refusal, each at its own stage, each counting the artefact ----
    //
    // The pattern per case: one variable changed from the input that succeeds at
    // the end of this test, the refusal asserted by its own value, and then the
    // two things a verdict cannot tell you — `publish_count()` and the
    // destination's own bytes.
    let cases: Vec<(&str, CaseBuilder)> = vec![
        (
            "consent naming another artifact",
            Box::new(|s: &Scenario| (s.policy.clone(), s.proposal(), s.consent(&s.pinned_app))),
        ),
        (
            "consent from the wrong authority",
            Box::new(|s: &Scenario| {
                (
                    s.policy.clone(),
                    s.proposal(),
                    UpgradeConsent {
                        authority: ConsentAuthority::Org {
                            mdm_policy_id: "some-mdm".into(),
                        },
                        artifact_hash: s.candidate.clone(),
                    },
                )
            }),
        ),
        (
            "a policy pinning a different verifier",
            Box::new(|s: &Scenario| {
                let mut policy = s.policy.clone();
                policy.pinned_verifier_hash = fixture_hash("z");
                (policy, s.proposal(), s.consent(&s.candidate))
            }),
        ),
        (
            "a candidate that is not in the store",
            Box::new(|s: &Scenario| {
                let mut proposal = s.proposal();
                proposal.candidate_path = std::path::PathBuf::from("/definitely/not/in/the/store");
                (s.policy.clone(), proposal, s.consent(&s.candidate))
            }),
        ),
        (
            "a release that is not in the pinned log",
            Box::new(|s: &Scenario| {
                let mut proposal = s.proposal();
                // The candidate's honest entry bytes, the log's real current
                // checkpoint, a real consistency proof from the pinned
                // checkpoint — and leaf **0**'s inclusion proof, presented at
                // index 0. Every component is a genuine artefact of this tree;
                // the only thing wrong is that the proof proves a different
                // leaf. That is exactly what a publisher serving an unlogged
                // release is holding, and it is not refusable by a shape check.
                proposal.record = UnverifiedReleaseRecord::new(
                    s.candidate_entry.canonical_bytes(),
                    0,
                    s.publisher.checkpoint(),
                    s.publisher.inclusion_proof(0),
                    s.publisher.consistency_proof(s.pinned_checkpoint.tree_size),
                );
                (s.policy.clone(), proposal, s.consent(&s.candidate))
            }),
        ),
    ];

    let mut refusals = Vec::new();
    for (label, build) in &cases {
        let (policy, proposal, consent) = build(&scenario);
        let store = FixturePinStore::new(policy);
        let channel = DirectoryPinChannel::for_fixture(destination.path());
        let installer = PinInstaller::new(&store, scenario.fixture.store_root(), &channel);
        let refusal = installer
            .install(proposal, &consent)
            .expect_err(&format!("`{label}` must be refused"));
        // THE ARTEFACT IS COUNTED, not inferred from the verdict.
        assert_eq!(
            channel.publish_count(),
            0,
            "`{label}` was refused and still published something"
        );
        assert_eq!(
            directory_fingerprint(destination.path()),
            before,
            "`{label}` changed the destination on disk"
        );
        assert_eq!(
            store.commit_count(),
            0,
            "`{label}` must not have committed a pin either"
        );
        refusals.push((*label, refusal));
    }

    // Each refusal is asserted at its OWN stage, so a single mechanism cannot be
    // credited with all five.
    let mut seen = Vec::new();
    for (label, refusal) in &refusals {
        let stage = match refusal {
            GateRefusal::ConsentNamesAnotherArtifact {
                consented,
                validated,
            } => {
                assert_eq!(consented, &scenario.pinned_app);
                assert_eq!(validated, &scenario.candidate);
                "ConsentNamesAnotherArtifact"
            }
            GateRefusal::ConsentFromWrongAuthority {
                expected,
                presented,
            } => {
                assert!(expected.contains("m24-user"), "{expected}");
                assert!(presented.contains("some-mdm"), "{presented}");
                "ConsentFromWrongAuthority"
            }
            GateRefusal::VerifierNotPinned { measured, pinned } => {
                assert_eq!(measured, &scenario.verifier);
                assert_eq!(pinned, &fixture_hash("z"));
                "VerifierNotPinned"
            }
            GateRefusal::Measurement(_) => "Measurement",
            GateRefusal::Log(_) => "Log",
            other => panic!("`{label}` reached an unexpected stage: {other:?}"),
        };
        seen.push(stage);
    }
    seen.sort_unstable();
    assert_eq!(
        seen,
        vec![
            "ConsentFromWrongAuthority",
            "ConsentNamesAnotherArtifact",
            "Log",
            "Measurement",
            "VerifierNotPinned",
        ],
        "five distinct stages must answer, or one mechanism is being credited with all five"
    );

    // ---- THE ORDERING CLAIM: the channel precondition is checked FIRST ----
    //
    // The input here is otherwise **perfect** — the pinned verifier, a logged
    // and measured candidate, consent from the policy's own authority — so the
    // only reason nothing is written is the position of the check. This is the
    // shape the campaign paid for with a launcher that refused a relaxing trust
    // class *after* generating a CA and writing its private key.
    let writable = tempfile::tempdir().expect("tempdir");
    let writable_before = directory_fingerprint(writable.path());
    let store = scenario.store();
    let channel = DirectoryPinChannel::new(writable.path());
    let refusal = PinInstaller::new(&store, scenario.fixture.store_root(), &channel)
        .install(scenario.proposal(), &scenario.consent(&scenario.candidate))
        .expect_err("a deployment-writable destination must be refused");
    match &refusal {
        GateRefusal::Policy(PolicyRefusal::ChannelDestinationIsDeploymentWritable {
            channel: named,
            detail,
        }) => {
            assert!(
                named.contains(&writable.path().display().to_string()),
                "{named}"
            );
            assert!(detail.contains("writable by this process"), "{detail}");
        }
        other => panic!("expected the channel precondition to answer: {other:?}"),
    }
    assert_eq!(channel.publish_count(), 0);
    assert_eq!(directory_fingerprint(writable.path()), writable_before);
    assert_eq!(store.commit_count(), 0);

    // ---- THE POSITIVE CONTROL: the same input, one variable changed ----
    //
    // The channel's destination rule is waived (a fixture publishing into a
    // directory it owns) and nothing else moves. So the refusal above is about
    // the destination and not about the proposal.
    let store = scenario.store();
    let channel = DirectoryPinChannel::for_fixture(destination.path());
    let installed = PinInstaller::new(&store, scenario.fixture.store_root(), &channel)
        .install(scenario.proposal(), &scenario.consent(&scenario.candidate))
        .expect("the consented upgrade installs");
    assert_eq!(channel.publish_count(), 1, "exactly one publication");
    assert_eq!(installed.pinned_app_hash(), scenario.candidate);
    assert!(installed.consented_by().contains("m24-user"));
    let after = directory_fingerprint(destination.path());
    assert_eq!(after.len(), 1, "exactly one file appeared: {after:?}");
    assert_ne!(after, before);

    // ---- RESIDUAL 7: the authorization is PERSISTED, not discarded ----
    let published = installed.policy_path();
    assert!(published.is_file(), "{} must exist", published.display());
    let bytes = std::fs::read(published).expect("the published policy is readable");
    let reloaded: PinnedPolicy =
        serde_json::from_slice(&bytes).expect("the published policy deserializes");
    assert_eq!(
        reloaded.pinned_app_hash, scenario.candidate,
        "the new pin must name the consented artifact"
    );
    assert_eq!(
        reloaded.pinned_verifier_hash, scenario.verifier,
        "an application upgrade must NOT re-pin the verifier"
    );
    assert_eq!(reloaded.verifier_path, scenario.policy.verifier_path);
    assert_eq!(
        reloaded.log_checkpoint,
        scenario.publisher.checkpoint(),
        "the new pin advances the checkpoint to the one the upgrade proved inclusion against"
    );

    // "Survives a restart" is DRIVEN rather than asserted: reload the persisted
    // policy into a fresh store and run the clearance chain. The candidate now
    // clears with NO consent at all, which is only true if the pin moved.
    let restarted = FixturePinStore::new(reloaded.clone());
    let verifier_measurement = scenario.fixture.measure_installed(&scenario.verifier);
    let pinned = PinnedVerifier::load(
        restarted.load().expect("the persisted policy loads"),
        &verifier_measurement,
    )
    .expect("the persisted policy still pins the same verifier");
    let candidate_measurement =
        measure_store_path(scenario.fixture.store_root(), &scenario.candidate_path)
            .expect("the candidate measures");
    let clearance = pinned
        .authorize_unwrap(&candidate_measurement, None)
        .expect("after the restart the new artifact is the pinned one, with no consent needed");
    assert_eq!(clearance.measured().store_hash(), scenario.candidate);
    assert_eq!(clearance.pinned_app_hash(), scenario.candidate);
    assert_eq!(clearance.upgraded_to(), None, "it is now the steady state");
    // And the OLD artifact no longer clears — one variable, the other direction,
    // which is what proves the pin moved rather than widened.
    let old_measurement = scenario.fixture.measure_installed(&scenario.pinned_app);
    assert!(matches!(
        pinned.authorize_unwrap(&old_measurement, None),
        Err(GateRefusal::MeasurementNotPinned { .. })
    ));

    // ---- The anchor residual 7 must not break: `commit` still refuses ----
    //
    // Residual 7 is closed by adding a CHANNEL, not by making the production
    // store writable. A store that could rewrite its own policy file would have
    // classified as deployment-writable and `load` would already have refused to
    // read it, so this refusal is the thing the whole design rests on.
    let external = ExternalFilePinStore::at(published);
    let (_consented, authorization) = {
        let store = scenario.store();
        let pinned = PinnedVerifier::load(
            store.load().expect("loads"),
            &scenario.fixture.measure_installed(&scenario.verifier),
        )
        .expect("pinned");
        let validated = pinned
            .validate_upgrade(scenario.fixture.store_root(), scenario.proposal())
            .expect("validates");
        let consented = validated
            .with_consent(
                &scenario.policy.consent_authority,
                &scenario.consent(&scenario.candidate),
            )
            .expect("consents");
        let authorization = consented.clone().authorize_pin_write();
        (consented, authorization)
    };
    assert!(
        matches!(
            external.commit(authorization),
            Err(PolicyRefusal::NotWritableByDesign { .. })
        ),
        "`commit` on the production store must keep refusing; the write path is the channel"
    );
}

/// **Residual 7 on a production location**: the new pin is published somewhere
/// the publishing process cannot rewrite, and the **production** store loads it.
///
/// # Why this is separate, and what it buys over the fixture plane
///
/// The test above publishes into a directory the test owns, with the
/// destination rule waived. That proves the *flow* and says nothing about the
/// property the flow exists to preserve: *"a new pin at a deployment-writable
/// location is not a pin"*. Only a real out-of-band channel can establish that,
/// and `nix store add-path` is the one this repo has — the daemon owns the
/// destination, the result is root-owned on a read-only mount, and the path's
/// name is a hash the publisher does not choose.
///
/// So the assertion here is the one that matters for a production installation:
/// after the install, `ExternalFilePinStore::load` — the **production** store,
/// which refuses any location this process can rewrite — reads the new pin back.
/// That is residual 7's requirement discharged on the plane it was about.
///
/// QUALIFIED when there is no usable `nix`: recorded in the output rather than
/// silently skipped, because its absence removes the only production-plane
/// evidence in this file.
#[test]
fn a_published_pin_is_unwritable_afterwards_and_the_production_store_reads_it() {
    let Some(channel) = NixStorePinChannel::from_path() else {
        println!(
            "QUALIFIED: no `nix` on PATH, so the production out-of-band channel did not run; \
             only the fixture plane is evidenced in this file"
        );
        return;
    };
    // The destination must pass the production rule, which is the same predicate
    // the measurement uses. Asserted before anything is published.
    channel
        .destination_is_external()
        .expect("/nix/store must not be writable by this process");
    assert!(channel.describe().contains("store add-path"));

    let scenario = Scenario::new();
    let store = scenario.store();
    let installed = PinInstaller::new(&store, scenario.fixture.store_root(), &channel)
        .install(scenario.proposal(), &scenario.consent(&scenario.candidate))
        .expect("the consented upgrade publishes through nix");
    assert_eq!(channel.publish_count(), 1);
    let published = installed.policy_path();
    assert!(
        published.starts_with("/nix/store/"),
        "the new pin must land in the store: {}",
        published.display()
    );

    // THE PRODUCTION STORE reads it. This is the whole of residual 7: the
    // consent flow can now persist a new pin on a production installation.
    let external = ExternalFilePinStore::at(published);
    let loaded = external
        .load()
        .expect("the production store must read a policy at a store path");
    assert_eq!(loaded.policy().pinned_app_hash, scenario.candidate);
    assert_eq!(loaded.policy().pinned_verifier_hash, scenario.verifier);
    assert!(
        !loaded.is_fixture(),
        "a policy at a store path is a real policy, not a fixture one"
    );
    match loaded.provenance() {
        StoreProvenance::ExternallyOwnedPath { path, .. } => {
            assert_eq!(path, published);
        }
        other => panic!("a store path must classify as externally owned: {other:?}"),
    }

    // And the publishing process cannot rewrite it, which is the property that
    // had to survive the upgrade for the pin to mean anything. Answered by
    // ATTEMPTING it rather than by reasoning about permissions.
    let rewrite = std::fs::OpenOptions::new().write(true).open(published);
    assert!(
        rewrite.is_err(),
        "the published policy must not be writable by the process that published it"
    );

    // The positive control on the same axis, one variable changed: a path this
    // process DOES own is refused by the production store. Without it, "the
    // store read the store path" is equally consistent with a store that reads
    // anything.
    let mine = tempfile::tempdir().expect("tempdir");
    let mine_path = mine.path().join("policy.json");
    std::fs::copy(published, &mine_path).expect("copy");
    assert!(matches!(
        ExternalFilePinStore::at(&mine_path).load(),
        Err(PolicyRefusal::StoreIsDeploymentRewritable { .. })
    ));
}

/// A `StoreRoot` is never considered resistant by a looser rule than the one the
/// measurement uses — the premise `destination_is_external` rests on.
///
/// The campaign's rule is that an unreachability premise which is unasserted is
/// a guess. `NixStorePinChannel::destination_is_external` delegates to
/// `StoreRoot::require_external`, so a fixture root must be refused by it and the
/// real root accepted, one variable changed.
// Unix only: it asserts uid ownership, `/proc` or `/nix/store` facts, and
// the crate implements only the Linux Nix-store measurement (no Windows
// Authenticode/WDAC arm; see the crate docs), so on Windows it has no subject.
#[cfg(unix)]
#[test]
fn the_channel_destination_rule_is_the_measurements_rule() {
    // A REAL store root at a path this process owns. `StoreRoot::at` is the
    // constructor a deployment with a relocated store uses, and it applies the
    // writability check in full — which a temporary directory fails.
    let mine = tempfile::tempdir().expect("tempdir");
    let writable = NixStorePinChannel::new("/definitely/not/nix", StoreRoot::at(mine.path()));
    match writable.destination_is_external() {
        Err(PolicyRefusal::ChannelDestinationIsDeploymentWritable { channel, detail }) => {
            assert!(
                channel.contains(&mine.path().display().to_string()),
                "{channel}"
            );
            // The detail is the MEASUREMENT's own refusal, forwarded verbatim,
            // which is the whole claim: the channel does not have a looser rule
            // of its own.
            assert!(
                detail.contains("writable") || detail.contains("rewrite"),
                "the detail must be the measurement's refusal: {detail}"
            );
        }
        other => panic!("a store root this process owns is not a destination: {other:?}"),
    }

    // ONE VARIABLE: the real store root, which is a read-only mount.
    let real = NixStorePinChannel::new("/definitely/not/nix", StoreRoot::nix());
    real.destination_is_external()
        .expect("the real store root is an out-of-band destination");

    // And the FIXTURE root is accepted — recorded rather than hidden, because it
    // is the waiver `StoreRoot::for_fixture` exists to grant and a reader of
    // this test would otherwise assume the fixture plane was held to the
    // production rule. What stops the waiver mattering is that it is visible:
    // every measurement taken through a fixture root is stamped `is_fixture`,
    // `PinnedVerifier::load` refuses to cross a fixture measurement with a real
    // policy, and the production-plane test above is the one that evidences the
    // real rule.
    let fixture = NativeRootFixture::new();
    let fixture_channel =
        NixStorePinChannel::new("/definitely/not/nix", fixture.store_root().clone());
    assert!(
        fixture.store_root().is_fixture(),
        "and the waiver is a property of the ROOT, readable from it"
    );
    fixture_channel
        .destination_is_external()
        .expect("a fixture root waives the writability check, by construction");

    // None of the three published anything, because none was asked to.
    assert_eq!(writable.publish_count(), 0);
    assert_eq!(real.publish_count(), 0);
    assert_eq!(fixture_channel.publish_count(), 0);
}
