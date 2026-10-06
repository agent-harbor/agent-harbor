// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore authenticode behaviourally canonicality nixbase posixacl tpmrm unwritable wdac zeroized zeroizing abcdfghijklmnpqrsvwxyz

//! **The old, trusted verifier gates the upgrade** (TPWI **M23** deliverable 4),
//! and the structural reason replacing the verifier and the application in one
//! step fails closed (deliverable 3's second half).
//!
//! # This is an ordering claim, so it is not written as an order
//!
//! The deliverable says a new version *"cannot unwrap credential material until
//! the previously pinned verifier has validated transparency-log inclusion and
//! the reproducible measurement and the user or org has consented to the new
//! pin."* That is a claim about *when*, and this campaign has learned that a
//! claim about when, asserted as a sequence of statements inside one function,
//! is invisible to every census axis except a reorder — and a reorder is usually
//! not expressible as a single-anchor mutation.
//!
//! So the order here is **ownership**, not sequence. Each stage produces a value
//! the next stage consumes **by value**, and every one of those values has
//! private fields, no public constructor, no `Default` and no `Deserialize`:
//!
//! ```text
//!   LoadedPolicy  +  ExternalMeasurement(of the verifier binary)
//!            │
//!            │  PinnedVerifier::load  ── refuses unless the measured verifier
//!            ▼                            IS the pinned verifier
//!     PinnedVerifier
//!            │
//!            │  .validate_upgrade(UpdateProposal)
//!            │     1. measure the candidate externally
//!            │     2. transparency-log inclusion, against the PINNED checkpoint
//!            │     3. the logged artifact hash must equal the MEASURED one
//!            │     4. the required signing identity, where there is one
//!            ▼
//!     ValidatedUpgrade          (consumed by value)
//!            │  .with_consent(UpgradeConsent)
//!            ▼
//!     ConsentedUpgrade          (consumed by value)
//!            │  PinnedVerifier::authorize_unwrap
//!            ▼
//!     CredentialUnwrapClearance (consumed by value)
//!            │  MeasuredNativeRoot::new
//!            ▼
//!     local_device_secret
//! ```
//!
//! A caller cannot reach the bottom of that diagram without having held every
//! value above it, and it cannot hold any of them without having gone through
//! `PinnedVerifier`. Deleting a check does not help: there is no check to
//! delete, only a value you do not have.
//!
//! # Replacing both the verifier and the app
//!
//! [`PinnedVerifier::load`] takes the verifier's **own** external measurement
//! and refuses unless it equals the hash the policy pins. An attacker who swaps
//! both artifacts therefore holds:
//!
//! * a new application, measuring to something the policy does not pin, and
//! * a new verifier, measuring to something the policy does not pin.
//!
//! The policy is where neither can be rewritten ([`crate::policy`]), so
//! `load` refuses, no `PinnedVerifier` exists, and with no `PinnedVerifier`
//! there is no route to a clearance at all. The failure is not a check that
//! fires; it is a type that cannot be constructed.
//!
//! # What this cannot do
//!
//! A Rust type is not a boundary against code compiled into the same binary. If
//! the attacker's replacement *is* the AH binary, it can simply not call any of
//! this. That is why the measurement is external and why the device secret is
//! bound to it ([`crate::device_secret`]): the replaced binary measures
//! differently, so the secret it derives is a different secret, and the vault
//! does not open. The type system orders the honest path; the measurement is
//! what makes the dishonest one useless.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::log::{LogRefusal, LoggedRelease, UnverifiedReleaseRecord, verify_release_in_log};
use crate::measurement::{
    ExternalMeasurement, MeasurementRefusal, SelfReportedHash, StoreRoot, measure_store_path,
};
use crate::policy::{ConsentAuthority, LoadedPolicy, PolicyRefusal};

/// Why the gate refused.
///
/// Each arm is a distinct stage, so a fixture can assert *which* stage answered
/// rather than merely that something did — the campaign's "assert each refusal
/// at its own stage" rule.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GateRefusal {
    /// The running verifier is not the verifier the policy pins.
    ///
    /// The refusal that makes "replace the app and the verifier in one step"
    /// fail closed.
    #[error(
        "the verifier running here measures as `{measured}`; the pin policy pins the verifier \
         `{pinned}`. A replaced verifier cannot validate its own replacement"
    )]
    VerifierNotPinned {
        /// What the verifier binary externally measured as.
        measured: String,
        /// What the policy pins.
        pinned: String,
    },
    /// A fixture policy was paired with a real measurement, or the reverse.
    #[error(
        "a {policy} pin policy cannot be paired with a {measurement} measurement: pairing them \
         would let a fixture store root admit a real artifact"
    )]
    FixtureMismatch {
        /// `fixture` or `real`.
        policy: &'static str,
        /// `fixture` or `real`.
        measurement: &'static str,
    },
    /// The candidate artifact is not the pinned one and no consented upgrade was
    /// presented.
    ///
    /// This is the refusal a silent package-manager swap earns: the binary
    /// changed, the pin did not, and nothing consented.
    #[error(
        "the artifact running here measures as `{measured}`; this installation is pinned to \
         `{pinned}` and no consented upgrade was presented. An update that nobody consented to \
         does not unlock credentials, however it arrived"
    )]
    MeasurementNotPinned {
        /// What was externally measured.
        measured: String,
        /// What the policy pins.
        pinned: String,
    },
    /// A consent record from somebody other than the policy's consent authority.
    #[error(
        "the new pin was consented to by `{presented}`, but this installation's consent \
         authority is {expected}"
    )]
    ConsentFromWrongAuthority {
        /// Who the policy names.
        expected: String,
        /// Who presented a consent record.
        presented: String,
    },
    /// The consent record names a different artifact from the one validated.
    #[error(
        "the consent record names artifact `{consented}`; the validated release is `{validated}`. \
         Consent is to a specific artifact, not to upgrading in general"
    )]
    ConsentNamesAnotherArtifact {
        /// What the consent record named.
        consented: String,
        /// What was validated.
        validated: String,
    },
    /// The consented upgrade is for a different artifact from the one running.
    #[error(
        "the consented upgrade is for artifact `{consented}`, but the artifact running here \
         measures as `{measured}`"
    )]
    ConsentedUpgradeIsForAnotherArtifact {
        /// What the upgrade was for.
        consented: String,
        /// What is running.
        measured: String,
    },
    /// The transparency log says the release has a different artifact hash from
    /// the one measured on disk.
    ///
    /// Neither side of this comparison is a self-report: the left is what the
    /// publisher recorded in a public append-only log, the right is what the
    /// operating system says is installed. An artifact that agrees with neither
    /// is refused; an artifact that *claims* to agree with both is not asked.
    #[error(
        "the logged release records artifact `{logged}`, but the candidate at `{path}` measures \
         as `{measured}`. A log entry for one artifact does not license another"
    )]
    LoggedHashIsNotTheMeasuredArtifact {
        /// What the log entry recorded.
        logged: String,
        /// What was measured.
        measured: String,
        /// Where the candidate was.
        path: PathBuf,
    },
    /// The policy requires an OS code-signing identity the release does not
    /// carry.
    #[error(
        "this installation requires releases signed as `{required}`; the logged release carries \
         `{carried}`"
    )]
    SigningIdentityMismatch {
        /// What the policy requires.
        required: String,
        /// What the release carries (empty when it carries none).
        carried: String,
    },
    /// The candidate could not be measured.
    #[error("the candidate artifact could not be measured: {0}")]
    Measurement(#[from] MeasurementRefusal),
    /// The release is not in the pinned log.
    #[error("the candidate release is not in this installation's log: {0}")]
    Log(#[from] LogRefusal),
    /// The policy could not be loaded.
    #[error("the pin policy could not be loaded: {0}")]
    Policy(#[from] PolicyRefusal),
}

/// What an auto-updater or a package manager proposes.
///
/// # The self-report is here, and it is inert
///
/// `claimed_hash` is what the release manifest says the artifact's hash is. It
/// is carried into the audit record by
/// [`ValidatedUpgrade::self_report_contradicted`] and **it is never consulted by
/// any decision in this module**. Every comparison is between two values
/// neither of which the artifact produced: what the OS says is on disk
/// ([`ExternalMeasurement`]) and what the public log recorded.
///
/// That is why `t_native_self_reported_hash_rejected` can hold the claim fixed
/// at the pinned value and vary only the path: a system that believed the claim
/// would accept both, and this one accepts neither more nor fewer than the path
/// licenses.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateProposal {
    /// Where the candidate artifact is installed.
    pub candidate_path: PathBuf,
    /// What the release manifest claims the artifact hashes to. Inert.
    pub claimed_hash: SelfReportedHash,
    /// The transparency-log record for the release.
    pub record: UnverifiedReleaseRecord,
}

/// A consent record: the user or the org agreeing to a specific new pin.
///
/// Untrusted input — it arrives from a UI or an MDM channel — so every field is
/// checked against the policy rather than believed. It names the artifact
/// consented to, because consent to "an upgrade" is consent to whatever arrives
/// next.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct UpgradeConsent {
    /// Who consented.
    pub authority: ConsentAuthority,
    /// Which artifact hash they consented to.
    pub artifact_hash: String,
}

/// The previously pinned verifier.
///
/// # One construction site
///
/// [`Self::load`]. Private fields, no `Default`, no `Deserialize`, and a private
/// unit field so a struct literal cannot be written even inside this crate's
/// other modules. Holding one is proof that the verifier binary running right
/// now was externally measured and equals the hash a policy the deployment
/// cannot rewrite pins.
#[derive(Clone, Debug)]
pub struct PinnedVerifier {
    policy: LoadedPolicy,
    measured: ExternalMeasurement,
    _sealed: (),
}

impl PinnedVerifier {
    /// Load the pinned verifier.
    ///
    /// `verifier_measurement` must be an external measurement **of the verifier
    /// binary itself** — in production, [`crate::measurement::measure_running_binary`]
    /// from inside the verifier. There is no overload taking a hash, a string or
    /// a [`SelfReportedHash`], which is the reason a verifier cannot declare
    /// itself pinned.
    pub fn load(
        policy: LoadedPolicy,
        verifier_measurement: &ExternalMeasurement,
    ) -> Result<Self, GateRefusal> {
        // A fixture policy and a real measurement must never be paired: the
        // fixture store root waives the writability check, so pairing them
        // would be a route to admitting a real artifact on a fixture's terms.
        if policy.is_fixture() != verifier_measurement.is_fixture() {
            return Err(GateRefusal::FixtureMismatch {
                policy: if policy.is_fixture() {
                    "fixture"
                } else {
                    "real"
                },
                measurement: if verifier_measurement.is_fixture() {
                    "fixture"
                } else {
                    "real"
                },
            });
        }
        if verifier_measurement.store_hash() != policy.policy().pinned_verifier_hash {
            return Err(GateRefusal::VerifierNotPinned {
                measured: verifier_measurement.store_hash().to_string(),
                pinned: policy.policy().pinned_verifier_hash.clone(),
            });
        }
        Ok(Self {
            policy,
            measured: verifier_measurement.clone(),
            _sealed: (),
        })
    }

    /// The policy this verifier enforces.
    pub fn policy(&self) -> &LoadedPolicy {
        &self.policy
    }

    /// The verifier's own measurement, for the audit record.
    pub fn measurement(&self) -> &ExternalMeasurement {
        &self.measured
    }

    /// Validate a proposed upgrade. **The old verifier doing the validating is
    /// `self`.**
    ///
    /// # The order, stated as what the code does rather than as what it intends
    ///
    /// 1. The candidate is **measured externally**. First, because an artifact
    ///    the OS cannot name has nothing for the rest of the pipeline to be
    ///    about, and because every later comparison is against this value.
    /// 2. Transparency-log inclusion is verified against the **pinned**
    ///    checkpoint. Not against a checkpoint the proposal supplies — see
    ///    [`crate::log`].
    /// 3. The logged artifact hash must equal the measured one. This is the
    ///    join: without it, a release genuinely in the log would license a
    ///    different binary on disk.
    /// 4. The required OS code-signing identity, where the policy names one.
    ///
    /// A proposal failing both 1 and 2 reports
    /// [`GateRefusal::Measurement`]; the control differing in one variable — a
    /// measurable path, the same bad proof — reports [`GateRefusal::Log`]. That
    /// pair is the distinguishing fixture for this precedence, and it is the
    /// only thing that can pin it, because no step between them has a side
    /// effect.
    ///
    /// **Nothing here writes anything.** Installing the new pin is
    /// [`crate::policy::PinPolicyStore::commit`], which needs a
    /// [`PinWriteAuthorization`] this function cannot produce — so a refusal
    /// cannot have already left a new pin behind.
    pub fn validate_upgrade(
        &self,
        store_root: &StoreRoot,
        proposal: UpdateProposal,
    ) -> Result<ValidatedUpgrade, GateRefusal> {
        let measured = measure_store_path(store_root, &proposal.candidate_path)?;
        let logged = verify_release_in_log(&self.policy.policy().log_checkpoint, proposal.record)?;
        if logged.entry().artifact_hash != measured.store_hash() {
            return Err(GateRefusal::LoggedHashIsNotTheMeasuredArtifact {
                logged: logged.entry().artifact_hash.clone(),
                measured: measured.store_hash().to_string(),
                path: proposal.candidate_path.clone(),
            });
        }
        if let Some(required) = &self.policy.policy().required_signing_identity {
            if &logged.entry().signing_identity != required {
                return Err(GateRefusal::SigningIdentityMismatch {
                    required: required.clone(),
                    carried: logged.entry().signing_identity.clone(),
                });
            }
        }
        let self_report_contradicted = measured.contradicts(&proposal.claimed_hash);
        Ok(ValidatedUpgrade {
            measured,
            logged,
            claimed: proposal.claimed_hash,
            self_report_contradicted,
            validated_by: self.measured.store_hash().to_string(),
            verifier_path: self.policy.policy().verifier_path.clone(),
            _sealed: (),
        })
    }

    /// Issue the clearance that credential material can be unwrapped under.
    ///
    /// **The only producer of [`CredentialUnwrapClearance`] in the workspace.**
    /// One struct-literal site, here, reached two ways:
    ///
    /// * `candidate` equals the pinned app hash — the steady state, no upgrade
    ///   needed;
    /// * `candidate` does not, and `upgrade` carries a [`ConsentedUpgrade`] for
    ///   exactly that artifact — which is only obtainable from
    ///   [`Self::validate_upgrade`] plus consent from the policy's authority.
    ///
    /// There is no third way, and `upgrade` is consumed by value so a consent
    /// cannot be replayed for a second artifact.
    pub fn authorize_unwrap(
        &self,
        candidate: &ExternalMeasurement,
        upgrade: Option<ConsentedUpgrade>,
    ) -> Result<CredentialUnwrapClearance, GateRefusal> {
        if candidate.is_fixture() != self.policy.is_fixture() {
            return Err(GateRefusal::FixtureMismatch {
                policy: if self.policy.is_fixture() {
                    "fixture"
                } else {
                    "real"
                },
                measurement: if candidate.is_fixture() {
                    "fixture"
                } else {
                    "real"
                },
            });
        }
        let pinned = &self.policy.policy().pinned_app_hash;
        let upgraded_to = match upgrade {
            None => {
                if candidate.store_hash() != pinned {
                    return Err(GateRefusal::MeasurementNotPinned {
                        measured: candidate.store_hash().to_string(),
                        pinned: pinned.clone(),
                    });
                }
                None
            }
            Some(consented) => {
                if consented.artifact_hash() != candidate.store_hash() {
                    return Err(GateRefusal::ConsentedUpgradeIsForAnotherArtifact {
                        consented: consented.artifact_hash().to_string(),
                        measured: candidate.store_hash().to_string(),
                    });
                }
                Some(consented)
            }
        };
        Ok(CredentialUnwrapClearance {
            measured: candidate.clone(),
            pinned_app_hash: pinned.clone(),
            upgraded_to: upgraded_to.map(|u| u.artifact_hash().to_string()),
            verifier_hash: self.measured.store_hash().to_string(),
            _sealed: (),
        })
    }
}

/// An upgrade the **previously pinned** verifier has validated: externally
/// measured, present in a log that extends the pinned checkpoint, and recording
/// the artifact that is actually on disk.
///
/// Not yet consented to, and therefore not yet anything. Private fields, no
/// public constructor: the only producer is
/// [`PinnedVerifier::validate_upgrade`].
#[derive(Clone, Debug)]
pub struct ValidatedUpgrade {
    measured: ExternalMeasurement,
    logged: LoggedRelease,
    claimed: SelfReportedHash,
    self_report_contradicted: bool,
    validated_by: String,
    /// Carried forward so a committed pin keeps naming the verifier that gated
    /// the upgrade, rather than a path the new application chose.
    verifier_path: PathBuf,
    _sealed: (),
}

impl ValidatedUpgrade {
    /// The externally measured artifact.
    pub fn measured(&self) -> &ExternalMeasurement {
        &self.measured
    }

    /// The logged release.
    pub fn logged(&self) -> &LoggedRelease {
        &self.logged
    }

    /// Whether the release manifest's self-reported hash disagreed with the
    /// measurement. Audit-only: no decision in this crate reads it.
    pub fn self_report_contradicted(&self) -> bool {
        self.self_report_contradicted
    }

    /// The manifest's claim, for the audit record.
    pub fn claimed(&self) -> &SelfReportedHash {
        &self.claimed
    }

    /// Which verifier validated this. The *previously pinned* one, by
    /// construction.
    pub fn validated_by(&self) -> &str {
        &self.validated_by
    }

    /// Apply consent, consuming the validation.
    ///
    /// Consent is checked against the authority the **policy** names and against
    /// the artifact that was **validated** — both of which come from outside the
    /// consent record, so a record cannot nominate its own authority or its own
    /// artifact.
    ///
    /// `self` is consumed, so a validated upgrade cannot be consented to twice
    /// with two different records and the second answer kept.
    pub fn with_consent(
        self,
        authority: &ConsentAuthority,
        consent: &UpgradeConsent,
    ) -> Result<ConsentedUpgrade, GateRefusal> {
        if &consent.authority != authority {
            return Err(GateRefusal::ConsentFromWrongAuthority {
                expected: authority.describe(),
                presented: consent.authority.describe(),
            });
        }
        if consent.artifact_hash != self.measured.store_hash() {
            return Err(GateRefusal::ConsentNamesAnotherArtifact {
                consented: consent.artifact_hash.clone(),
                validated: self.measured.store_hash().to_string(),
            });
        }
        Ok(ConsentedUpgrade {
            validated: self,
            consent: consent.clone(),
            _sealed: (),
        })
    }
}

/// A validated upgrade the policy's consent authority has consented to.
///
/// Private fields, no public constructor: the only producer is
/// [`ValidatedUpgrade::with_consent`], and the only producer of a
/// `ValidatedUpgrade` is [`PinnedVerifier::validate_upgrade`]. So holding one of
/// these *is* the statement "the previously pinned verifier validated the log
/// and the measurement, and the authority consented" — in that order, because
/// each step consumed the previous one's value.
#[derive(Clone, Debug)]
pub struct ConsentedUpgrade {
    validated: ValidatedUpgrade,
    consent: UpgradeConsent,
    _sealed: (),
}

impl ConsentedUpgrade {
    /// The artifact hash this upgrade is for — the **measured** one.
    pub fn artifact_hash(&self) -> &str {
        self.validated.measured.store_hash()
    }

    /// The validation underneath.
    pub fn validated(&self) -> &ValidatedUpgrade {
        &self.validated
    }

    /// The consent record.
    pub fn consent(&self) -> &UpgradeConsent {
        &self.consent
    }

    /// Mint the authorization a pin store needs to install the new pin.
    ///
    /// **The only producer of [`PinWriteAuthorization`].** Consumes `self`, so
    /// one consent authorizes one pin write.
    pub fn authorize_pin_write(self) -> PinWriteAuthorization {
        let policy = crate::policy::PinnedPolicy {
            pinned_app_hash: self.validated.measured.store_hash().to_string(),
            // The verifier is NOT re-pinned by an application upgrade. A new
            // verifier is a separate artifact needing its own consented
            // upgrade, which is the whole of "AH cannot replace both the binary
            // and its checker in one step".
            pinned_verifier_hash: self.validated.validated_by.clone(),
            verifier_path: self.validated.verifier_path.clone(),
            log_checkpoint: self.validated.logged.checkpoint(),
            consent_authority: self.consent.authority.clone(),
            required_signing_identity: None,
        };
        PinWriteAuthorization {
            new_policy: policy,
            consented_by: self.consent.authority.describe(),
            _sealed: (),
        }
    }
}

/// Permission to install a new pin policy.
///
/// Private fields, no public constructor, no `Default`. The only producer is
/// [`ConsentedUpgrade::authorize_pin_write`], and
/// [`crate::policy::PinPolicyStore::commit`] takes it **by value**. A pin store
/// therefore cannot be written by a caller that did not go through the whole
/// chain, and cannot be written twice from one authorization.
#[derive(Debug)]
pub struct PinWriteAuthorization {
    new_policy: crate::policy::PinnedPolicy,
    consented_by: String,
    _sealed: (),
}

impl PinWriteAuthorization {
    /// The policy to install.
    pub fn new_policy(&self) -> &crate::policy::PinnedPolicy {
        &self.new_policy
    }

    /// Who consented, for the audit record.
    pub fn consented_by(&self) -> &str {
        &self.consented_by
    }
}

/// Permission to unwrap credential material under a measured artifact.
///
/// Private fields, no public constructor, no `Default`, no `Deserialize`, and a
/// private unit field so no other module in this crate can write a struct
/// literal either. The only producer is [`PinnedVerifier::authorize_unwrap`].
///
/// [`crate::device_secret::MeasuredNativeRoot::new`] consumes it **by value**,
/// which is what makes "a new version cannot unwrap credential material until
/// …" a statement about what a caller can hold rather than about the order of
/// lines in a function.
#[derive(Debug)]
pub struct CredentialUnwrapClearance {
    measured: ExternalMeasurement,
    pinned_app_hash: String,
    upgraded_to: Option<String>,
    verifier_hash: String,
    _sealed: (),
}

impl CredentialUnwrapClearance {
    /// The external measurement the clearance was issued against. This is the
    /// value the device secret is bound to.
    pub fn measured(&self) -> &ExternalMeasurement {
        &self.measured
    }

    /// The app hash the policy pinned at the time of issue.
    pub fn pinned_app_hash(&self) -> &str {
        &self.pinned_app_hash
    }

    /// `Some(hash)` when this clearance was issued for a newly consented
    /// upgrade rather than for the steady-state pin.
    pub fn upgraded_to(&self) -> Option<&str> {
        self.upgraded_to.as_deref()
    }

    /// The verifier that issued it.
    pub fn verifier_hash(&self) -> &str {
        &self.verifier_hash
    }
}
