// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The connector entries of the capability registry, and the tier attribute
//! of a connector operation.
//!
//! `specs/Department-SaaS-Connectors.md` § "Capabilities and Grant Bundles for
//! Connector Tool Calls" → "The connector entries of the registry" lists every
//! capability a connector tool or trigger operation may carry. APR-AREQ7 of
//! `specs/Interactive-Login-Requests.md` owns the registry itself (the step
//! capabilities, effects, keys and their resolution); this module holds only
//! the connector part of it, as a closed static table, so that
//! [`crate::schema::ConnectorPolicy`] can refuse a manifest naming a
//! capability that is not registered, or one whose class does not fit the
//! tier the manifest puts it in.
//!
//! The table is data reviewed with the spec: adding a capability is a spec
//! change, never a manifest change.

use serde::{Deserialize, Serialize};

/// The class of a capability, from least to most consequential (APR-AREQ7,
/// "The classes").
///
/// This enum is local to `ah-extensions` for the connector entries only. The
/// shared registry of APR-AREQ7 (built by AQ11 of Agent-Driven Acquisition
/// Gaps) will own the class type for every capability, step capabilities
/// included; this one is to be unified with it then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorCapabilityClass {
    /// Reads an outside system's data into Agent Harbor and changes nothing
    /// there.
    Read,
    /// Is computed inside Agent Harbor from its arguments and sends nothing
    /// out.
    Local,
    /// Creates something unpublished outside, which commits nothing.
    Draft,
    /// Changes something outside that only the organization sees.
    Record,
    /// Reaches someone outside the organization.
    Outward,
    /// Commits money.
    Spend,
    /// Binds the organization to a third party (a signature).
    Binding,
}

impl ConnectorCapabilityClass {
    /// The wire spelling (`read`, `local`, `draft`, …).
    pub fn token(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Local => "local",
            Self::Draft => "draft",
            Self::Record => "record",
            Self::Outward => "outward",
            Self::Spend => "spend",
            Self::Binding => "binding",
        }
    }

    /// Whether an operation of this class may run in the read tier
    /// (`read_only_tools`): only `read` and `local` (§ "The tier attribute",
    /// the invariant the presets rely on to nest).
    pub fn is_read_tier_class(self) -> bool {
        matches!(self, Self::Read | Self::Local)
    }
}

/// The tier of a connector operation: where the call runs
/// (§ "The tier attribute"). A forbidden or unclassified tool has no tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTier {
    /// A `read_only_tools` entry, or a webhook dispatch: under `unattended` it
    /// runs in the session's own connector server.
    ReadOnly,
    /// A `write_gated_tools` rule: always held as a proposal and run by the
    /// approved-call executor, never by the session's server.
    WriteGated,
}

impl ConnectorTier {
    /// The wire spelling (`read_only`, `write_gated`), the value of a
    /// `tier:<tier>` policy key.
    pub fn token(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WriteGated => "write_gated",
        }
    }
}

/// The default cancel window of a `read` or `local` capability, in seconds
/// (APR-AREQ9).
pub const READ_CANCEL_WINDOW_SECONDS: u32 = 0;

/// The default cancel window of every other capability, in seconds
/// (APR-AREQ9).
pub const CHANGE_CANCEL_WINDOW_SECONDS: u32 = 600;

/// One connector entry of the capability registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConnectorCapability {
    /// The registered name (`ledger.read`, `cms.publish.public`).
    pub name: &'static str,
    /// The class of the operations it covers.
    pub class: ConnectorCapabilityClass,
    /// Its built-in grant bundle: one of the three approval categories of
    /// [`crate::schema::CONNECTOR_APPROVAL_CATEGORIES`].
    pub bundle: &'static str,
    /// The capability this one refines, if any. A refinement can only make a
    /// step stricter (APR-AREQ7, "Precedence").
    pub refines: Option<&'static str>,
    /// Whether the amount limit fields (`maxPerStepMinor`, `periodCap`,
    /// `currency`) apply. True exactly when every rule naming the capability
    /// has an `amount_field` (the manifest rule enforces this).
    pub amount_limits: bool,
}

impl ConnectorCapability {
    /// The family: the first dot-separated segment of the name.
    pub fn family(&self) -> &'static str {
        self.name.split('.').next().unwrap_or(self.name)
    }

    /// The default cancel window in seconds: `0` for `read` and `local`,
    /// `600` otherwise (APR-AREQ9).
    pub fn default_cancel_window_seconds(&self) -> u32 {
        if self.class.is_read_tier_class() {
            READ_CANCEL_WINDOW_SECONDS
        } else {
            CHANGE_CANCEL_WINDOW_SECONDS
        }
    }
}

const SPEND: &str = "spend.approve";
const PUBLICATION: &str = "publication.approve";
const LEGAL: &str = "legal.approve";

const fn entry(
    name: &'static str,
    class: ConnectorCapabilityClass,
    bundle: &'static str,
    refines: Option<&'static str>,
    amount_limits: bool,
) -> ConnectorCapability {
    ConnectorCapability {
        name,
        class,
        bundle,
        refines,
        amount_limits,
    }
}

use ConnectorCapabilityClass as C;

/// The connector entries of the registry: the section's two tables, 13 read
/// and local capabilities followed by 18 write capabilities, in the order the
/// spec lists them.
pub const CONNECTOR_CAPABILITIES: &[ConnectorCapability] = &[
    // Read and local capabilities.
    entry("payments.read", C::Read, SPEND, None, false),
    entry("ledger.read", C::Read, SPEND, None, false),
    entry("treasury.read", C::Read, SPEND, None, false),
    entry("crm.read", C::Read, PUBLICATION, None, false),
    entry("email.read", C::Read, PUBLICATION, None, false),
    entry("analytics.read", C::Read, PUBLICATION, None, false),
    entry("cms.read", C::Read, PUBLICATION, None, false),
    entry("social.read", C::Read, PUBLICATION, None, false),
    entry("cms.preview", C::Local, PUBLICATION, None, false),
    entry("docs.read", C::Read, LEGAL, None, false),
    entry("knowledge.read", C::Read, PUBLICATION, None, false),
    entry("contracts.read", C::Read, LEGAL, None, false),
    entry("contracts.diff", C::Local, LEGAL, None, false),
    // Write capabilities.
    entry("payments.refund", C::Spend, SPEND, None, true),
    entry("billing.credit_note.issue", C::Spend, SPEND, None, true),
    entry("billing.draft.create", C::Draft, SPEND, None, true),
    entry("billing.invoice.create", C::Spend, SPEND, None, false),
    entry("ledger.journal_entry.post", C::Spend, SPEND, None, true),
    entry("ledger.categorize", C::Spend, SPEND, None, false),
    entry("disputes.evidence.submit", C::Outward, SPEND, None, false),
    entry("cms.draft.create", C::Draft, PUBLICATION, None, false),
    entry("cms.publish.public", C::Outward, PUBLICATION, None, false),
    entry("social.post.public", C::Outward, PUBLICATION, None, false),
    entry("email.draft.create", C::Draft, PUBLICATION, None, false),
    entry(
        "email.sequence.enroll",
        C::Outward,
        PUBLICATION,
        None,
        false,
    ),
    entry("crm.record.update", C::Record, PUBLICATION, None, false),
    entry("docs.suggest", C::Outward, PUBLICATION, None, false),
    entry(
        "docs.suggest.legal",
        C::Outward,
        LEGAL,
        Some("docs.suggest"),
        false,
    ),
    entry("contracts.draft", C::Draft, LEGAL, None, false),
    entry("contracts.send", C::Binding, LEGAL, None, false),
    entry("knowledge.write", C::Record, PUBLICATION, None, false),
];

/// The registered connector capability named `name`, compared whole.
pub fn connector_capability(name: &str) -> Option<&'static ConnectorCapability> {
    CONNECTOR_CAPABILITIES.iter().find(|entry| entry.name == name)
}

/// Whether `capability` refines `ancestor`, directly or through a chain of
/// `refines`. A capability does not refine itself. Unknown names refine
/// nothing. The walk is bounded by the table's length, so a cycle (which the
/// table's own test rules out) cannot loop.
pub fn refines(capability: &str, ancestor: &str) -> bool {
    let mut current = connector_capability(capability);
    for _ in 0..CONNECTOR_CAPABILITIES.len() {
        let Some(parent) = current.and_then(|entry| entry.refines) else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        current = connector_capability(parent);
    }
    false
}

/// The names of the capabilities whose bundle is `category`, for an error
/// that tells a manifest author which capability to name.
pub fn capabilities_in_bundle(category: &str) -> Vec<&'static str> {
    CONNECTOR_CAPABILITIES
        .iter()
        .filter(|entry| entry.bundle == category)
        .map(|entry| entry.name)
        .collect()
}

#[cfg(test)]
mod tests {
    //! The registry is a static table; these tests hold it to the naming
    //! rule and the two tables of the spec section. No test double is used.

    use std::collections::HashSet;

    use super::*;
    use crate::schema::CONNECTOR_APPROVAL_CATEGORIES;

    /// The section's naming rule: two to four dot-separated segments of
    /// lowercase ASCII letters, digits and `_`, never equal to a request
    /// category, and no segment `approve`.
    #[test]
    fn every_connector_capability_follows_the_naming_rule() {
        let mut seen = HashSet::new();
        for entry in CONNECTOR_CAPABILITIES {
            let segments: Vec<&str> = entry.name.split('.').collect();
            assert!((2..=4).contains(&segments.len()), "{}", entry.name);
            for segment in &segments {
                assert!(
                    !segment.is_empty()
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
                    "{}",
                    entry.name
                );
                assert_ne!(*segment, "approve", "{}", entry.name);
            }
            assert!(
                !ah_org_context::is_request_category(entry.name),
                "{}",
                entry.name
            );
            assert!(
                seen.insert(entry.name),
                "{} is registered twice",
                entry.name
            );
            assert!(
                CONNECTOR_APPROVAL_CATEGORIES.contains(&entry.bundle),
                "{}",
                entry.name
            );
            assert_eq!(entry.family(), segments[0]);
            if let Some(parent) = entry.refines {
                assert!(connector_capability(parent).is_some(), "{}", entry.name);
            }
            // A read or local capability takes no limit field (APR-AREQ9).
            if entry.class.is_read_tier_class() {
                assert!(!entry.amount_limits, "{}", entry.name);
            }
        }
    }

    /// The table is exactly the spec's: 31 entries, with these classes,
    /// bundles, refinements and limit fields.
    #[test]
    fn the_registry_matches_the_section_tables() {
        type Row = (
            &'static str,
            &'static str,
            &'static str,
            Option<&'static str>,
            bool,
        );
        let expected: [Row; 31] = [
            ("payments.read", "spend.approve", "read", None, false),
            ("ledger.read", "spend.approve", "read", None, false),
            ("treasury.read", "spend.approve", "read", None, false),
            ("crm.read", "publication.approve", "read", None, false),
            ("email.read", "publication.approve", "read", None, false),
            ("analytics.read", "publication.approve", "read", None, false),
            ("cms.read", "publication.approve", "read", None, false),
            ("social.read", "publication.approve", "read", None, false),
            ("cms.preview", "publication.approve", "local", None, false),
            ("docs.read", "legal.approve", "read", None, false),
            ("knowledge.read", "publication.approve", "read", None, false),
            ("contracts.read", "legal.approve", "read", None, false),
            ("contracts.diff", "legal.approve", "local", None, false),
            ("payments.refund", "spend.approve", "spend", None, true),
            (
                "billing.credit_note.issue",
                "spend.approve",
                "spend",
                None,
                true,
            ),
            ("billing.draft.create", "spend.approve", "draft", None, true),
            (
                "billing.invoice.create",
                "spend.approve",
                "spend",
                None,
                false,
            ),
            (
                "ledger.journal_entry.post",
                "spend.approve",
                "spend",
                None,
                true,
            ),
            ("ledger.categorize", "spend.approve", "spend", None, false),
            (
                "disputes.evidence.submit",
                "spend.approve",
                "outward",
                None,
                false,
            ),
            (
                "cms.draft.create",
                "publication.approve",
                "draft",
                None,
                false,
            ),
            (
                "cms.publish.public",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "social.post.public",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "email.draft.create",
                "publication.approve",
                "draft",
                None,
                false,
            ),
            (
                "email.sequence.enroll",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "crm.record.update",
                "publication.approve",
                "record",
                None,
                false,
            ),
            (
                "docs.suggest",
                "publication.approve",
                "outward",
                None,
                false,
            ),
            (
                "docs.suggest.legal",
                "legal.approve",
                "outward",
                Some("docs.suggest"),
                false,
            ),
            ("contracts.draft", "legal.approve", "draft", None, false),
            ("contracts.send", "legal.approve", "binding", None, false),
            (
                "knowledge.write",
                "publication.approve",
                "record",
                None,
                false,
            ),
        ];
        let actual: Vec<Row> = CONNECTOR_CAPABILITIES
            .iter()
            .map(|e| {
                (
                    e.name,
                    e.bundle,
                    e.class.token(),
                    e.refines,
                    e.amount_limits,
                )
            })
            .collect();
        assert_eq!(actual, expected);
        let read_tier =
            CONNECTOR_CAPABILITIES.iter().filter(|e| e.class.is_read_tier_class()).count();
        assert_eq!(read_tier, 13);
        assert_eq!(CONNECTOR_CAPABILITIES.len() - read_tier, 18);
    }

    #[test]
    fn lookup_family_and_cancel_window() {
        let ledger = connector_capability("ledger.read").expect("registered");
        assert_eq!(ledger.family(), "ledger");
        assert_eq!(ledger.default_cancel_window_seconds(), 0);
        let preview = connector_capability("cms.preview").expect("registered");
        assert_eq!(preview.class, ConnectorCapabilityClass::Local);
        assert_eq!(preview.default_cancel_window_seconds(), 0);
        let post = connector_capability("ledger.journal_entry.post").expect("registered");
        assert_eq!(post.family(), "ledger");
        assert_eq!(post.default_cancel_window_seconds(), 600);
        assert_eq!(
            connector_capability("docs.suggest.legal").unwrap().family(),
            "docs"
        );
        for unknown in [
            "",
            "ledger",
            "ledger.read ",
            "Ledger.read",
            "spend.approve",
            "*",
        ] {
            assert!(connector_capability(unknown).is_none(), "{unknown:?}");
        }
    }

    #[test]
    fn refinement_is_directional_and_not_reflexive() {
        assert!(refines("docs.suggest.legal", "docs.suggest"));
        assert!(!refines("docs.suggest", "docs.suggest.legal"));
        assert!(!refines("docs.suggest", "docs.suggest"));
        assert!(!refines("docs.suggest.legal", "docs.read"));
        assert!(!refines("unknown.capability", "docs.suggest"));
        assert!(!refines("docs.suggest.legal", "unknown.capability"));
    }

    #[test]
    fn tier_and_class_wire_names_are_snake_case() {
        assert_eq!(
            serde_json::to_value(ConnectorTier::ReadOnly).unwrap(),
            serde_json::json!("read_only")
        );
        assert_eq!(
            serde_json::to_value(ConnectorTier::WriteGated).unwrap(),
            serde_json::json!("write_gated")
        );
        assert_eq!(
            serde_json::from_value::<ConnectorTier>(serde_json::json!("write_gated")).unwrap(),
            ConnectorTier::WriteGated
        );
        assert!(serde_json::from_value::<ConnectorTier>(serde_json::json!("write-gated")).is_err());
        for tier in [ConnectorTier::ReadOnly, ConnectorTier::WriteGated] {
            assert_eq!(
                serde_json::to_value(tier).unwrap(),
                serde_json::json!(tier.token())
            );
        }
        for entry in CONNECTOR_CAPABILITIES {
            assert_eq!(
                serde_json::to_value(entry.class).unwrap(),
                serde_json::json!(entry.class.token())
            );
        }
    }

    #[test]
    fn bundles_name_their_capabilities() {
        let legal = capabilities_in_bundle("legal.approve");
        assert_eq!(
            legal,
            [
                "docs.read",
                "contracts.read",
                "contracts.diff",
                "docs.suggest.legal",
                "contracts.draft",
                "contracts.send"
            ]
        );
        assert!(capabilities_in_bundle("task.create").is_empty());
    }
}
