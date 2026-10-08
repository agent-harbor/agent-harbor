// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore iwa nixbase swbn unreachability

//! The **independent, externally-pinned reference monitor not on AH's update
//! path** (deliverable 4), and the verdict nothing else can mint.
//!
//! # The deliverable, verbatim
//!
//! > An **independent, externally-pinned reference monitor not on AH's update
//! > path** gating execution and key release against the pinned, logged
//! > measurement — the M23 native verifier, or a reviewed third-party verifier
//! > meeting the equivalence bar with its own independent update path. Absent
//! > that monitor, the mode must not claim operator-non-exfiltration.
//!
//! Four properties, and each has to be *checkable* rather than asserted:
//!
//! | property | how it is established here |
//! |---|---|
//! | **independent** | the monitor is a different artifact from the application it gates, with its own pin: [`MonitorIndependence::establish`] refuses a policy whose `pinned_verifier_hash` equals its `pinned_app_hash`. It deliberately does **not** compare the monitor's hash against the release measurement — those are two namespaces (a native store hash and `sha256(canonical .swbn bytes)`) that can never collide, so that check would be a refusal label no input can produce |
//! | **externally pinned** | the policy came from [`StoreProvenance::ExternallyOwnedPath`] — a path the deployment cannot rewrite — which `ah-native-root`'s `ExternalFilePinStore::load` is what refuses otherwise |
//! | **not on AH's update path** | an app upgrade carries the **old** verifier hash forward (`ConsentedUpgrade::authorize_pin_write` re-pins the app and not the verifier), so AH's own release flow cannot move the monitor. That premise is a fact about `ah-native-root`, so it is **asserted** here rather than cited — an unreachability premise that is unasserted is a guess |
//! | **gating key release** | [`MonitorVerdict`] is consumed **by value** by [`crate::downgrade::PinnedIwaRelease::release`], and nothing else produces one |
//!
//! # Why this crate does not implement a monitor
//!
//! A monitor implemented here would ship on AH's release path — the same
//! derivation, the same signing key, the same upgrade — which is precisely what
//! the deliverable forbids. So [`NativeReferenceMonitor`] *wraps* M23's
//! `PinnedVerifier` and the only thing this module adds is the independence
//! check and the verdict type.
//!
//! # The verdict cannot be forged, including by a third-party monitor
//!
//! [`MonitorVerdict`] has private fields, a private unit field, no `Default` and
//! no `Deserialize`. Its one producer, [`MonitorVerdict::record`], takes values
//! each of which has one producer of its own and none of which a caller can
//! manufacture:
//!
//! * a [`MonitorIndependence`], from [`MonitorIndependence::establish`];
//! * a `LoggedRelease` (by value), whose only producer in the workspace is
//!   `ah_native_root::log::verify_release_in_log` — so holding one *is* a
//!   verified inclusion proof against the pinned checkpoint;
//! * a [`VerifiedDistribution`], from
//!   [`crate::distribution::verify_distribution`];
//! * a [`ClientVerifierBasis`], which is either a verified Signed Web Bundle or
//!   a certified equivalent verifier.
//!
//! It also carries forward two things the release layer needs and must not be
//! able to choose for itself: the checkpoint the monitor verified **from**, and
//! the `ConsentAuthority` the monitor's **policy** names. The second is the
//! axis-5 shape handled on purpose — see
//! [`MonitorVerdict::consent_authority`].
//!
//! That is what lets the trait be **implementable by a third party** without
//! letting a third party assert its way past the log: an honest external monitor
//! can satisfy the arguments, and a dishonest one still has to produce a
//! `LoggedRelease`.

use ah_native_root::log::{
    LogCheckpoint, LoggedRelease, UnverifiedReleaseRecord, verify_release_in_log,
};
use ah_native_root::policy::{ConsentAuthority, StoreProvenance};
use ah_native_root::verifier::PinnedVerifier;

use crate::distribution::VerifiedDistribution;
use crate::equivalence::EquivalenceCertificate;
use crate::swbn::{SignedWebBundleId, VerifiedSignedBundle};

/// Why a monitor could not be used, or could not attest.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum MonitorRefusal {
    /// The monitor's policy pins **one** hash for both the verifier and the
    /// application.
    ///
    /// The self-attestation shape one level out. M23's whole deliverable 3 is
    /// that the application and its checker are two separately pinned
    /// artifacts; a policy naming the same hash for both describes a monitor
    /// that is the thing it monitors, and its agreement carries no information.
    ///
    /// Note what this does **not** compare: the release measurement
    /// (`sha256(canonical .swbn bytes)`) and a native store hash live in
    /// different namespaces and can never be equal, so a check between them
    /// would be a refusal label no input can produce — a published constant
    /// masquerading as a check. The comparison that is reachable, and the one
    /// the property is actually about, is inside the monitor's own policy.
    #[error(
        "the monitor's policy pins `{hash}` as both the verifier and the application, so the \
         monitor is the artifact it would be gating; that is not an independent root of trust"
    )]
    MonitorIsItsOwnSubject {
        /// The hash both fields carry.
        hash: String,
    },
    /// The monitor's pin policy is somewhere the deployment can rewrite.
    #[error(
        "the monitor's pin policy came from {provenance}, which the deployment can rewrite; an \
         externally-pinned monitor needs a policy location it cannot author"
    )]
    MonitorPinIsNotExternal {
        /// A description of where the policy came from.
        provenance: String,
    },
    /// The release is not in a log that extends the pinned checkpoint.
    #[error("the monitor could not verify log inclusion against its pinned checkpoint: {0}")]
    NotInThePinnedLog(#[from] ah_native_root::log::LogRefusal),
    /// The logged artifact hash is not the measurement of the bytes in hand.
    ///
    /// Neither side is a self-report: the left is what a public append-only log
    /// recorded, the right is `sha256(canonical .swbn bytes)` as measured here.
    #[error(
        "the log records artifact `{logged}` for this release, but the bundle in hand measures as \
         `{measured}`; a log entry for one artifact does not license another"
    )]
    LoggedHashIsNotTheMeasuredBundle {
        /// What the log entry recorded.
        logged: String,
        /// What the bytes measure as.
        measured: String,
    },
    /// The logged entry's version is empty, so a release cannot be named.
    #[error("the logged release carries no version, so an upgrade decision cannot be recorded")]
    LoggedReleaseHasNoVersion,
}

/// Evidence that a monitor is independent of what it gates and is externally
/// pinned.
///
/// Private fields, a private unit field, no public constructor: one producer,
/// [`Self::establish`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MonitorIndependence {
    monitor_hash: String,
    monitor_path: std::path::PathBuf,
    subject_hash: String,
    externally_pinned: bool,
    _sealed: (),
}

impl MonitorIndependence {
    /// Establish independence for `verifier` gating the release measuring as
    /// `subject_measurement`.
    ///
    /// `subject_measurement` is **recorded, not compared against the monitor's
    /// hash** — it is `sha256(canonical .swbn bytes)` and the monitor's hash is
    /// a native store hash, two namespaces that can never collide. It is
    /// carried so [`crate::downgrade::PinnedIwaRelease::release`] can join it
    /// against the release actually in hand: a third-party monitor that
    /// established independence for one release and attested another is a case
    /// that *is* reachable, through the public [`MonitorVerdict::record`].
    ///
    /// # The order is checked before anything is believed
    ///
    /// The provenance check comes first, because a policy the deployment wrote
    /// could name any pair of hashes it liked — so "the verifier and the
    /// application are two artifacts" is only meaningful once the thing saying
    /// so is resistant.
    ///
    /// # Errors
    ///
    /// [`MonitorRefusal::MonitorPinIsNotExternal`] and
    /// [`MonitorRefusal::MonitorIsItsOwnSubject`].
    pub fn establish(
        verifier: &PinnedVerifier,
        subject_measurement: &str,
    ) -> Result<Self, MonitorRefusal> {
        let policy = verifier.policy();
        let externally_pinned = matches!(
            policy.provenance(),
            StoreProvenance::ExternallyOwnedPath { .. }
        );
        // A fixture policy is the one case where the location is a temporary
        // directory by construction. It is admitted *as a fixture* and the
        // resulting independence records `externally_pinned: false`, which the
        // verdict carries forward — so a fixture cannot establish the production
        // property on easier terms, it can only establish the fixture one.
        if !externally_pinned && !policy.is_fixture() {
            return Err(MonitorRefusal::MonitorPinIsNotExternal {
                provenance: format!("{:?}", policy.provenance()),
            });
        }
        let monitor_hash = policy.policy().pinned_verifier_hash.clone();
        if monitor_hash == policy.policy().pinned_app_hash {
            return Err(MonitorRefusal::MonitorIsItsOwnSubject { hash: monitor_hash });
        }
        Ok(Self {
            monitor_hash,
            monitor_path: policy.policy().verifier_path.clone(),
            subject_hash: subject_measurement.to_string(),
            externally_pinned,
            _sealed: (),
        })
    }

    /// The monitor artifact's pinned hash.
    pub fn monitor_hash(&self) -> &str {
        &self.monitor_hash
    }

    /// Where the monitor artifact lives, as the policy names it.
    pub fn monitor_path(&self) -> &std::path::Path {
        &self.monitor_path
    }

    /// The measurement of the release the monitor established independence
    /// for — `sha256(canonical .swbn bytes)`, in the release's namespace.
    pub fn subject_hash(&self) -> &str {
        &self.subject_hash
    }

    /// Whether the monitor's pin came from a location the deployment cannot
    /// rewrite. `false` only for a fixture.
    pub fn externally_pinned(&self) -> bool {
        self.externally_pinned
    }
}

/// What the client-side verifier is.
///
/// Two arms, because the deliverable names two acceptable monitors: *"the M23
/// native verifier, **or** a reviewed third-party verifier meeting the
/// equivalence bar"*. There is no third arm and no `Default`, so "some other
/// verifier we trust" has no representation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientVerifierBasis {
    /// A Chromium Isolated Web App, identified by the origin its signing key
    /// derives. The **reference** basis.
    IsolatedWebApp {
        /// The bundle's id, and therefore its origin.
        bundle_id: SignedWebBundleId,
    },
    /// A non-IWA verifier that met the equivalence bar and passed external
    /// review.
    EquivalentVerifier {
        /// The certificate, which has exactly one producer.
        certificate: EquivalenceCertificate,
    },
}

impl ClientVerifierBasis {
    /// The IWA basis, from a **verified** bundle.
    ///
    /// Takes `&VerifiedSignedBundle` rather than an id string, so the basis
    /// cannot be stated for an origin nobody verified a signature over. That is
    /// the whole content of deliverable 5's clause (a): the origin ↔ signing-key
    /// relationship is established by holding the value, not by comparing two
    /// strings a caller supplied.
    pub fn isolated_web_app(bundle: &VerifiedSignedBundle) -> Self {
        Self::IsolatedWebApp {
            bundle_id: bundle.id().clone(),
        }
    }

    /// The equivalent-verifier basis, consuming the certificate.
    pub fn equivalent(certificate: EquivalenceCertificate) -> Self {
        Self::EquivalentVerifier { certificate }
    }

    /// A short description for the audit record.
    pub fn describe(&self) -> String {
        match self {
            Self::IsolatedWebApp { bundle_id } => bundle_id.origin(),
            Self::EquivalentVerifier { certificate } => format!(
                "`{}`, reviewed by `{}`",
                certificate.verifier(),
                certificate.reviewer()
            ),
        }
    }
}

/// A reference monitor's agreement that a release may execute.
///
/// # Nothing else produces one, and it is consumed by value
///
/// Private fields, a private unit field, no `Default`, no `Deserialize`, one
/// producer ([`Self::record`]). [`crate::downgrade::PinnedIwaRelease::release`]
/// takes it **by value**, so *"absent that monitor, the mode must not claim
/// operator-non-exfiltration"* is enforced by there being no value to pass
/// rather than by a flag somebody could set.
///
/// That is also the answer to M23 residual 6 for the one updater that actually
/// exists: Chromium will auto-update an IWA on the developer's signature alone,
/// and a validly-signed update preserving the origin still cannot obtain
/// credential material, because the signature does not produce one of these.
#[derive(Debug)]
pub struct MonitorVerdict {
    independence: MonitorIndependence,
    basis: ClientVerifierBasis,
    measurement_hex: String,
    logged_version: String,
    logged_signing_identity: String,
    pinned_checkpoint: LogCheckpoint,
    proved_in: LogCheckpoint,
    consent_authority: ConsentAuthority,
    log_index: u64,
    _sealed: (),
}

impl MonitorVerdict {
    /// Record a verdict.
    ///
    /// Every argument is evidence rather than an assertion — see the module
    /// header for the one-producer chain behind each. The join this function
    /// performs is the one a transparency log alone cannot: the hash the **log**
    /// recorded must equal the hash the **bytes** measure as.
    ///
    /// # The two checkpoints, and why there are two
    ///
    /// `pinned` is the checkpoint the monitor verified the consistency proof
    /// **from** — the client's own, read from the monitor's resistant policy.
    /// `logged.checkpoint()` is the one the inclusion proof was **in**, which
    /// the publisher supplied and which is necessarily *larger*, because a log
    /// grows. An earlier draft of this type carried only the second and the
    /// release layer compared it for equality against the pin, which can never
    /// hold: the test caught it, and the fix is to carry both so the release
    /// layer can join the fact it actually needs.
    ///
    /// # What a monitor is still trusted for, said rather than implied
    ///
    /// `pinned` is supplied by the monitor. A *dishonest* monitor could name
    /// the client's checkpoint while having verified against another, and
    /// nothing here would see it. That is inside the trust boundary by
    /// construction: the monitor is externally pinned and off AH's update path,
    /// and the threat this chain is built against is the AH server and the
    /// publisher. Stating the boundary is the point — an unstated one reads as a
    /// guarantee.
    ///
    /// # Errors
    ///
    /// [`MonitorRefusal::LoggedHashIsNotTheMeasuredBundle`] and
    /// [`MonitorRefusal::LoggedReleaseHasNoVersion`].
    pub fn record(
        independence: MonitorIndependence,
        basis: ClientVerifierBasis,
        pinned: LogCheckpoint,
        consent_authority: ConsentAuthority,
        logged: LoggedRelease,
        distribution: &VerifiedDistribution,
    ) -> Result<Self, MonitorRefusal> {
        let measurement_hex = distribution.measurement_hex();
        if logged.entry().artifact_hash != measurement_hex {
            return Err(MonitorRefusal::LoggedHashIsNotTheMeasuredBundle {
                logged: logged.entry().artifact_hash.clone(),
                measured: measurement_hex,
            });
        }
        if logged.entry().version.is_empty() {
            return Err(MonitorRefusal::LoggedReleaseHasNoVersion);
        }
        Ok(Self {
            independence,
            basis,
            measurement_hex,
            logged_version: logged.entry().version.clone(),
            logged_signing_identity: logged.entry().signing_identity.clone(),
            pinned_checkpoint: pinned,
            proved_in: logged.checkpoint(),
            consent_authority,
            log_index: logged.index(),
            _sealed: (),
        })
    }

    /// The independence evidence.
    pub fn independence(&self) -> &MonitorIndependence {
        &self.independence
    }

    /// What the client-side verifier was.
    pub fn basis(&self) -> &ClientVerifierBasis {
        &self.basis
    }

    /// `sha256(canonical .swbn bytes)`, which the log also recorded.
    pub fn measurement_hex(&self) -> &str {
        &self.measurement_hex
    }

    /// The version the log recorded.
    pub fn logged_version(&self) -> &str {
        &self.logged_version
    }

    /// The signing identity the log recorded.
    pub fn logged_signing_identity(&self) -> &str {
        &self.logged_signing_identity
    }

    /// The checkpoint the monitor verified the consistency proof **from** — the
    /// client's own, from the monitor's resistant policy.
    pub fn pinned_checkpoint(&self) -> LogCheckpoint {
        self.pinned_checkpoint
    }

    /// The checkpoint the inclusion proof was **in** — the publisher's, which
    /// the consistency proof reconciled with [`Self::pinned_checkpoint`].
    pub fn proved_in(&self) -> LogCheckpoint {
        self.proved_in
    }

    /// Who may consent to an upgrade on this installation, read from the
    /// monitor's **pinned policy** rather than from any caller.
    ///
    /// This is the axis-5 shape handled deliberately: a `consent` function that
    /// took the authority as a parameter beside the consent record could be
    /// handed the record's own authority, and the check would compute the same
    /// answer on both sides. The authority comes from resistant local state and
    /// there is no parameter through which it can be supplied.
    pub fn consent_authority(&self) -> &ConsentAuthority {
        &self.consent_authority
    }

    /// The leaf index.
    pub fn log_index(&self) -> u64 {
        self.log_index
    }
}

/// A reference monitor.
///
/// Implementable outside this crate — that is deliberate, because the
/// deliverable admits *"a reviewed third-party verifier … with its own
/// independent update path"*, and a trait only this crate could implement would
/// make that sentence undeliverable. The safety does not come from who can
/// implement the trait; it comes from [`MonitorVerdict::record`]'s arguments.
pub trait ReferenceMonitor {
    /// A description for the audit record.
    fn describe(&self) -> String;

    /// Attest a release.
    ///
    /// # Errors
    ///
    /// [`MonitorRefusal`].
    fn attest(
        &self,
        basis: ClientVerifierBasis,
        distribution: &VerifiedDistribution,
        record: UnverifiedReleaseRecord,
    ) -> Result<MonitorVerdict, MonitorRefusal>;
}

/// The M23 native verifier, used as the reference monitor.
///
/// # Why this is a wrapper and not a reimplementation
///
/// `PinnedVerifier` is loaded from a policy at a path the deployment cannot
/// rewrite, against an **external** measurement of the verifier binary, and an
/// AH application upgrade carries the old verifier hash forward rather than
/// re-pinning it. Reimplementing any of that here would put it on AH's release
/// path. So this type holds a `PinnedVerifier` and adds nothing but the
/// independence check.
#[derive(Clone, Debug)]
pub struct NativeReferenceMonitor {
    verifier: PinnedVerifier,
}

impl NativeReferenceMonitor {
    /// Wrap a pinned verifier.
    pub fn new(verifier: PinnedVerifier) -> Self {
        Self { verifier }
    }

    /// The verifier underneath, for the audit record and for a test that needs
    /// the policy's pinned checkpoint.
    pub fn verifier(&self) -> &PinnedVerifier {
        &self.verifier
    }

    /// The checkpoint this monitor verifies inclusion against. **The client's
    /// own**, from the policy — never one a release record supplied.
    pub fn pinned_checkpoint(&self) -> LogCheckpoint {
        self.verifier.policy().policy().log_checkpoint
    }
}

impl ReferenceMonitor for NativeReferenceMonitor {
    fn describe(&self) -> String {
        format!(
            "the M23 native verifier pinned to `{}` at `{}`",
            self.verifier.policy().policy().pinned_verifier_hash,
            self.verifier.policy().policy().verifier_path.display()
        )
    }

    fn attest(
        &self,
        basis: ClientVerifierBasis,
        distribution: &VerifiedDistribution,
        record: UnverifiedReleaseRecord,
    ) -> Result<MonitorVerdict, MonitorRefusal> {
        // Independence first, and against the MEASURED bundle rather than
        // against anything the record claims: the subject of the gating is the
        // bytes in hand.
        let independence =
            MonitorIndependence::establish(&self.verifier, &distribution.measurement_hex())?;
        // Inclusion against the PINNED checkpoint. `verify_release_in_log`
        // refuses a claimed checkpoint that does not extend it, which is what
        // makes a server-side forked log a refusal rather than a second
        // acceptable history.
        let pinned = self.pinned_checkpoint();
        let authority = self.verifier.policy().policy().consent_authority.clone();
        let logged = verify_release_in_log(&pinned, record)?;
        MonitorVerdict::record(independence, basis, pinned, authority, logged, distribution)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::IwaFixture;

    /// A monitor whose policy pins one hash for both the verifier and the
    /// application is refused, and the refusal is about that and not about
    /// everything.
    #[test]
    fn a_monitor_that_is_its_own_subject_is_not_independent() {
        let mut fixture = IwaFixture::new();
        let release = fixture.release("1.0.0");
        let monitor = fixture.monitor(&release);
        // The honest case first, so the refusal below is one variable away from
        // an acceptance rather than from nothing.
        let independence = MonitorIndependence::establish(
            monitor.verifier(),
            &release.distribution().measurement_hex(),
        )
        .expect("the fixture monitor is a different artifact from the application");
        assert_ne!(
            independence.monitor_hash(),
            monitor.verifier().policy().policy().pinned_app_hash,
            "the fixture must pin two artifacts, or the check below is vacuous"
        );
        assert_eq!(
            independence.subject_hash(),
            release.distribution().measurement_hex(),
            "the subject is the RELEASE measurement, recorded for the release layer's join"
        );
        assert!(
            !independence.externally_pinned(),
            "a fixture policy lives in a temporary directory, so the production property is \
             withheld rather than granted"
        );

        // ONE VARIABLE: a policy pinning the same hash for both. Built through
        // the production chain, because there is no constructor that would let a
        // fixture shortcut `PinnedVerifier::load`.
        let verifier_hash = monitor.verifier().policy().policy().pinned_verifier_hash.clone();
        let mut collapsed = fixture.pin_policy(&release);
        collapsed.pinned_app_hash = verifier_hash.clone();
        let store = ah_native_root::policy::FixturePinStore::new(collapsed);
        let collapsed_verifier = ah_native_root::verifier::PinnedVerifier::load(
            ah_native_root::policy::PinPolicyStore::load(&store).expect("loads"),
            &fixture.verifier_measurement(),
        )
        .expect("the verifier is still pinned; only the app pin moved");
        assert_eq!(
            MonitorIndependence::establish(
                &collapsed_verifier,
                &release.distribution().measurement_hex()
            ),
            Err(MonitorRefusal::MonitorIsItsOwnSubject {
                hash: verifier_hash
            })
        );
    }

    /// The monitor verifies inclusion against its **own** pinned checkpoint, not
    /// against the one the record claims.
    ///
    /// The distinguishing fixture is a record that is genuinely included in a
    /// **forked** log and presents that fork's own checkpoint: a monitor reading
    /// the record's checkpoint would find a valid proof. This is M23's axis-5
    /// row expressed at the IWA layer, and it is here because the deliverable
    /// says the client checks log inclusion with *no AH-server-controlled
    /// decision point* — a checkpoint the server supplies is exactly such a
    /// point.
    #[test]
    fn inclusion_is_checked_against_the_pinned_checkpoint_not_the_records() {
        let mut fixture = IwaFixture::new();
        let release = fixture.release("1.0.0");
        let monitor = fixture.monitor(&release);
        let bundle = release.verified_bundle();
        let basis = ClientVerifierBasis::isolated_web_app(&bundle);

        // The positive control: the honest record attests.
        let verdict = monitor
            .attest(
                basis.clone(),
                release.distribution(),
                release.log_record(fixture.log()),
            )
            .expect("an honestly logged release attests");
        assert_eq!(
            verdict.measurement_hex(),
            release.distribution().measurement_hex()
        );
        assert_eq!(verdict.logged_version(), "1.0.0");
        assert_eq!(verdict.pinned_checkpoint(), monitor.pinned_checkpoint());
        assert!(
            verdict.proved_in().tree_size > verdict.pinned_checkpoint().tree_size,
            "the inclusion proof is in a LARGER history than the pin, because a log grows"
        );

        // One variable: the same release, in a FORK of the log the monitor
        // pinned, presenting the fork's own checkpoint. The proof is valid
        // against that checkpoint and the monitor refuses anyway.
        let fork = fixture.forked_log();
        match monitor.attest(basis, release.distribution(), release.log_record(&fork)) {
            Err(MonitorRefusal::NotInThePinnedLog(_)) => {}
            other => panic!("a forked log must be refused: {other:?}"),
        }
    }

    /// The join a transparency log alone cannot make: the logged hash must be the
    /// hash the bytes measure as.
    #[test]
    fn a_log_entry_for_one_artifact_does_not_license_another() {
        let mut fixture = IwaFixture::new();
        let release = fixture.release("1.0.0");
        let other = fixture.release("1.0.1");
        let monitor = fixture.monitor(&release);
        let bundle = release.verified_bundle();
        let basis = ClientVerifierBasis::isolated_web_app(&bundle);

        // `other`'s log record, `release`'s bytes. Both are genuinely logged.
        match monitor.attest(
            basis,
            release.distribution(),
            other.log_record(fixture.log()),
        ) {
            Err(MonitorRefusal::LoggedHashIsNotTheMeasuredBundle { logged, measured }) => {
                assert_eq!(logged, other.distribution().measurement_hex());
                assert_eq!(measured, release.distribution().measurement_hex());
            }
            other => panic!("a mismatched log entry must be refused: {other:?}"),
        }
        // The positive control, one variable back: `other`'s record with
        // `other`'s bytes attests.
        let other_bundle = other.verified_bundle();
        assert!(
            monitor
                .attest(
                    ClientVerifierBasis::isolated_web_app(&other_bundle),
                    other.distribution(),
                    other.log_record(fixture.log()),
                )
                .is_ok()
        );
    }

    /// **The premise of "not on AH's update path", asserted rather than cited.**
    ///
    /// The independence claim rests on a fact about `ah-native-root`: a consented
    /// *application* upgrade carries the **old** verifier hash forward, so AH's
    /// own release flow cannot move the monitor. The standard's rule is that an
    /// unreachability premise which is unasserted is a guess, so it is asserted
    /// here, in the crate whose claim depends on it, with one variable changed —
    /// the app hash — and the verifier hash held.
    #[test]
    fn an_app_upgrade_does_not_repin_the_monitor() {
        let mut fixture = IwaFixture::new();
        let release = fixture.release("1.0.0");
        let upgraded = fixture.release("2.0.0");
        let before = fixture.pin_policy(&release);
        let authorization = fixture.consent_to(&release, &upgraded);
        let after = authorization.new_policy();
        assert_ne!(
            after.pinned_app_hash, before.pinned_app_hash,
            "the application pin must move, or the fixture is not an upgrade"
        );
        assert_eq!(
            after.pinned_verifier_hash, before.pinned_verifier_hash,
            "an application upgrade must NOT re-pin the monitor; this is the premise the \
             independence claim rests on"
        );
        assert_eq!(after.verifier_path, before.verifier_path);
    }
}
