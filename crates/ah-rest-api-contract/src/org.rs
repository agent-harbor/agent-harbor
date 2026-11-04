// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **request-category vocabulary** shared between org policy and the
//! consent machinery ([`specs/Organizational-Context.md`] §"Request
//! categories").
//!
//! Categories are the single vocabulary that the org-context resolver
//! ([`ah-org-context`]), the share/authority framework in this crate
//! ([`crate::sharing`], [`crate::suggestions`]), and the (future) message-policy
//! evaluator all name. Keeping the enum here — a leaf contract crate depending
//! only on `ah-config-types` + `ah-domain-types` — lets those consumers share
//! one vocabulary without a dependency cycle.
//!
//! The dotted string forms (`task.create`, `task.steer`, …) are the
//! authoritative wire spelling from the spec's category table and MUST match it
//! field-for-field. The `"*"` wildcard from the spec is **not** an enum variant:
//! it is a resolver concept (a role that grants every category), handled where
//! grants are resolved rather than in this closed vocabulary.

use serde::{Deserialize, Serialize};

/// A request category — the vocabulary shared between `.ah/org/` role grants and
/// the consent/approval machinery.
///
/// The string form of each variant is the dotted name from
/// `Organizational-Context.md` §"Request categories"; use [`RequestCategory::as_str`]
/// / [`RequestCategory::parse`] to cross the wire boundary. The `"*"` wildcard is
/// deliberately absent — it is resolved as "holds every category", not a value in
/// this closed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RequestCategory {
    /// `task.create` — start new agent work in the workspace.
    TaskCreate,
    /// `task.steer` — send follow-up instructions to running sessions.
    TaskSteer,
    /// `feedback.answer` — answer an agent's open feedback request on the
    /// developer's behalf.
    FeedbackAnswer,
    /// `product.decision` — decide open product questions (changes
    /// `[status:proposed]` items).
    ProductDecision,
    /// `requirements.change` — modify authoritative requirements /
    /// `:origin: developer` content.
    RequirementsChange,
    /// `publication.approve` — approve outward-facing actions (posts, releases,
    /// emails, PRs to public repos).
    PublicationApprove,
    /// `spend.approve` — approve agent-initiated spending, within the person's
    /// envelope.
    SpendApprove,
    /// `legal.approve` — approve legal sign-off actions: contracts, MSAs/DPAs
    /// and compliance filings. Never auto-answerable by the Manager (it has no
    /// consent-boundary flag) and, unlike `spend.approve`, carries no spend
    /// envelope gate.
    LegalApprove,
    /// `org.change` — modify `.ah/org/` itself.
    OrgChange,
}

impl RequestCategory {
    /// Every request category, in spec-table order.
    pub const ALL: [RequestCategory; 9] = [
        RequestCategory::TaskCreate,
        RequestCategory::TaskSteer,
        RequestCategory::FeedbackAnswer,
        RequestCategory::ProductDecision,
        RequestCategory::RequirementsChange,
        RequestCategory::PublicationApprove,
        RequestCategory::SpendApprove,
        RequestCategory::LegalApprove,
        RequestCategory::OrgChange,
    ];

    /// The authoritative dotted wire spelling from the spec's category table.
    pub fn as_str(self) -> &'static str {
        match self {
            RequestCategory::TaskCreate => "task.create",
            RequestCategory::TaskSteer => "task.steer",
            RequestCategory::FeedbackAnswer => "feedback.answer",
            RequestCategory::ProductDecision => "product.decision",
            RequestCategory::RequirementsChange => "requirements.change",
            RequestCategory::PublicationApprove => "publication.approve",
            RequestCategory::SpendApprove => "spend.approve",
            RequestCategory::LegalApprove => "legal.approve",
            RequestCategory::OrgChange => "org.change",
        }
    }

    /// Parse a dotted category name. Returns `None` for the `"*"` wildcard (a
    /// resolver concept, not a category) and for any unknown token.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "task.create" => Some(RequestCategory::TaskCreate),
            "task.steer" => Some(RequestCategory::TaskSteer),
            "feedback.answer" => Some(RequestCategory::FeedbackAnswer),
            "product.decision" => Some(RequestCategory::ProductDecision),
            "requirements.change" => Some(RequestCategory::RequirementsChange),
            "publication.approve" => Some(RequestCategory::PublicationApprove),
            "spend.approve" => Some(RequestCategory::SpendApprove),
            "legal.approve" => Some(RequestCategory::LegalApprove),
            "org.change" => Some(RequestCategory::OrgChange),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_string_round_trips() {
        // The dotted names are the authoritative wire spelling; a round-trip of
        // all nine guards against a rename drifting from the spec table.
        let expected = [
            (RequestCategory::TaskCreate, "task.create"),
            (RequestCategory::TaskSteer, "task.steer"),
            (RequestCategory::FeedbackAnswer, "feedback.answer"),
            (RequestCategory::ProductDecision, "product.decision"),
            (RequestCategory::RequirementsChange, "requirements.change"),
            (RequestCategory::PublicationApprove, "publication.approve"),
            (RequestCategory::SpendApprove, "spend.approve"),
            (RequestCategory::LegalApprove, "legal.approve"),
            (RequestCategory::OrgChange, "org.change"),
        ];
        assert_eq!(RequestCategory::ALL.len(), expected.len());
        for (cat, s) in expected {
            assert_eq!(cat.as_str(), s);
            assert_eq!(RequestCategory::parse(s), Some(cat));
        }
    }

    #[test]
    fn wildcard_and_unknown_do_not_parse() {
        assert_eq!(RequestCategory::parse("*"), None);
        assert_eq!(RequestCategory::parse("task.destroy"), None);
        assert_eq!(RequestCategory::parse(""), None);
    }

    #[test]
    fn legal_approve_is_a_category_and_serializes_kebab_case() {
        assert_eq!(
            RequestCategory::parse("legal.approve"),
            Some(RequestCategory::LegalApprove)
        );
        assert_eq!(RequestCategory::LegalApprove.as_str(), "legal.approve");
        assert!(RequestCategory::ALL.contains(&RequestCategory::LegalApprove));
        let json = serde_json::to_string(&RequestCategory::LegalApprove).unwrap();
        assert_eq!(json, "\"legal-approve\"");
        let back: RequestCategory = serde_json::from_str(&json).unwrap();
        assert_eq!(back, RequestCategory::LegalApprove);
    }

    #[test]
    fn retired_draft_categories_are_not_in_the_vocabulary() {
        // Early Workspace-Templates drafts spelled these; the human-approved
        // resolution rewrote them onto `requirements.change` /
        // `publication.approve` rather than widening the vocabulary.
        for s in [
            "requirements.approve",
            "release.approve",
            "legal.change",
            "legal",
        ] {
            assert_eq!(RequestCategory::parse(s), None, "{s} must stay unknown");
        }
    }

    #[test]
    fn all_lists_each_category_once_and_matches_parse() {
        let mut seen = std::collections::BTreeSet::new();
        for cat in RequestCategory::ALL {
            assert!(seen.insert(cat), "duplicate {cat:?} in ALL");
            assert_eq!(RequestCategory::parse(cat.as_str()), Some(cat));
        }
        assert_eq!(seen.len(), 9);
    }
}
