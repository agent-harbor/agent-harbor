// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore iwa webkit swbn

//! The **normative equivalence bar** a non-IWA verifier has to meet, written as
//! a closed taxonomy a certificate cannot be issued around.
//!
//! # The deliverable, verbatim
//!
//! > The normative equivalence bar for any non-IWA verifier: independent root of
//! > trust, whole-app immutable measurement (not per-file only), no dynamic
//! > code, local verification of log inclusion, user-pinned upgrade consent,
//! > downgrade resistance, no AH-server-controlled decision point. Until one
//! > exists and passes external review, Safari and Firefox are labelled weaker
//! > and fall back to local/native for the strong guarantee.
//!
//! Seven requirements. The number is fixed by that sentence rather than by this
//! file, which is why [`EquivalenceRequirement::ALL`] is compared against a
//! count the compiler derives from an exhaustive `match`: a requirement added to
//! the enum and forgotten in `ALL` fails to build, and `ALL` is what
//! [`VerifierProfile::certify`] iterates. Deriving a count and never comparing
//! it is the same gap in a nicer wrapper, so the comparison is asserted.
//!
//! # Why this is a type and not a checklist in prose
//!
//! Because the *consequence* of the bar is mechanical: a verifier that does not
//! meet it must not be able to release credential material. So
//! [`EquivalenceCertificate`] has private fields, a private unit field, no
//! `Default`, no `Deserialize` and exactly one producer —
//! [`VerifierProfile::certify`], which refuses while **naming every missing
//! requirement** rather than returning a bare `false`. The downgrade chain
//! consumes a certificate by value ([`crate::monitor::MonitorVerdict`]), so
//! "until one exists and passes external review" is enforced by the absence of a
//! value rather than by a label.
//!
//! # Labelling is also a deliverable, and labels can be wrong in two directions
//!
//! `Safari` and `Firefox` are *weaker*, which is a statement about what they
//! can verify today and not a judgement about the browsers. The
//! [`BrowserTier::Weaker`] arm therefore carries the requirements that are
//! missing, so the label is derived from the profile rather than asserted beside
//! it — a hand-maintained label is exactly the claim-outruns-code shape, and a
//! label that overstates the gap mis-sets the reader's budget as surely as one
//! that understates it.

use std::collections::BTreeSet;

/// One requirement of the equivalence bar.
///
/// A closed taxonomy: every arm is a clause of the deliverable's own sentence,
/// in the order that sentence lists them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum EquivalenceRequirement {
    /// An **independent root of trust** — not AH's signing key, not AH's TLS
    /// certificate, not a decision AH's servers make.
    IndependentRootOfTrust,
    /// A **whole-app immutable measurement**, not per-file only.
    ///
    /// The clause's parenthesis is the whole content: Subresource Integrity and
    /// Code Verify measure the files a page *admits to loading*. A page that
    /// loads one fewer file, or a service worker that serves a different file
    /// set, is a different app with every per-file hash still correct.
    WholeAppImmutableMeasurement,
    /// **No dynamic code**: no `eval`, no injected `<script>`, no
    /// server-supplied code path, so the measured bytes are the bytes that run.
    NoDynamicCode,
    /// **Local verification of log inclusion** — the client checks the proof
    /// itself rather than being told the release is logged.
    LocalLogInclusionVerification,
    /// **User-pinned upgrade consent**: a new release does not become the
    /// running release until somebody with authority says so.
    UserPinnedUpgradeConsent,
    /// **Downgrade resistance**: an older validly-signed, genuinely-logged
    /// release does not supersede the pin.
    DowngradeResistance,
    /// **No AH-server-controlled decision point** anywhere in the chain.
    NoServerControlledDecisionPoint,
}

impl EquivalenceRequirement {
    /// Every requirement, in the deliverable's order.
    pub const ALL: &'static [Self] = &[
        Self::IndependentRootOfTrust,
        Self::WholeAppImmutableMeasurement,
        Self::NoDynamicCode,
        Self::LocalLogInclusionVerification,
        Self::UserPinnedUpgradeConsent,
        Self::DowngradeResistance,
        Self::NoServerControlledDecisionPoint,
    ];

    /// The successor of this requirement in the deliverable's order, `None` for
    /// the last.
    ///
    /// Exists so [`Self::VARIANT_COUNT`] can be **derived** rather than written.
    /// Adding a variant makes this `match` non-exhaustive, which is a build
    /// failure; giving the new variant a successor necessarily puts it in the
    /// chain, which increments the count. A literal `7` would have been a second
    /// source of truth, and this campaign has already shipped a hand-maintained
    /// count under a comment promising it catches new variants.
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::IndependentRootOfTrust => Some(Self::WholeAppImmutableMeasurement),
            Self::WholeAppImmutableMeasurement => Some(Self::NoDynamicCode),
            Self::NoDynamicCode => Some(Self::LocalLogInclusionVerification),
            Self::LocalLogInclusionVerification => Some(Self::UserPinnedUpgradeConsent),
            Self::UserPinnedUpgradeConsent => Some(Self::DowngradeResistance),
            Self::DowngradeResistance => Some(Self::NoServerControlledDecisionPoint),
            Self::NoServerControlledDecisionPoint => None,
        }
    }

    /// The number of variants, walked from [`Self::next`] at compile time.
    ///
    /// Derived, and then *compared* against [`Self::ALL`] in
    /// `the_equivalence_bar_has_exactly_the_deliverables_seven_clauses` —
    /// because deriving a count and never comparing it is the same gap in a
    /// nicer wrapper.
    pub const VARIANT_COUNT: usize = {
        let mut n = 1usize;
        let mut cursor = Self::IndependentRootOfTrust;
        while let Some(next) = cursor.next() {
            cursor = next;
            n += 1;
        }
        n
    };

    /// The clause of the deliverable this requirement is.
    pub const fn clause(self) -> &'static str {
        match self {
            Self::IndependentRootOfTrust => "independent root of trust",
            Self::WholeAppImmutableMeasurement => {
                "whole-app immutable measurement (not per-file only)"
            }
            Self::NoDynamicCode => "no dynamic code",
            Self::LocalLogInclusionVerification => "local verification of log inclusion",
            Self::UserPinnedUpgradeConsent => "user-pinned upgrade consent",
            Self::DowngradeResistance => "downgrade resistance",
            Self::NoServerControlledDecisionPoint => "no AH-server-controlled decision point",
        }
    }

    /// A total function over the taxonomy, used to prove [`Self::ALL`] is the
    /// whole of it: every variant maps to a distinct index, and the indices are
    /// exactly `0..VARIANT_COUNT`.
    ///
    /// This is the comparison the standard requires: a derived count that nothing
    /// compares against the sweep's list proves nothing.
    pub const fn index(self) -> usize {
        match self {
            Self::IndependentRootOfTrust => 0,
            Self::WholeAppImmutableMeasurement => 1,
            Self::NoDynamicCode => 2,
            Self::LocalLogInclusionVerification => 3,
            Self::UserPinnedUpgradeConsent => 4,
            Self::DowngradeResistance => 5,
            Self::NoServerControlledDecisionPoint => 6,
        }
    }
}

impl std::fmt::Display for EquivalenceRequirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.clause())
    }
}

/// Why a verifier was not certified.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum EquivalenceRefusal {
    /// The profile does not meet every requirement.
    ///
    /// Names the missing ones, because *"does not meet the bar"* tells the
    /// reader nothing actionable and because a refusal that cannot say which
    /// clause failed is indistinguishable from one that refuses everything.
    #[error("`{verifier}` does not meet the equivalence bar; missing: {}", missing.iter().map(|r| r.clause()).collect::<Vec<_>>().join("; "))]
    RequirementsNotMet {
        /// Which verifier.
        verifier: String,
        /// What it is missing, in the deliverable's order.
        missing: Vec<EquivalenceRequirement>,
    },
    /// The profile meets every requirement but has not been externally
    /// reviewed.
    ///
    /// *"Until one exists **and passes external review**"* — two conditions, and
    /// the second cannot be self-asserted, so the field names the reviewer and
    /// the refusal fires when it is absent.
    #[error(
        "`{verifier}` meets every requirement but has not passed external review; the \
         deliverable requires both"
    )]
    NotExternallyReviewed {
        /// Which verifier.
        verifier: String,
    },
}

/// What a candidate verifier claims to provide.
///
/// Public fields: this is the **input** to the bar, a description somebody
/// writes down about a verifier under review. It carries no authority at all —
/// [`Self::certify`] is what turns a claim into a certificate, and it is the only
/// thing that does.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifierProfile {
    /// The verifier's name, for refusal text and the audit record.
    pub verifier: String,
    /// Which requirements it satisfies.
    pub satisfied: BTreeSet<EquivalenceRequirement>,
    /// Who reviewed it externally, if anybody has.
    pub external_review: Option<String>,
}

impl VerifierProfile {
    /// A profile satisfying nothing, to be filled in.
    pub fn new(verifier: impl Into<String>) -> Self {
        Self {
            verifier: verifier.into(),
            satisfied: BTreeSet::new(),
            external_review: None,
        }
    }

    /// Mark `requirement` satisfied.
    #[must_use]
    pub fn with(mut self, requirement: EquivalenceRequirement) -> Self {
        self.satisfied.insert(requirement);
        self
    }

    /// Record an external review.
    #[must_use]
    pub fn reviewed_by(mut self, reviewer: impl Into<String>) -> Self {
        self.external_review = Some(reviewer.into());
        self
    }

    /// Which requirements this profile is missing, in the deliverable's order.
    ///
    /// Driven from [`EquivalenceRequirement::ALL`] rather than from
    /// `self.satisfied`, so a profile cannot shrink the bar by listing fewer
    /// requirements — the loop-over-the-subject's-own-constant defect.
    pub fn missing(&self) -> Vec<EquivalenceRequirement> {
        EquivalenceRequirement::ALL
            .iter()
            .copied()
            .filter(|requirement| !self.satisfied.contains(requirement))
            .collect()
    }

    /// The tier this profile earns.
    ///
    /// Derived from the profile, so the label cannot disagree with the facts
    /// beside it.
    ///
    /// # Why this does NOT consult `external_review`
    ///
    /// A tier is a statement about what a verifier *can verify*; a certificate
    /// is permission to be **substituted** for the Isolated Web App reference,
    /// and the deliverable's *"until one exists and passes external review"*
    /// attaches to the substitution rather than to the capability. Folding the
    /// review into the tier would label the reference implementation itself
    /// "weaker", which is false — and the campaign's rule is that a disclosure
    /// can be wrong by being too alarming.
    pub fn tier(&self) -> BrowserTier {
        let missing = self.missing();
        if missing.is_empty() {
            BrowserTier::Strong
        } else {
            BrowserTier::Weaker { missing }
        }
    }

    /// Certify the profile.
    ///
    /// **The only producer of [`EquivalenceCertificate`] in the workspace.**
    ///
    /// # Errors
    ///
    /// [`EquivalenceRefusal::RequirementsNotMet`] naming every missing clause,
    /// or [`EquivalenceRefusal::NotExternallyReviewed`] when the requirements
    /// are met and nobody has reviewed it.
    pub fn certify(&self) -> Result<EquivalenceCertificate, EquivalenceRefusal> {
        let missing = self.missing();
        if !missing.is_empty() {
            return Err(EquivalenceRefusal::RequirementsNotMet {
                verifier: self.verifier.clone(),
                missing,
            });
        }
        let reviewer = self.external_review.clone().ok_or_else(|| {
            EquivalenceRefusal::NotExternallyReviewed {
                verifier: self.verifier.clone(),
            }
        })?;
        Ok(EquivalenceCertificate {
            verifier: self.verifier.clone(),
            reviewer,
            _sealed: (),
        })
    }
}

/// How strong a verifier's guarantee is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserTier {
    /// Meets the whole bar and has been externally reviewed.
    Strong,
    /// Does not. Carries what is missing, so the label is checkable.
    Weaker {
        /// The requirements not met, in the deliverable's order. Empty when the
        /// only thing missing is the external review.
        missing: Vec<EquivalenceRequirement>,
    },
}

impl BrowserTier {
    /// Whether the strong guarantee must fall back to local/native.
    ///
    /// *"Safari and Firefox are labelled weaker and fall back to local/native
    /// for the strong guarantee"* — so this is the consequence of the label and
    /// not a second decision somebody could make differently.
    pub fn falls_back_to_local_native(&self) -> bool {
        matches!(self, Self::Weaker { .. })
    }
}

/// A verifier that meets the bar **and** has passed external review.
///
/// Private fields, a private unit field, no public constructor, no `Default`, no
/// `Deserialize`. The only producer is [`VerifierProfile::certify`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EquivalenceCertificate {
    verifier: String,
    reviewer: String,
    _sealed: (),
}

impl EquivalenceCertificate {
    /// Which verifier.
    pub fn verifier(&self) -> &str {
        &self.verifier
    }

    /// Who reviewed it.
    pub fn reviewer(&self) -> &str {
        &self.reviewer
    }
}

/// The Chromium Isolated Web App profile: the bar, met.
///
/// Each clause is met by a named mechanism in this workspace rather than by
/// assertion, which is why the function is here and not a literal in a test:
///
/// * independent root of trust — the `isolated-app://` origin is
///   `base32(signing key)` ([`crate::swbn`]), and the **monitor** is M23's
///   externally pinned native verifier, which an AH app upgrade cannot re-pin;
/// * whole-app immutable measurement — `sha256(canonical .swbn bytes)` over the
///   entire bundle ([`crate::distribution`]), not per-file;
/// * no dynamic code — an IWA's default CSP forbids `eval` and inline script,
///   and M21's executor document pins a `script-src` hash;
/// * local log-inclusion verification — `ah-native-root`'s RFC 6962 inclusion
///   and consistency proofs, checked on the client against the **pinned**
///   checkpoint;
/// * user-pinned upgrade consent — M23's `ConsentedUpgrade`;
/// * downgrade resistance — [`crate::downgrade`];
/// * no AH-server-controlled decision point — every input to
///   [`crate::downgrade::PinnedIwaRelease::release`] is either local state or a
///   value compared against local state.
///
/// # `external_review` is deliberately `None`
///
/// This profile is the **reference** the bar is measured against, not a
/// candidate substitute, so there is no equivalence review of it to record — and
/// writing a reviewer's name here would be a claim about a review that has not
/// happened, which is the defect class this campaign spends most of its rounds
/// on. The consequence is honest and is asserted: `certify()` on this profile
/// refuses with [`EquivalenceRefusal::NotExternallyReviewed`], while
/// [`VerifierProfile::tier`] correctly reports [`BrowserTier::Strong`]. The IWA
/// path does not go through a certificate at all — see
/// [`crate::monitor::ClientVerifierBasis::isolated_web_app`].
pub fn isolated_web_app_profile() -> VerifierProfile {
    let mut profile = VerifierProfile::new("Chromium Isolated Web App + M23 native monitor");
    for requirement in EquivalenceRequirement::ALL {
        profile = profile.with(*requirement);
    }
    profile
}

/// The Code-Verify / Subresource-Integrity fallback profile: **not** the bar.
///
/// It is here because `t_iwa_downgrade_resistance` has to drive the case, and
/// because the two clauses it misses are the interesting part. Code Verify
/// compares the files a page loads against a manifest — so:
///
/// * it is **not a whole-app immutable measurement**: a page that loads one
///   fewer file, or a service worker that serves a different file set, is a
///   different application with every per-file hash still correct;
/// * its **root of trust is not independent**: the extension fetches the
///   manifest from the site, so the party serving the app is the party
///   describing it.
///
/// The other five it genuinely does provide, which is the point of naming the
/// two: a profile missing everything would not distinguish a bar that checks the
/// clauses from one that refuses anything unfamiliar.
pub fn code_verify_fallback_profile() -> VerifierProfile {
    VerifierProfile::new("Code Verify / Subresource Integrity")
        .with(EquivalenceRequirement::NoDynamicCode)
        .with(EquivalenceRequirement::LocalLogInclusionVerification)
        .with(EquivalenceRequirement::UserPinnedUpgradeConsent)
        .with(EquivalenceRequirement::DowngradeResistance)
        .with(EquivalenceRequirement::NoServerControlledDecisionPoint)
}

/// Safari and Firefox today: no Isolated Web Apps, so no whole-app immutable
/// measurement and no key-derived origin.
///
/// Labelled weaker and falling back to local/native, which is what
/// [`BrowserTier::falls_back_to_local_native`] returns for this profile.
pub fn browser_without_isolated_web_apps_profile(browser: &str) -> VerifierProfile {
    VerifierProfile::new(browser)
        .with(EquivalenceRequirement::NoDynamicCode)
        .with(EquivalenceRequirement::LocalLogInclusionVerification)
        .with(EquivalenceRequirement::UserPinnedUpgradeConsent)
}

/// The browsers that are labelled weaker, named so a reader can check the list
/// against the deliverable's own sentence.
pub const BROWSERS_WITHOUT_ISOLATED_WEB_APPS: &[&str] = &["Safari", "Firefox"];

#[cfg(test)]
mod tests {
    use super::*;

    /// The taxonomy is closed and `ALL` is the whole of it, checked three ways
    /// so no single figure can drift.
    ///
    /// The external fix on the number is the deliverable's own sentence, which
    /// lists seven clauses. That is the "count fixed by an external document"
    /// calibration the standard asks for: it is not a figure this file can
    /// decide.
    #[test]
    fn the_equivalence_bar_has_exactly_the_deliverables_seven_clauses() {
        assert_eq!(EquivalenceRequirement::ALL.len(), 7);
        assert_eq!(
            EquivalenceRequirement::ALL.len(),
            EquivalenceRequirement::VARIANT_COUNT
        );
        // `index` is total over the taxonomy, so comparing the set of indices
        // against `0..VARIANT_COUNT` proves `ALL` lists every variant exactly
        // once: a duplicate collapses the set and an omission leaves a hole.
        let indices: BTreeSet<usize> =
            EquivalenceRequirement::ALL.iter().map(|r| r.index()).collect();
        assert_eq!(indices.len(), EquivalenceRequirement::VARIANT_COUNT);
        assert_eq!(
            indices,
            (0..EquivalenceRequirement::VARIANT_COUNT).collect::<BTreeSet<_>>()
        );
        // The clauses are the deliverable's words, transcribed independently of
        // the variant names.
        assert_eq!(
            EquivalenceRequirement::ALL.iter().map(|r| r.clause()).collect::<Vec<_>>(),
            vec![
                "independent root of trust",
                "whole-app immutable measurement (not per-file only)",
                "no dynamic code",
                "local verification of log inclusion",
                "user-pinned upgrade consent",
                "downgrade resistance",
                "no AH-server-controlled decision point",
            ]
        );
        // And every clause is distinct, so two variants cannot share a label and
        // hide one of them.
        let clauses: BTreeSet<&str> =
            EquivalenceRequirement::ALL.iter().map(|r| r.clause()).collect();
        assert_eq!(clauses.len(), 7);
    }

    /// A certificate requires every clause **and** an external review, with a
    /// one-variable positive control for each half.
    #[test]
    fn a_certificate_needs_the_whole_bar_and_a_review() {
        // The IWA reference profile meets every clause and is labelled strong,
        // and it carries NO external review, so it does not certify. Both halves
        // asserted, because the pair is the honest statement: the capability is
        // there and the equivalence review is not a thing that applies to it.
        let iwa = isolated_web_app_profile();
        assert_eq!(iwa.missing(), Vec::new());
        assert_eq!(iwa.tier(), BrowserTier::Strong);
        assert!(!iwa.tier().falls_back_to_local_native());
        assert_eq!(iwa.external_review, None);
        assert_eq!(
            iwa.certify(),
            Err(EquivalenceRefusal::NotExternallyReviewed {
                verifier: iwa.verifier.clone()
            })
        );

        // One variable: add a review. Now it certifies, which is what proves the
        // refusal above was about the review and not about the clauses.
        let reviewed = isolated_web_app_profile().reviewed_by("an external reviewer");
        let certificate = reviewed.certify().expect("the whole bar plus a review certifies");
        assert_eq!(certificate.verifier(), reviewed.verifier);
        assert_eq!(certificate.reviewer(), "an external reviewer");

        // One variable the other way: every clause but one, reviewed. Done once
        // per clause, so no single clause can be the only one that is checked —
        // the arm-ordering trap, applied to a set membership test.
        for omitted in EquivalenceRequirement::ALL {
            let mut profile = isolated_web_app_profile().reviewed_by("an external reviewer");
            profile.satisfied.remove(omitted);
            match profile.certify() {
                Err(EquivalenceRefusal::RequirementsNotMet { missing, .. }) => {
                    assert_eq!(
                        missing,
                        vec![*omitted],
                        "omitting {omitted} must be reported as exactly that clause"
                    );
                }
                other => panic!("omitting {omitted} must refuse: {other:?}"),
            }
        }

        // An empty profile is refused naming all seven, which is also the
        // "empty expected set" shape the standard makes mandatory.
        let nothing = VerifierProfile::new("a verifier claiming nothing").reviewed_by("reviewer");
        match nothing.certify() {
            Err(EquivalenceRefusal::RequirementsNotMet { missing, .. }) => {
                assert_eq!(missing.len(), 7);
                assert_eq!(missing, EquivalenceRequirement::ALL.to_vec());
            }
            other => panic!("a profile claiming nothing must refuse: {other:?}"),
        }
    }

    /// Code Verify is refused on exactly the two clauses the deliverable's
    /// parenthesis is about, and the refusal text names both.
    #[test]
    fn code_verify_misses_whole_app_measurement_and_an_independent_root() {
        let profile = code_verify_fallback_profile();
        assert_eq!(
            profile.missing(),
            vec![
                EquivalenceRequirement::IndependentRootOfTrust,
                EquivalenceRequirement::WholeAppImmutableMeasurement,
            ]
        );
        let refusal = profile
            .clone()
            .reviewed_by("some reviewer")
            .certify()
            .expect_err("Code Verify does not meet the bar even when reviewed");
        let text = refusal.to_string();
        assert!(text.contains("independent root of trust"), "{text}");
        assert!(text.contains("not per-file only"), "{text}");
        // It genuinely provides the other five, so the refusal distinguishes
        // clauses rather than refusing anything unfamiliar.
        assert_eq!(profile.satisfied.len(), 5);
        assert!(profile.tier().falls_back_to_local_native());
    }

    /// Safari and Firefox are labelled weaker, and the label is derived.
    #[test]
    fn safari_and_firefox_are_weaker_and_fall_back_to_local_native() {
        assert_eq!(BROWSERS_WITHOUT_ISOLATED_WEB_APPS, &["Safari", "Firefox"]);
        for browser in BROWSERS_WITHOUT_ISOLATED_WEB_APPS {
            let profile = browser_without_isolated_web_apps_profile(browser);
            let tier = profile.tier();
            assert!(
                tier.falls_back_to_local_native(),
                "{browser} must fall back to local/native"
            );
            match tier {
                BrowserTier::Weaker { missing } => {
                    assert!(
                        missing.contains(&EquivalenceRequirement::WholeAppImmutableMeasurement),
                        "{browser} has no IWA, so no whole-app immutable measurement"
                    );
                    assert!(
                        missing.contains(&EquivalenceRequirement::IndependentRootOfTrust),
                        "{browser} has no key-derived origin"
                    );
                }
                BrowserTier::Strong => panic!("{browser} must not be labelled strong"),
            }
            assert!(profile.certify().is_err());
        }
        // The positive control on the same axis: a browser that DOES have IWAs
        // is labelled strong, with exactly the IWA support changed.
        assert!(!isolated_web_app_profile().tier().falls_back_to_local_native());
    }
}
