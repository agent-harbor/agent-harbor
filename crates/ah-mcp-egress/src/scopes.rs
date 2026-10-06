// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two scope vocabularies, and the honest statement of what AH cannot
//! enforce in Mode B.
//!
//! TPWI M16 deliverable 7, from
//! `platform/specs/Third-Party-Web-Integration.md` lines 2283-2312.
//!
//! # The problem
//!
//! Consent must not present a raw browser-hosted (Mode B) capability like
//! `read:documents` as if AH enforces *which* page data is read. In Mode B the
//! page owns the JavaScript tool implementation and the in-page data path, so AH
//! cannot prove that a tool named `getDocument` returned only the intended
//! document and nothing else. A consent screen that implies otherwise is a false
//! statement to the user, not a missing feature.
//!
//! # How "raw Mode B cannot present an AH-enforced data scope" is made structural
//!
//! An [`AhEnforcedDataScope`] cannot be constructed without a
//! [`HardScopingMechanism`] value, and [`Integration::hard_scoping`] answers
//! `None` for [`Integration::ModeBRaw`]. So a raw Mode B integration has nothing
//! to construct one with — the same witness shape the un-shield capability uses
//! in [`crate::broker`]. The scope is not *refused* for raw Mode B; it is
//! unrepresentable.
//!
//! # The honest statement is a deliverable, not a disclaimer
//!
//! [`UNENFORCEABLE_IN_MODE_B`] enumerates, in the spec's own words, what AH does
//! not enforce. [`SiteDeclaredScope::consent_label`] renders the spec's exact
//! sentence, and [`consent_disclosure`] refuses to produce a consent block for a
//! raw Mode B integration that does not carry it — so omitting the disclosure is
//! a compile-and-test failure rather than a copy oversight.

use std::fmt;

/// A scope AH actually enforces.
///
/// The list is exactly the spec's (lines 2287-2288 and 2306-2307): epoch, relay
/// attachment, executor class, egress, result size, session lifetime, spend
/// limits. Note what is **absent**: any *data* scope. A data scope reaches this
/// vocabulary only through [`AhEnforcedDataScope`], which needs a hard-scoping
/// mechanism.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum AhEnforcedScope {
    /// The grant epoch.
    GrantEpoch,
    /// Relay attachment.
    RelayAttachment,
    /// Executor class.
    ExecutorClass,
    /// Egress policy, including cross-connector forwarding.
    Egress,
    /// Result-size limits.
    ResultSize,
    /// Session lifetime.
    SessionLifetime,
    /// Spend limits.
    SpendLimit,
}

impl AhEnforcedScope {
    /// Every AH-enforced scope, in the spec's order.
    pub const ALL: &'static [Self] = &[
        Self::GrantEpoch,
        Self::RelayAttachment,
        Self::ExecutorClass,
        Self::Egress,
        Self::ResultSize,
        Self::SessionLifetime,
        Self::SpendLimit,
    ];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::GrantEpoch => "grant_epoch",
            Self::RelayAttachment => "relay_attachment",
            Self::ExecutorClass => "executor_class",
            Self::Egress => "egress",
            Self::ResultSize => "result_size",
            Self::SessionLifetime => "session_lifetime",
            Self::SpendLimit => "spend_limit",
        }
    }

    /// This scope's index in [`Self::ALL`], derived from the enum.
    pub const fn ordinal(self) -> usize {
        match self {
            Self::GrantEpoch => 0,
            Self::RelayAttachment => 1,
            Self::ExecutorClass => 2,
            Self::Egress => 3,
            Self::ResultSize => 4,
            Self::SessionLifetime => 5,
            Self::SpendLimit => 6,
        }
    }

    /// The scope an identifier names.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|s| s.id() == id)
    }
}

impl fmt::Display for AhEnforcedScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// A mechanism that makes a *data* scope hard-scoped, so AH can enforce it.
///
/// Spec lines 2309-2312. Four, exhaustively. There is no fifth, and in
/// particular there is no "the site promised".
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum HardScopingMechanism {
    /// A server-side connector with auditable authorization.
    ServerSideConnector,
    /// An origin-isolated restricted data API.
    OriginIsolatedRestrictedDataApi,
    /// Signed tool manifests from reviewed client code.
    SignedReviewedToolManifest,
    /// User-selected resource handles the site cannot silently broaden.
    UserSelectedResourceHandles,
}

impl HardScopingMechanism {
    /// Every mechanism, in the spec's order.
    pub const ALL: &'static [Self] = &[
        Self::ServerSideConnector,
        Self::OriginIsolatedRestrictedDataApi,
        Self::SignedReviewedToolManifest,
        Self::UserSelectedResourceHandles,
    ];

    /// The stable identifier.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ServerSideConnector => "server_side_connector",
            Self::OriginIsolatedRestrictedDataApi => "origin_isolated_restricted_data_api",
            Self::SignedReviewedToolManifest => "signed_reviewed_tool_manifest",
            Self::UserSelectedResourceHandles => "user_selected_resource_handles",
        }
    }
}

impl fmt::Display for HardScopingMechanism {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

/// How a grant reaches the third party's data.
///
/// Exhaustive: a new integration shape must declare whether it hard-scopes,
/// because [`Self::hard_scoping`] has no wildcard arm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Integration {
    /// Raw Mode B: in-page JavaScript tools, no hard scoping.
    ModeBRaw,
    /// Mode B with one of the hard-scoping mechanisms applied.
    ModeBHardScoped(HardScopingMechanism),
    /// Mode A: a server-side connector, which is itself a hard-scoping mechanism.
    ModeAConnector,
}

impl Integration {
    /// The hard-scoping mechanism in force, when there is one.
    ///
    /// Exhaustive `match`, no wildcard. The `ModeBRaw` arm's `None` is what makes
    /// an AH-enforced data scope unrepresentable for raw Mode B.
    pub const fn hard_scoping(self) -> Option<HardScopingMechanism> {
        match self {
            Self::ModeBRaw => None,
            Self::ModeBHardScoped(m) => Some(m),
            Self::ModeAConnector => Some(HardScopingMechanism::ServerSideConnector),
        }
    }

    /// An audit label.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ModeBRaw => "mode_b_raw",
            Self::ModeBHardScoped(_) => "mode_b_hard_scoped",
            Self::ModeAConnector => "mode_a_connector",
        }
    }
}

/// A **data** scope AH is entitled to describe as enforced.
///
/// Private fields, no `Default`, and exactly one constructor, which requires a
/// [`HardScopingMechanism`] **by value**. Raw Mode B has no mechanism to pass, so
/// it cannot build one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AhEnforcedDataScope {
    name: String,
    mechanism: HardScopingMechanism,
}

impl AhEnforcedDataScope {
    /// Label `name` as AH-enforced, on the strength of `mechanism`.
    pub fn new(name: impl Into<String>, mechanism: HardScopingMechanism) -> Self {
        Self {
            name: name.into(),
            mechanism,
        }
    }

    /// Label `name` as AH-enforced if `integration` hard-scopes; otherwise
    /// `None`.
    ///
    /// The route a consent renderer takes, so the decision is made once and in
    /// terms of the integration rather than re-derived per call site.
    pub fn for_integration(name: impl Into<String>, integration: Integration) -> Option<Self> {
        integration.hard_scoping().map(|m| Self::new(name, m))
    }

    /// The scope name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The mechanism that justifies calling it enforced.
    pub const fn mechanism(&self) -> HardScopingMechanism {
        self.mechanism
    }

    /// The consent line for this scope. Names the mechanism, so the claim carries
    /// its own justification.
    pub fn consent_label(&self) -> String {
        format!(
            "AH-enforced access: {} (hard-scoped by {})",
            self.name, self.mechanism
        )
    }
}

/// A scope the **site** declared, which AH does not enforce the data side of.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SiteDeclaredScope {
    raw: String,
}

impl SiteDeclaredScope {
    /// The spec's exact consent wording for a raw Mode B scope
    /// (`platform/specs/Third-Party-Web-Integration.md` lines 2297-2299).
    pub const CONSENT_SENTENCE: &'static str =
        "site-declared access: AH enforces egress and limits, not which page data is read";

    /// Wrap a raw site-declared scope string.
    pub fn new(raw: impl Into<String>) -> Self {
        Self { raw: raw.into() }
    }

    /// The raw scope string the site asked for.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// The consent line, which is the spec's sentence with the scope named.
    pub fn consent_label(&self) -> String {
        format!("{} — {}", self.raw, Self::CONSENT_SENTENCE)
    }
}

/// One thing AH does not enforce in Mode B.
///
/// The honest statement is the deliverable. Each entry names the claim and the
/// reason, so a reader of the consent surface can tell what the limit *is* rather
/// than only that a limit exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnenforceableClaim {
    /// A stable identifier for the claim.
    pub id: &'static str,
    /// What AH cannot prove.
    pub claim: &'static str,
    /// Why not.
    pub because: &'static str,
}

/// Everything AH does **not** enforce in Mode B, in the spec's own terms
/// (lines 2300-2308).
///
/// Deliberately a short, specific list rather than a general disclaimer: "AH
/// cannot prove a tool named `getDocument` returned only the intended document
/// and no extra private data" is checkable, and "some things may not be
/// enforced" is not.
pub const UNENFORCEABLE_IN_MODE_B: &[UnenforceableClaim] = &[
    UnenforceableClaim {
        id: "which_page_data_a_tool_reads",
        claim: "AH cannot prove that a tool named getDocument returned only the intended document \
                and no extra private data",
        because: "the page owns the JavaScript tool implementation and the in-page data path",
    },
    UnenforceableClaim {
        id: "tool_result_truthfulness",
        claim: "AH cannot prove a tool result describes what the tool's name and description say \
                it does",
        because: "tool descriptions and results are attacker-controlled data, not code AH ran",
    },
    UnenforceableClaim {
        id: "in_page_data_minimization",
        claim: "AH cannot bound how much in-page data a single tool call gathers before returning",
        because: "the gathering happens inside the page, on the far side of the relay boundary",
    },
];

/// The consent block for one integration's scopes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsentDisclosure {
    /// Which integration this describes.
    pub integration_id: &'static str,
    /// The AH-enforced scopes, as consent lines.
    pub ah_enforced: Vec<String>,
    /// The AH-enforced **data** scopes, as consent lines. Empty for raw Mode B by
    /// construction.
    pub ah_enforced_data: Vec<String>,
    /// The site-declared scopes, as consent lines carrying the spec's sentence.
    pub site_declared: Vec<String>,
    /// What AH does not enforce, for this integration.
    pub unenforceable: Vec<&'static str>,
}

/// Why a consent block could not be rendered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConsentDefect {
    /// A raw Mode B integration presented an AH-enforced data scope.
    ///
    /// Unreachable through [`AhEnforcedDataScope::for_integration`], which cannot
    /// build one for raw Mode B — so this fires only when a caller constructed
    /// one with [`AhEnforcedDataScope::new`] and a mechanism it does not have,
    /// and it fires **loudly** rather than rendering the overstated claim.
    RawModeBPresentedAnEnforcedDataScope {
        /// The offending scope name.
        scope: String,
        /// The mechanism it claimed.
        claimed: HardScopingMechanism,
    },
}

impl fmt::Display for ConsentDefect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RawModeBPresentedAnEnforcedDataScope { scope, claimed } => write!(
                f,
                "raw Mode B cannot present {scope:?} as AH-enforced: it claimed {claimed}, and a \
                 raw in-page integration has no hard-scoping mechanism"
            ),
        }
    }
}

impl std::error::Error for ConsentDefect {}

/// Render the consent block for an integration, or refuse.
///
/// Two properties the return type carries:
///
/// - a raw Mode B block **always** lists the Mode B unenforceable claims, so the
///   disclosure cannot be omitted by forgetting it;
/// - a raw Mode B block that was handed an AH-enforced data scope is a
///   [`ConsentDefect`] rather than a block with an overstated claim in it.
pub fn consent_disclosure(
    integration: Integration,
    ah_enforced: &[AhEnforcedScope],
    ah_enforced_data: &[AhEnforcedDataScope],
    site_declared: &[SiteDeclaredScope],
) -> Result<ConsentDisclosure, ConsentDefect> {
    let is_raw_mode_b = integration.hard_scoping().is_none();
    if is_raw_mode_b {
        if let Some(offending) = ah_enforced_data.first() {
            return Err(ConsentDefect::RawModeBPresentedAnEnforcedDataScope {
                scope: offending.name().to_string(),
                claimed: offending.mechanism(),
            });
        }
    }
    Ok(ConsentDisclosure {
        integration_id: integration.id(),
        ah_enforced: ah_enforced.iter().map(|s| s.id().to_string()).collect(),
        ah_enforced_data: ah_enforced_data.iter().map(AhEnforcedDataScope::consent_label).collect(),
        site_declared: site_declared.iter().map(SiteDeclaredScope::consent_label).collect(),
        unenforceable: if matches!(integration, Integration::ModeAConnector) {
            // Mode A's data path is a server-side connector with auditable
            // authorization, so the three Mode B limits do not apply to it.
            Vec::new()
        } else {
            UNENFORCEABLE_IN_MODE_B.iter().map(|c| c.id).collect()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The AH-enforced vocabulary is exactly the spec's seven, transcribed
    /// independently and diffed as a set.
    #[test]
    fn t_ah_enforced_scope_set_matches_the_spec() {
        use std::collections::BTreeSet;
        let from_spec: BTreeSet<&str> = [
            "grant_epoch",
            "relay_attachment",
            "executor_class",
            "egress",
            "result_size",
            "session_lifetime",
            "spend_limit",
        ]
        .into_iter()
        .collect();
        let from_enum: BTreeSet<&str> = AhEnforcedScope::ALL.iter().map(|s| s.id()).collect();
        assert_eq!(from_enum, from_spec);
        assert_eq!(AhEnforcedScope::ALL.len(), 7);
        for (index, scope) in AhEnforcedScope::ALL.iter().copied().enumerate() {
            assert_eq!(scope.ordinal(), index);
            assert_eq!(AhEnforcedScope::from_id(scope.id()), Some(scope));
        }
        // No *data* scope is in this vocabulary. A `read:` scope reaches consent
        // only as an `AhEnforcedDataScope` or a `SiteDeclaredScope`.
        for scope in AhEnforcedScope::ALL {
            assert!(
                !scope.id().starts_with("read"),
                "{scope} looks like a data scope"
            );
        }
        // Four hard-scoping mechanisms, transcribed independently.
        let mechanisms: BTreeSet<&str> = HardScopingMechanism::ALL.iter().map(|m| m.id()).collect();
        assert_eq!(
            mechanisms,
            [
                "server_side_connector",
                "origin_isolated_restricted_data_api",
                "signed_reviewed_tool_manifest",
                "user_selected_resource_handles"
            ]
            .into_iter()
            .collect::<BTreeSet<&str>>()
        );
    }

    /// Raw Mode B cannot build an AH-enforced data scope, and every other
    /// integration can. Both halves, because "raw Mode B gets None" alone is
    /// satisfied by a function that always returns None.
    #[test]
    fn t_raw_mode_b_cannot_present_an_ah_enforced_data_scope() {
        assert_eq!(
            AhEnforcedDataScope::for_integration("read:documents", Integration::ModeBRaw),
            None,
            "raw Mode B must not be able to claim an enforced data scope"
        );
        assert!(Integration::ModeBRaw.hard_scoping().is_none());

        // Positive controls: every other integration shape CAN, and names its
        // mechanism.
        for mechanism in HardScopingMechanism::ALL.iter().copied() {
            let scope = AhEnforcedDataScope::for_integration(
                "read:documents",
                Integration::ModeBHardScoped(mechanism),
            )
            .expect("a hard-scoped Mode B may claim an enforced data scope");
            assert_eq!(scope.mechanism(), mechanism);
            assert!(scope.consent_label().contains(mechanism.id()));
            assert!(scope.consent_label().contains("read:documents"));
        }
        let mode_a = AhEnforcedDataScope::for_integration("read:crm", Integration::ModeAConnector)
            .expect("Mode A is a server-side connector");
        assert_eq!(
            mode_a.mechanism(),
            HardScopingMechanism::ServerSideConnector
        );
    }

    /// The site-declared consent sentence is the spec's, verbatim, transcribed
    /// here independently of the constant it is compared against.
    #[test]
    fn t_site_declared_consent_sentence_is_the_spec_sentence() {
        assert_eq!(
            SiteDeclaredScope::CONSENT_SENTENCE,
            "site-declared access: AH enforces egress and limits, not which page data is read"
        );
        let scope = SiteDeclaredScope::new("read:documents");
        let label = scope.consent_label();
        assert!(label.starts_with("read:documents"));
        assert!(label.contains("AH enforces egress and limits, not which page data is read"));
        // It must NOT read as an AH-enforced claim.
        assert!(!label.contains("AH-enforced"), "{label}");
    }

    /// A raw Mode B consent block always carries the disclosure, and refuses an
    /// overstated data scope rather than rendering it.
    #[test]
    fn t_consent_disclosure_for_raw_mode_b() {
        let block = consent_disclosure(
            Integration::ModeBRaw,
            AhEnforcedScope::ALL,
            &[],
            &[SiteDeclaredScope::new("read:documents")],
        )
        .expect("a well-formed raw Mode B block");
        assert_eq!(block.integration_id, "mode_b_raw");
        assert!(block.ah_enforced_data.is_empty());
        assert_eq!(block.ah_enforced.len(), 7);
        assert_eq!(block.site_declared.len(), 1);
        // The disclosure is present, in full, not a subset.
        let expected: Vec<&str> = UNENFORCEABLE_IN_MODE_B.iter().map(|c| c.id).collect();
        assert_eq!(block.unenforceable, expected);
        assert_eq!(block.unenforceable.len(), 3);

        // And an overstated data scope is a defect, not a rendered claim. The
        // only way to reach this is `AhEnforcedDataScope::new` with a mechanism
        // the integration does not have, which is exactly what the check is for.
        let forged = AhEnforcedDataScope::new(
            "read:documents",
            HardScopingMechanism::SignedReviewedToolManifest,
        );
        let defect = consent_disclosure(Integration::ModeBRaw, &[], &[forged], &[])
            .expect_err("a forged enforced data scope must be refused");
        assert_eq!(
            defect,
            ConsentDefect::RawModeBPresentedAnEnforcedDataScope {
                scope: "read:documents".into(),
                claimed: HardScopingMechanism::SignedReviewedToolManifest,
            }
        );
        assert!(defect.to_string().contains("read:documents"));
    }

    /// A hard-scoped Mode B still carries the Mode B disclosure — hard-scoping
    /// one data scope does not make the page's tool implementation AH's.
    /// Mode A does not, because its data path is a server-side connector.
    #[test]
    fn t_the_disclosure_follows_the_integration_not_the_scope() {
        let hard_scoped = consent_disclosure(
            Integration::ModeBHardScoped(HardScopingMechanism::UserSelectedResourceHandles),
            &[],
            &[AhEnforcedDataScope::new(
                "read:selected",
                HardScopingMechanism::UserSelectedResourceHandles,
            )],
            &[],
        )
        .unwrap();
        assert_eq!(
            hard_scoped.unenforceable.len(),
            3,
            "Mode B keeps its disclosure"
        );
        assert_eq!(hard_scoped.ah_enforced_data.len(), 1);

        let mode_a = consent_disclosure(Integration::ModeAConnector, &[], &[], &[]).unwrap();
        assert!(
            mode_a.unenforceable.is_empty(),
            "Mode A's data path is auditable"
        );
        assert_eq!(mode_a.integration_id, "mode_a_connector");
    }

    /// The honest statement must be specific enough to be checkable: each claim
    /// names what cannot be proved and why, and the ids are unique.
    #[test]
    fn t_the_unenforceable_list_is_specific() {
        use std::collections::BTreeSet;
        assert_eq!(UNENFORCEABLE_IN_MODE_B.len(), 3);
        let ids: BTreeSet<&str> = UNENFORCEABLE_IN_MODE_B.iter().map(|c| c.id).collect();
        assert_eq!(ids.len(), 3, "two claims share an id");
        for claim in UNENFORCEABLE_IN_MODE_B {
            assert!(claim.claim.starts_with("AH cannot"), "{}", claim.id);
            assert!(!claim.because.is_empty(), "{}", claim.id);
            // Not a general disclaimer: a claim that could be pasted under any
            // heading is not the deliverable.
            assert!(
                claim.claim.len() > 40,
                "{} is too vague to be checkable: {:?}",
                claim.id,
                claim.claim
            );
        }
        // The spec's own example must be present verbatim — it is the sentence
        // the deliverable is graded on.
        assert!(
            UNENFORCEABLE_IN_MODE_B
                .iter()
                .any(|c| c.claim.contains("getDocument returned only the intended document"))
        );
    }
}
