// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The egress class of a tool's **results**, and the two approvable data flows.
//!
//! TPWI M16, from `platform/specs/Third-Party-Web-Integration.md` lines
//! 2161-2162 (the four classes) and 2226-2230 (the named flows).
//!
//! # Why this is a second transcription, and what that obliges
//!
//! `platform/crates/ah-platform-api/src/third_party/authorization/request.rs`
//! already has an `EgressClass`. This crate cannot use it: the dependency edge
//! runs the other way (`ah-platform-api` depends on parent-repo crates through
//! `../../../crates/…`, never the reverse), and M16's `:repo:` is the parent.
//!
//! Two independent transcriptions of one taxonomy is how the two ends up
//! disagreeing, so the obligation the campaign standard puts on a second
//! transcription applies in full: the identifier *set* is diffed mechanically
//! against a literal list in this crate's tests rather than eyeballed, and the
//! settling authority is the **spec**, not the sibling. Collapsing the two into
//! one type — this one, imported by `ah-platform-api` — is recorded as an M16
//! residual with its own verification test, because doing it here would mean
//! editing the platform submodule, which M16's brief scopes out.

use std::fmt;

/// The egress class of a tool's **results**.
///
/// It governs results only. It never downgrades the exfiltration risk of the
/// tool's *arguments*, its *resource URIs* or its *prompt args* — see
/// [`crate::surface`], whose shielding constructor takes no `EgressClass` at
/// all, so the downgrade has no way to be expressed.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum EgressClass {
    /// Results may reach the inference provider only.
    ProviderOnly,
    /// Results may be written back to the site.
    SiteWriteback,
    /// Results may cross to another connector.
    CrossConnector,
    /// Results may not leave the AH boundary at all.
    None,
}

impl EgressClass {
    /// Every class, in canonical order.
    pub const ALL: &'static [Self] = &[
        Self::ProviderOnly,
        Self::SiteWriteback,
        Self::CrossConnector,
        Self::None,
    ];

    /// The stable identifier, in the spec's own spelling.
    ///
    /// Exhaustive `match`, no wildcard arm: a fifth class fails to compile here
    /// rather than borrowing an existing spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ProviderOnly => "provider-only",
            Self::SiteWriteback => "site-writeback",
            Self::CrossConnector => "cross-connector",
            Self::None => "none",
        }
    }

    /// This class's index in [`Self::ALL`], derived from the enum rather than
    /// from the list, so a test can compare the two.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::ProviderOnly => 0,
            Self::SiteWriteback => 1,
            Self::CrossConnector => 2,
            Self::None => 3,
        }
    }

    /// The class an identifier names.
    ///
    /// Derived from [`Self::ALL`] rather than a second `match`: two lists of the
    /// same enum is how a variant ends up parseable in one direction only.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|class| class.id() == id)
    }

    /// True for the two classes whose *results* are protected data — the ones
    /// whose invocation raises the task/workspace high-water mark.
    ///
    /// Exhaustive, and stated as a positive list rather than `!= SiteWriteback`:
    /// a new class must decide whether it taints instead of inheriting an answer
    /// from a negation.
    pub const fn raises_high_water_mark(self) -> bool {
        match self {
            Self::ProviderOnly | Self::CrossConnector => true,
            Self::SiteWriteback | Self::None => false,
        }
    }

    /// The named data flow a user must approve for this class's results to be
    /// allowed to reach a `site-writeback` sink, or `None` when no approval can
    /// license it.
    pub const fn approvable_flow_to_site(self) -> Option<ApprovedFlow> {
        match self {
            Self::ProviderOnly => Some(ApprovedFlow::ProviderToSite),
            Self::CrossConnector => Some(ApprovedFlow::CrossConnector),
            // `site-writeback` results reaching the site is the class's own
            // purpose, and `none` results may not leave at all — neither is a
            // *flow* the user can approve.
            Self::SiteWriteback | Self::None => None,
        }
    }
}

impl fmt::Display for EgressClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A data flow the user has explicitly approved by name.
///
/// Spec lines 2226-2230: a grant that mixes a `provider-only` (or
/// `cross-connector`) read tool with a `site-writeback` write tool is refused
/// **unless** the user approves the matching named flow.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ApprovedFlow {
    /// `flow:provider_to_site` — data the agent read under `provider-only` may
    /// reach the site.
    ProviderToSite,
    /// `flow:cross_connector` — data the agent read from one connector may
    /// reach another, or the site.
    CrossConnector,
}

impl ApprovedFlow {
    /// Every flow, in canonical order.
    pub const ALL: &'static [Self] = &[Self::ProviderToSite, Self::CrossConnector];

    /// The stable identifier, in the spec's own spelling.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ProviderToSite => "flow:provider_to_site",
            Self::CrossConnector => "flow:cross_connector",
        }
    }

    /// The flow an identifier names.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|flow| flow.id() == id)
    }

    /// The consent sentence the screen must state when this flow is offered.
    ///
    /// Spec line 2229-2230: "The consent screen states that approving the mix
    /// means data read by the agent **can reach the site**."
    pub const fn consent_copy(self) -> &'static str {
        match self {
            Self::ProviderToSite => {
                "approving this means data the agent reads from your provider can reach this site"
            }
            Self::CrossConnector => {
                "approving this means data the agent reads from one connector can reach another connector or this site"
            }
        }
    }
}

impl fmt::Display for ApprovedFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The identifier set, transcribed independently from the spec rather than
    /// derived from `ALL`, diffed as a SET and not eyeballed.
    ///
    /// The spec's own sentence (line 2161-2162) names four classes:
    /// "an **egress class** for its results (`provider-only`,
    /// `site-writeback`, `cross-connector`, `none`)". Four is therefore a count
    /// fixed by an external document, which is what makes this a calibration of
    /// the enum rather than a mirror of it.
    #[test]
    fn t_egress_class_ids_match_the_spec_set() {
        use std::collections::BTreeSet;
        let from_spec: BTreeSet<&str> =
            ["provider-only", "site-writeback", "cross-connector", "none"]
                .into_iter()
                .collect();
        let from_enum: BTreeSet<&str> = EgressClass::ALL.iter().map(|c| c.id()).collect();
        assert_eq!(
            from_enum, from_spec,
            "the enum and the spec's class set disagree"
        );
        assert_eq!(
            EgressClass::ALL.len(),
            4,
            "the spec names exactly four classes"
        );

        // `ALL` and the enum must agree in both directions and in order.
        for (index, class) in EgressClass::ALL.iter().copied().enumerate() {
            assert_eq!(
                class.ordinal(),
                index,
                "{class} sits at the wrong index of ALL"
            );
            assert_eq!(EgressClass::from_id(class.id()), Some(class));
        }
    }

    /// The four identity-comparison shapes over a class identifier. An
    /// unrelated negative (`"nope"`) cannot distinguish `==` from
    /// `starts_with`, so it is not sufficient on its own.
    #[test]
    fn t_egress_class_id_comparison_is_exact() {
        // Positive control.
        assert_eq!(
            EgressClass::from_id("provider-only"),
            Some(EgressClass::ProviderOnly)
        );
        assert_eq!(EgressClass::from_id("none"), Some(EgressClass::None));
        // 1. extension, with and without a separator boundary.
        for extended in [
            "provider-only-x",
            "provider-onlyx",
            "none-x",
            "nonex",
            "site-writeback-2",
        ] {
            assert_eq!(
                EgressClass::from_id(extended),
                None,
                "{extended} must not parse"
            );
        }
        // 2. prefix.
        for prefix in ["provider", "provider-onl", "non", "site-write"] {
            assert_eq!(
                EgressClass::from_id(prefix),
                None,
                "{prefix} must not parse"
            );
        }
        // 3. empty.
        assert_eq!(EgressClass::from_id(""), None);
        // 4. case variant — no normalization step exists, so it must be refused.
        for cased in ["Provider-Only", "NONE", "Site-Writeback"] {
            assert_eq!(EgressClass::from_id(cased), None, "{cased} must not parse");
        }
        assert_eq!(EgressClass::from_id("nope"), None);
    }

    /// Which classes raise the high-water mark, asserted per class rather than
    /// as a count, so dropping one arm is visible.
    #[test]
    fn t_which_classes_raise_the_high_water_mark() {
        assert!(EgressClass::ProviderOnly.raises_high_water_mark());
        assert!(EgressClass::CrossConnector.raises_high_water_mark());
        assert!(!EgressClass::SiteWriteback.raises_high_water_mark());
        assert!(!EgressClass::None.raises_high_water_mark());
        // A class that raises the mark must also name the flow that can license
        // reaching the site, and a class that does not must name none. The two
        // functions are separate `match`es, so this pins them to each other.
        for class in EgressClass::ALL.iter().copied() {
            assert_eq!(
                class.raises_high_water_mark(),
                class.approvable_flow_to_site().is_some(),
                "{class} disagrees between raises_high_water_mark and approvable_flow_to_site"
            );
        }
    }

    /// Flow identifiers use the spec's `flow:` prefix and underscore spelling,
    /// which differs from the classes' kebab-case. Transcribed independently.
    #[test]
    fn t_approved_flow_ids_match_the_spec_set() {
        use std::collections::BTreeSet;
        let from_spec: BTreeSet<&str> =
            ["flow:provider_to_site", "flow:cross_connector"].into_iter().collect();
        let from_enum: BTreeSet<&str> = ApprovedFlow::ALL.iter().map(|f| f.id()).collect();
        assert_eq!(from_enum, from_spec);
        for flow in ApprovedFlow::ALL.iter().copied() {
            assert_eq!(ApprovedFlow::from_id(flow.id()), Some(flow));
            // The consent copy must actually state that data reaches the site —
            // a flow whose copy omits that is the consent-truthfulness defect.
            assert!(
                flow.consent_copy().contains("can reach"),
                "{flow} consent copy does not say the data can reach the site"
            );
        }
        for extended in ["flow:provider_to_site_x", "flow:cross_connector2"] {
            assert_eq!(ApprovedFlow::from_id(extended), None);
        }
        for prefix in ["flow:", "flow:provider", ""] {
            assert_eq!(ApprovedFlow::from_id(prefix), None);
        }
        assert_eq!(ApprovedFlow::from_id("FLOW:PROVIDER_TO_SITE"), None);
    }
}
