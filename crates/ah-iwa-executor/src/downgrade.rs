// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore disconfirming iwa swbn unrepresentable

//! **Downgrade resistance** (deliverable 5): the four checks that must complete
//! before any DEK or credential material is released, and the structural reason
//! there is no AH-server-controlled decision point.
//!
//! # The deliverable, verbatim
//!
//! > **Downgrade resistance**: before any DEK or credential material is
//! > unwrapped, the client-side verifier independently checks (a) IWA identity
//! > (`isolated-app://` origin ↔ signing key), (b) transparency-log inclusion,
//! > (c) the reproducible-build measurement, and (d) the user-pinned hash — with
//! > **no AH-server-controlled decision point**.
//!
//! # Where each check lives, and why it is not here
//!
//! Three of the four are **other modules' types**, and that is the design rather
//! than an accident of layering. A check written as an `if` in this function is
//! a check a census row can delete; a check expressed as *"the argument has a
//! type whose only producer performed the check"* is not.
//!
//! | clause | established by | what the value proves |
//! |---|---|---|
//! | (a) IWA identity | [`crate::swbn::verify`] → `VerifiedSignedBundle` → [`crate::monitor::ClientVerifierBasis::isolated_web_app`] | the declared `isolated-app://` id is the id the **signing key in the block** derives, and `verify_strict` accepted the signature over the bundle |
//! | (b) log inclusion | `ah_native_root::log::verify_release_in_log` → `LoggedRelease`, reached through [`crate::monitor::ReferenceMonitor::attest`] | an RFC 6962 inclusion proof *and* a consistency proof from the **client's pinned** checkpoint |
//! | (c) reproducible-build measurement | [`crate::distribution::verify_distribution`] → `VerifiedDistribution` | `sha256(canonical .swbn bytes)` equals the record's digest, the CID independently carries the same digest, and a build derivation is named |
//! | (d) the user-pinned hash | [`PinnedIwaRelease::release`] — **here** | the measurement equals the hash the user pinned, or a `ConsentedUpgrade` from M23's chain names exactly it |
//!
//! So this module owns exactly one of the four, and the other three arrive as
//! values that cannot be constructed without having been checked. A reorder
//! probe has nothing to move: there is no earlier position for a check whose
//! output the next stage consumes.
//!
//! # "No AH-server-controlled decision point", stated as what the signature permits
//!
//! The honest way to make that claim checkable is to enumerate what
//! [`PinnedIwaRelease::release`] takes and say, for each, who controls it:
//!
//! * `self` — the **local** pin: the pinned bundle id, the pinned measurement,
//!   and the pinned log checkpoint. Local state, from a policy at a path the
//!   deployment cannot rewrite.
//! * `verdict: MonitorVerdict` — produced by the **independent** monitor from a
//!   log proof against the *local* checkpoint. The server supplies the proof;
//!   it does not supply the verdict, and a proof against the wrong history is a
//!   refusal.
//! * `upgrade: Option<ConsentedUpgrade>` — from M23's chain: the previously
//!   pinned verifier validated it and the policy's consent authority consented.
//!
//! There is **no boolean, no status code, no "allowed" field and no policy
//! object** a server could send. `t_iwa_downgrade_resistance` drives the
//! disconfirming form of that claim: every field an attacker controls is varied
//! at a fixed pin, and the verdict changes only with the bytes.
//!
//! # Why a version comparison is NOT the downgrade check
//!
//! The obvious implementation of "downgrade resistance" is *refuse a version
//! lower than the one running*, and it is wrong in both directions. It accepts a
//! malicious release that numbers itself higher, and it refuses a legitimate
//! roll-back the user explicitly consented to. The pin is the authority: the
//! measurement must be the pinned one, or somebody with authority must have
//! consented to this specific artifact. A version is carried into
//! [`ReleasedCredentialMaterial::release_version`] for the audit record and
//! **no decision reads it** — the same treatment M23 gives a self-reported hash,
//! for the same reason.

use ah_native_root::log::LogCheckpoint;
use ah_native_root::policy::ConsentAuthority;

use crate::monitor::MonitorVerdict;
use crate::swbn::SignedWebBundleId;

/// A consent record for an IWA upgrade. **Untrusted.**
///
/// # Why this is not `ah_native_root`'s `UpgradeConsent`
///
/// Because the two name things in different namespaces, and conflating them was
/// a real defect this milestone's own tests caught. M23's consent names a
/// **native store hash**; an IWA upgrade is consent to a specific
/// `sha256(canonical .swbn bytes)`. A single type would have one `String` field
/// standing for two identifier spaces, which is exactly the shape the type
/// system cannot help with — and a consent for the native artifact would have
/// silently failed to authorize any release.
///
/// What *is* shared is the [`ConsentAuthority`], because who may consent is one
/// fact about an installation and should have one definition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IwaUpgradeConsent {
    /// Who consented.
    pub authority: ConsentAuthority,
    /// `sha256(canonical .swbn bytes)` of the release consented to.
    pub measurement: String,
}

/// An upgrade the installation's own consent authority has consented to.
///
/// Private fields, a private unit field, no public constructor, no `Default`,
/// no `Deserialize`: the only producer is [`Self::record`], which needs a
/// [`MonitorVerdict`].
///
/// # The authority is not a parameter
///
/// [`Self::record`] reads it from the verdict, which read it from the monitor's
/// **pinned policy** — resistant local state. M10 lost a round to a check handed
/// the value's own timestamp as `now`; a `record` taking the authority beside
/// the consent record could be handed `consent.authority` and the comparison
/// would compute the same answer on both sides. There is no parameter through
/// which that can happen here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsentedIwaUpgrade {
    measurement: String,
    consented_by: String,
    _sealed: (),
}

impl ConsentedIwaUpgrade {
    /// Record consent against a monitor's verdict.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefusal::ConsentFromWrongAuthority`] and
    /// [`ReleaseRefusal::ConsentNamesAnotherRelease`].
    pub fn record(
        verdict: &MonitorVerdict,
        consent: &IwaUpgradeConsent,
    ) -> Result<Self, ReleaseRefusal> {
        let expected = verdict.consent_authority();
        if &consent.authority != expected {
            return Err(ReleaseRefusal::ConsentFromWrongAuthority {
                expected: expected.describe(),
                presented: consent.authority.describe(),
            });
        }
        if consent.measurement != verdict.measurement_hex() {
            return Err(ReleaseRefusal::ConsentNamesAnotherRelease {
                consented: consent.measurement.clone(),
                attested: verdict.measurement_hex().to_string(),
            });
        }
        Ok(Self {
            measurement: consent.measurement.clone(),
            consented_by: consent.authority.describe(),
            _sealed: (),
        })
    }

    /// The release consented to.
    pub fn measurement(&self) -> &str {
        &self.measurement
    }

    /// Who consented, for the audit record.
    pub fn consented_by(&self) -> &str {
        &self.consented_by
    }
}

/// Why credential material was not released.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ReleaseRefusal {
    /// The verified bundle's origin is not the origin the user pinned.
    ///
    /// Clause (a)'s second half. [`crate::swbn::verify`] establishes that the
    /// origin is *the signing key's*; this establishes that it is *the key the
    /// user pinned*. A validly-signed bundle from another key is a different
    /// app, and installing it under this pin would be the operator substitution
    /// the whole mode exists to prevent.
    #[error(
        "this release is `{found}`; this installation is pinned to the origin `{pinned}`. An \
         `isolated-app://` origin IS the signing key, so another origin is another developer"
    )]
    NotThePinnedOrigin {
        /// The release's origin.
        found: String,
        /// The pinned origin.
        pinned: String,
    },
    /// The origin asking for strong-tier release is not key-derived.
    ///
    /// The gate a `browser_dns_trusted_ah_runtime` executor hits if it asks for
    /// this mode's guarantee: an `https://` origin is whatever the party holding
    /// DNS and TLS says it is, so there is no signing key to derive it from and
    /// no measurement that could be bound to it. Refused with its own value
    /// rather than by failing to parse, because *"that is a DNS origin"* is the
    /// actionable thing to say.
    #[error(
        "`{presented}` is not an `{scheme}://` origin, so it is not derived from a signing key; \
         a DNS origin cannot be granted the operator-non-exfiltration tier, which is why \
         `browser_dns_trusted_ah_runtime` must not claim it. {detail}"
    )]
    OriginIsNotKeyDerived {
        /// What asked.
        presented: String,
        /// The scheme that would have been required.
        scheme: &'static str,
        /// Why the presented origin is not one.
        detail: String,
    },
    /// The monitor attested a release whose measurement is not the pinned one,
    /// and nobody consented to it.
    ///
    /// Clause (d), and the arm a downgrade lands on: an **older** release that
    /// is validly signed, genuinely logged, correctly measured and reproducibly
    /// built still is not the artifact this installation is pinned to.
    #[error(
        "the attested release measures as `{measured}`; this installation is pinned to \
         `{pinned}` and nobody consented to a change. A release that is older, signed and logged \
         is still not the release that was pinned"
    )]
    MeasurementIsNotPinned {
        /// What was attested.
        measured: String,
        /// What is pinned.
        pinned: String,
    },
    /// A consented upgrade for a different release from the one being released.
    ///
    /// Distinct from [`Self::ConsentNamesAnotherRelease`], which fires while the
    /// consent is being *recorded* against a verdict. This one fires at
    /// *release* time, when a consent recorded for one release is presented with
    /// another's verdict — reachable because `ConsentedIwaUpgrade` is a value
    /// that can be carried between the two calls.
    #[error(
        "the consented upgrade names release `{consented}`; the release being cleared measures \
         as `{measured}`"
    )]
    ConsentIsForAnotherArtifact {
        /// What consent named.
        consented: String,
        /// What is being cleared.
        measured: String,
    },
    /// The monitor's verdict came from a log history this installation has not
    /// pinned.
    ///
    /// Defence in depth over the monitor, and a join of two **separately
    /// installed** facts: the monitor's policy names a checkpoint, this pin
    /// names a checkpoint, and a verdict from a correctly-working monitor
    /// pinned to a *different* log would otherwise be accepted here.
    ///
    /// Compared against [`crate::monitor::MonitorVerdict::pinned_checkpoint`] —
    /// the one the monitor verified the consistency proof **from** — and not
    /// against the one the inclusion proof was **in**. The second is the
    /// publisher's and is necessarily larger, because a log grows; an earlier
    /// draft compared it and could never hold.
    #[error(
        "the verdict verified from a log of {verdict_tree_size} entries rooted at \
         {verdict_root:02x?}; this pin names a log of {pinned_tree_size} entries rooted at \
         {pinned_root:02x?}"
    )]
    VerdictIsAgainstAnotherLog {
        /// The checkpoint the verdict verified from.
        verdict_tree_size: u64,
        /// Its root.
        verdict_root: Vec<u8>,
        /// The pin's checkpoint size.
        pinned_tree_size: u64,
        /// The pin's checkpoint root.
        pinned_root: Vec<u8>,
    },
    /// The inclusion proof was in a log no larger than the pinned one.
    ///
    /// A release is appended, so the history it is proved in must be at least as
    /// large as the one the client pinned. Kept as a separate arm from
    /// [`Self::VerdictIsAgainstAnotherLog`] because a *shrinking* log is a
    /// different fact from a *forked* one, and a reader holding the two sizes
    /// wants to know which.
    #[error(
        "the inclusion proof was in a log of {proved_in} entries, which is smaller than the \
         pinned {pinned}; a log only grows"
    )]
    ProvedInASmallerLog {
        /// The size the inclusion proof was in.
        proved_in: u64,
        /// The pinned size.
        pinned: u64,
    },
    /// The consent record is not from the authority the monitor's policy names.
    #[error(
        "the upgrade was consented to by `{presented}`, but this installation's consent \
         authority is `{expected}`"
    )]
    ConsentFromWrongAuthority {
        /// Who the policy names.
        expected: String,
        /// Who presented a record.
        presented: String,
    },
    /// The consent record names a release the monitor did not attest.
    #[error(
        "the consent record names the release `{consented}`; the monitor attested `{attested}`. \
         Consent is to a specific release, not to upgrading in general"
    )]
    ConsentNamesAnotherRelease {
        /// What consent named.
        consented: String,
        /// What was attested.
        attested: String,
    },
    /// The monitor was not independent of the artifact it attested.
    ///
    /// Re-checked here because the pin is what decides *which* subject matters:
    /// a monitor can be independent of one artifact and be another.
    #[error(
        "the verdict's monitor is pinned to `{monitor}` and attested the subject `{subject}`; \
         this release's measurement is `{measured}`"
    )]
    VerdictSubjectIsNotTheRelease {
        /// The monitor's hash.
        monitor: String,
        /// What the verdict's independence recorded as its subject.
        subject: String,
        /// The measurement being released against.
        measured: String,
    },
}

/// What the user pinned.
///
/// # Public fields, deliberately
///
/// This is **local state** — it is read from the pin policy, which lives at a
/// path the deployment cannot rewrite, and the resistance comes from where it is
/// stored rather than from this type. Making the fields private would imply a
/// guarantee the type does not provide, which is the "no public constructor"
/// claim on a struct that hands the value out anyway.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinnedIwaRelease {
    /// The `isolated-app://` origin the user pinned — and therefore the signing
    /// key, because the origin is the key.
    pub pinned_bundle_id: SignedWebBundleId,
    /// `sha256(canonical .swbn bytes)` of the pinned release, lowercase hex.
    pub pinned_measurement: String,
    /// The transparency-log checkpoint this installation has pinned.
    pub pinned_checkpoint: LogCheckpoint,
}

/// The gate an executor origin passes before it can ask for the strong tier.
///
/// # Why this exists as a function rather than as a comment
///
/// The default executor is `browser_dns_trusted_ah_runtime`, served from a DNS
/// origin, and the milestone's first sentence is that it **must not** claim
/// operator-non-exfiltration. That is a refusal, and a refusal needs somewhere
/// to happen: without this, the DNS case is "unrepresentable" only in the sense
/// that nobody wrote the code, which is not a guarantee.
///
/// Returns the bundle id — so the successful path hands back a value derived
/// from the key rather than the string that was presented.
///
/// # Errors
///
/// [`ReleaseRefusal::OriginIsNotKeyDerived`] for an `https://` origin, a bare
/// host, an `isolated-app://` URL whose host is not a possible Signed Web Bundle
/// ID, and the empty string.
pub fn strong_tier_origin(presented: &str) -> Result<SignedWebBundleId, ReleaseRefusal> {
    let scheme_prefix = format!("{}://", crate::swbn::ISOLATED_APP_SCHEME);
    let Some(host) = presented.strip_prefix(&scheme_prefix) else {
        return Err(ReleaseRefusal::OriginIsNotKeyDerived {
            presented: presented.to_string(),
            scheme: crate::swbn::ISOLATED_APP_SCHEME,
            detail: "the scheme is not the Isolated Web App scheme".into(),
        });
    };
    // No path, no port, no credentials: this is an *origin*. A trailing slash
    // makes it a URL, and the distinction has cost this campaign a round.
    if host.contains('/') || host.contains(':') || host.contains('@') {
        return Err(ReleaseRefusal::OriginIsNotKeyDerived {
            presented: presented.to_string(),
            scheme: crate::swbn::ISOLATED_APP_SCHEME,
            detail: "an origin carries no path, port or credentials".into(),
        });
    }
    SignedWebBundleId::parse(host).map_err(|err| ReleaseRefusal::OriginIsNotKeyDerived {
        presented: presented.to_string(),
        scheme: crate::swbn::ISOLATED_APP_SCHEME,
        detail: err.to_string(),
    })
}

impl PinnedIwaRelease {
    /// Release credential material for an attested release.
    ///
    /// # The arguments are the claim
    ///
    /// See the module header: `self` is local, `verdict` is the independent
    /// monitor's, `upgrade` is M23's consented chain. Nothing a server sends
    /// appears in this signature, which is how *"no AH-server-controlled
    /// decision point"* is made checkable rather than asserted.
    ///
    /// # Errors
    ///
    /// [`ReleaseRefusal`], one arm per stage, so a fixture can assert **which**
    /// stage answered.
    pub fn release(
        &self,
        verdict: MonitorVerdict,
        upgrade: Option<ConsentedIwaUpgrade>,
    ) -> Result<ReleasedCredentialMaterial, ReleaseRefusal> {
        // (a) The basis must be an IWA for the ORIGIN THIS PIN NAMES, or a
        // certified equivalent verifier. Checked first because every later
        // comparison is about a release of *this* app.
        match verdict.basis() {
            crate::monitor::ClientVerifierBasis::IsolatedWebApp { bundle_id } => {
                if bundle_id != &self.pinned_bundle_id {
                    return Err(ReleaseRefusal::NotThePinnedOrigin {
                        found: bundle_id.origin(),
                        pinned: self.pinned_bundle_id.origin(),
                    });
                }
            }
            crate::monitor::ClientVerifierBasis::EquivalentVerifier { .. } => {
                // A certificate exists only for a verifier that met all seven
                // clauses and passed external review, so there is nothing
                // further to check here — holding the value is the check. The
                // arm is kept distinct from the IWA arm so a reader can see that
                // the two routes are both represented and neither is a fallback
                // for the other.
            }
        }

        // The verdict's log history must be the one this pin names. Two
        // separately-installed facts, joined — the monitor's policy named one
        // checkpoint and this pin names another, and nothing upstream compares
        // them.
        let verdict_checkpoint = verdict.pinned_checkpoint();
        if verdict_checkpoint != self.pinned_checkpoint {
            return Err(ReleaseRefusal::VerdictIsAgainstAnotherLog {
                verdict_tree_size: verdict_checkpoint.tree_size,
                verdict_root: verdict_checkpoint.root.to_vec(),
                pinned_tree_size: self.pinned_checkpoint.tree_size,
                pinned_root: self.pinned_checkpoint.root.to_vec(),
            });
        }
        // And the inclusion proof must be in a history at least as large. A log
        // only grows, so a smaller one is not an extension of anything.
        if verdict.proved_in().tree_size < self.pinned_checkpoint.tree_size {
            return Err(ReleaseRefusal::ProvedInASmallerLog {
                proved_in: verdict.proved_in().tree_size,
                pinned: self.pinned_checkpoint.tree_size,
            });
        }

        // The verdict's monitor must have been independent of THIS release.
        if verdict.independence().subject_hash() != verdict.measurement_hex() {
            return Err(ReleaseRefusal::VerdictSubjectIsNotTheRelease {
                monitor: verdict.independence().monitor_hash().to_string(),
                subject: verdict.independence().subject_hash().to_string(),
                measured: verdict.measurement_hex().to_string(),
            });
        }

        // (d) The user-pinned hash, or a consented upgrade naming exactly this
        // artifact. There is no third route and `upgrade` is consumed by value,
        // so one consent authorizes one release.
        let measured = verdict.measurement_hex().to_string();
        let upgraded_from = match upgrade {
            None => {
                if measured != self.pinned_measurement {
                    return Err(ReleaseRefusal::MeasurementIsNotPinned {
                        measured,
                        pinned: self.pinned_measurement.clone(),
                    });
                }
                None
            }
            Some(consented) => {
                if consented.measurement() != measured {
                    return Err(ReleaseRefusal::ConsentIsForAnotherArtifact {
                        consented: consented.measurement().to_string(),
                        measured,
                    });
                }
                Some(self.pinned_measurement.clone())
            }
        };

        Ok(ReleasedCredentialMaterial {
            origin: self.pinned_bundle_id.origin(),
            measurement: verdict.measurement_hex().to_string(),
            release_version: verdict.logged_version().to_string(),
            monitor_hash: verdict.independence().monitor_hash().to_string(),
            monitor_externally_pinned: verdict.independence().externally_pinned(),
            checkpoint: verdict_checkpoint,
            proved_in: verdict.proved_in(),
            log_index: verdict.log_index(),
            upgraded_from,
            basis: verdict.basis().describe(),
            _sealed: (),
        })
    }
}

/// Permission to unwrap a DEK or credential material for an IWA release.
///
/// Private fields, a private unit field, no public constructor, no `Default`, no
/// `Deserialize`. The only producer is [`PinnedIwaRelease::release`], so holding
/// one is the statement *"clauses (a) through (d) all completed, against this
/// installation's own pin, under an independent monitor's verdict"* — the thing
/// the deliverable asks to happen **before** any material is unwrapped, expressed
/// so that "before" is ownership rather than line order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReleasedCredentialMaterial {
    origin: String,
    measurement: String,
    release_version: String,
    monitor_hash: String,
    monitor_externally_pinned: bool,
    checkpoint: LogCheckpoint,
    proved_in: LogCheckpoint,
    log_index: u64,
    upgraded_from: Option<String>,
    basis: String,
    _sealed: (),
}

impl ReleasedCredentialMaterial {
    /// The origin the material is bound to.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// `sha256(canonical .swbn bytes)` of the release that was cleared.
    pub fn measurement(&self) -> &str {
        &self.measurement
    }

    /// The version the log recorded. **Audit only** — no decision reads it, for
    /// the reason in this module's header.
    pub fn release_version(&self) -> &str {
        &self.release_version
    }

    /// Which monitor cleared it.
    pub fn monitor_hash(&self) -> &str {
        &self.monitor_hash
    }

    /// Whether that monitor's pin was at a location the deployment cannot
    /// rewrite. `false` only for a fixture, and carried here rather than
    /// discarded so a fixture-cleared release is distinguishable in an audit
    /// record from a production one.
    pub fn monitor_externally_pinned(&self) -> bool {
        self.monitor_externally_pinned
    }

    /// The checkpoint this installation pinned, which the monitor verified
    /// consistency from.
    pub fn checkpoint(&self) -> LogCheckpoint {
        self.checkpoint
    }

    /// The checkpoint the inclusion proof was in — the publisher's, reconciled
    /// with [`Self::checkpoint`] by a consistency proof.
    pub fn proved_in(&self) -> LogCheckpoint {
        self.proved_in
    }

    /// The leaf index of the release in the log.
    pub fn log_index(&self) -> u64 {
        self.log_index
    }

    /// `Some(old measurement)` when this release was cleared by a consented
    /// upgrade rather than by the steady-state pin.
    pub fn upgraded_from(&self) -> Option<&str> {
        self.upgraded_from.as_deref()
    }

    /// What the client-side verifier was, for the audit record.
    pub fn basis(&self) -> &str {
        &self.basis
    }

    /// Whether this release may claim operator-non-exfiltration.
    ///
    /// *"Absent that monitor, the mode must not claim
    /// operator-non-exfiltration"* — so the claim is a function of the material
    /// that was released, and a release that got here went through a monitor by
    /// construction. The remaining condition is the one a fixture cannot
    /// satisfy: the monitor's pin has to be externally owned.
    pub fn may_claim_operator_non_exfiltration(&self) -> bool {
        self.monitor_externally_pinned
    }
}
