// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Organization, people, and grants as configuration sections.
//!
//! These types are the typed, schema-generating representation of the `[org]`
//! configuration sections described in
//! [`specs/Organizational-Context.md`] §"`org` configuration schema" and
//! [`specs/Configuration.md`] §"Organization, People, and Grants as
//! Configuration". They replace the former standalone `.ah/org/org.toml`
//! document (schema `ah.org-context.v1`): the field shapes are identical, but
//! the sections now resolve through the normal layered configuration system and
//! use kebab-case keys (`constraints-spec`, `ah-user-ids`, `monthly-usd`,
//! `about-file`).
//!
//! This crate carries **only** the typed shapes — validation (unique ids,
//! dangling role references, malformed grants) and the authority resolver live
//! in `ah-org-context`, which builds an `OrgContext` from an [`OrgConfig`] via
//! `OrgContext::from_config`.
//!
//! ```toml
//! [org]
//! name = "Metacraft Labs"
//! constraints-spec = "specs/Company/Operating-Constraints.md"   # optional
//!
//! [[org.roles]]
//! id = "founder"
//! grants = ["*"]                                                  # "*" = all
//!
//! [[org.people]]
//! id = "zahary"
//! name = "Zahary Karadjov"
//! roles = ["founder"]
//! ah-user-ids = ["1111...-1111"]
//! chat = { telegram = "@zahary", slack = "U0123" }
//! about = """
//! Founder / systems architect.
//! """
//! # about-file = "ah-db://$org/people/zahary.md"   # inline `about` wins
//!
//! [org.escalation]
//! "product.decision" = ["product-owner", "founder"]
//! default            = ["founder"]
//!
//! [org.spend]
//! founder = { monthly-usd = "unlimited" }
//! product-owner = { monthly-usd = 500 }
//! ```

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The `[org]` configuration subtree — roles, people, grants, escalation
/// chains, and spend envelopes.
///
/// Every field is optional so the section can be partially specified and merged
/// across configuration layers. A fully-absent `[org]` section resolves to the
/// unrestricted solo-developer default (see `ah-org-context::solo`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct OrgConfig {
    /// The organization's display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Optional pointer to the org's mission/constraints spec. A plain workspace
    /// path (committed in-tree) or a file-reference URI resolved at use-time
    /// through the CFG7 file-reference resolver (`ah-file-ref`): `ah-db://$org|$team/<name>`
    /// for an admin-managed virtual file, or `ah-lib://<path>` for a built-in
    /// asset. Not secret-bearing, so it is virtual-file eligible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraints_spec: Option<String>,

    /// The `[[org.roles]]` table — roles and the request-category grants they
    /// confer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<OrgRole>,

    /// The `[[org.people]]` table — people, the roles they hold, and the
    /// external identities that resolve to them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<OrgPerson>,

    /// The `[org.escalation]` block — per-category ordered role chains plus a
    /// reserved `default` chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation: Option<OrgEscalation>,

    /// The `[org.spend]` block — per-role monthly spend envelopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spend: Option<OrgSpend>,

    /// The `[org.capability_policy]` block — the cap on the effects a
    /// workspace's capability policy may set
    /// (`specs/Interactive-Login-Requests.md` APR-AREQ9). Read only from the
    /// trusted layers (tenant, team, user).
    #[serde(
        default,
        rename = "capability_policy",
        skip_serializing_if = "Option::is_none"
    )]
    pub capability_policy: Option<crate::capability_policy::OrgCapabilityPolicyConfig>,
}

/// A `[[org.roles]]` entry: a role and the request-category grants it confers,
/// optionally scoped to a set of projects. `Eq` is not derived because the
/// optional `budget` carries USD amounts as `f64`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct OrgRole {
    /// Stable role id (e.g. `founder`, `product-owner`, `contributor`).
    pub id: String,

    /// Human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Granted request categories. A single `"*"` entry grants every category.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,

    /// Project scope: `Some(list)` restricts the grants to those projects;
    /// `None` means the grants apply to every project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projects: Option<Vec<String>>,

    /// The role's spend caps: a `budget` table on this entry, written as
    /// `[org.roles.budget]` directly after the `[[org.roles]]` header (or as an
    /// inline table). Unknown keys inside it are rejected. See
    /// [`crate::spend::RoleBudgetConfig`] and `specs/Spend-Circuit-Breakers.md`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<crate::spend::RoleBudgetConfig>,
}

/// A `[[org.people]]` entry: a person, the roles they hold, the external
/// identities that resolve to them, and an optional free-form profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct OrgPerson {
    /// Stable person id.
    pub id: String,

    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// The role ids this person holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,

    /// Chat bindings by channel (`telegram`, `slack`, …) to a platform
    /// id/handle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<BTreeMap<String, String>>,

    /// Agent Harbor account ids (JWT `sub`) that map (primary) to this person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ah_user_ids: Option<Vec<String>>,

    /// Optional free-form profile, folded in as a multi-line string (expertise,
    /// communication-style preferences, current focus — not limited to
    /// biography). Injected roster-wide into agent prompts as the "## Team"
    /// preamble. Inline `about` wins when both `about` and `about-file` are set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,

    /// Alternatively reference the profile as a file (plain workspace path or a
    /// file-reference URI such as `ah-db://$org/...`). Resolved at use-time
    /// through the CFG7 file-reference resolver (`ah-file-ref::FileRefResolver`);
    /// inline `about` takes precedence when both are set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about_file: Option<String>,
}

/// The `[org.escalation]` block: a per-category ordered list of roles to ask,
/// plus a reserved `default` chain.
///
/// The table mixes category keys (`"product.decision"`, …) with the reserved
/// `default` key; the category keys are captured by the flattened `by_category`
/// map and `default` is split out into its own field, mirroring the resolver's
/// model in `ah-org-context`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct OrgEscalation {
    /// The reserved fallback chain used when a category has no specific entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default: Vec<String>,

    /// Category name → ordered list of roles to ask (first reachable wins).
    #[serde(flatten)]
    pub by_category: BTreeMap<String, Vec<String>>,
}

/// The `[org.spend]` block: per-role monthly spend envelopes, keyed by role id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(transparent)]
pub struct OrgSpend(pub BTreeMap<String, OrgSpendEnvelope>);

/// A single role's spend envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct OrgSpendEnvelope {
    /// The monthly USD envelope: `"unlimited"` or a number.
    pub monthly_usd: MonthlyUsd,
}

/// A monthly spend envelope value: either the literal `"unlimited"` or a fixed
/// USD amount.
///
/// Serializes as a bare number (`500`) or the string `"unlimited"`, matching the
/// `monthly-usd = 500` / `monthly-usd = "unlimited"` TOML forms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum MonthlyUsd {
    /// A fixed monthly USD cap.
    Amount(f64),
    /// The literal `"unlimited"` — no cap.
    Unlimited(UnlimitedLiteral),
}

/// The single-variant `"unlimited"` literal that [`MonthlyUsd::Unlimited`]
/// carries. Kept as its own enum so serde/schemars produce a `const "unlimited"`
/// alternative in the untagged union without a hand-written `Deserialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum UnlimitedLiteral {
    /// The `"unlimited"` token.
    Unlimited,
}

impl MonthlyUsd {
    /// The unlimited envelope.
    pub fn unlimited() -> Self {
        MonthlyUsd::Unlimited(UnlimitedLiteral::Unlimited)
    }

    /// A fixed-amount envelope.
    pub fn amount(v: f64) -> Self {
        MonthlyUsd::Amount(v)
    }

    /// Whether this envelope is unlimited.
    pub fn is_unlimited(&self) -> bool {
        matches!(self, MonthlyUsd::Unlimited(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_sections_parse_from_kebab_case_toml() {
        // The `[org]` sections use kebab-case keys and nest under `org.*`.
        let toml_str = r#"
[org]
name = "Metacraft Labs"
constraints-spec = "specs/Company/Operating-Constraints.md"

[[org.roles]]
id = "founder"
description = "Full authority."
grants = ["*"]

[[org.roles]]
id = "product-owner"
grants = ["task.create", "product.decision"]
projects = ["reprobuild"]

[[org.people]]
id = "zahary"
name = "Zahary Karadjov"
roles = ["founder"]
ah-user-ids = ["11111111-1111-1111-1111-111111111111"]
chat = { telegram = "@zahary", slack = "U01234567" }
about = """
Founder / systems architect.
"""

[org.escalation]
"product.decision" = ["product-owner", "founder"]
default = ["founder"]

[org.spend]
founder = { monthly-usd = "unlimited" }
product-owner = { monthly-usd = 500 }
"#;

        #[derive(Deserialize)]
        struct Wrapper {
            org: OrgConfig,
        }
        let cfg: Wrapper = toml::from_str(toml_str).unwrap();
        let org = cfg.org;

        assert_eq!(org.name.as_deref(), Some("Metacraft Labs"));
        assert_eq!(
            org.constraints_spec.as_deref(),
            Some("specs/Company/Operating-Constraints.md")
        );
        assert_eq!(org.roles.len(), 2);
        let po = org.roles.iter().find(|r| r.id == "product-owner").unwrap();
        assert_eq!(
            po.projects.as_deref(),
            Some(&["reprobuild".to_string()][..])
        );

        let zahary = &org.people[0];
        assert_eq!(zahary.name.as_deref(), Some("Zahary Karadjov"));
        assert_eq!(
            zahary.ah_user_ids.as_deref(),
            Some(&["11111111-1111-1111-1111-111111111111".to_string()][..])
        );
        assert_eq!(
            zahary.chat.as_ref().unwrap().get("slack").map(String::as_str),
            Some("U01234567")
        );
        assert!(zahary.about.as_deref().unwrap().contains("systems architect"));

        // Escalation splits `default` out of the category map.
        let esc = org.escalation.as_ref().unwrap();
        assert_eq!(esc.default, vec!["founder".to_string()]);
        assert_eq!(
            esc.by_category.get("product.decision").unwrap(),
            &vec!["product-owner".to_string(), "founder".to_string()]
        );
        assert!(!esc.by_category.contains_key("default"));

        // Spend: integer and "unlimited" both round-trip.
        let spend = org.spend.as_ref().unwrap();
        assert_eq!(
            spend.0.get("founder").unwrap().monthly_usd,
            MonthlyUsd::unlimited()
        );
        assert_eq!(
            spend.0.get("product-owner").unwrap().monthly_usd,
            MonthlyUsd::Amount(500.0)
        );
    }

    #[test]
    fn monthly_usd_accepts_integer_float_and_unlimited() {
        #[derive(Deserialize)]
        #[serde(rename_all = "kebab-case")]
        struct K {
            monthly_usd: MonthlyUsd,
        }

        let int: K = toml::from_str(r#"monthly-usd = 500"#).unwrap();
        assert_eq!(int.monthly_usd, MonthlyUsd::Amount(500.0));

        let float: K = toml::from_str(r#"monthly-usd = 12.5"#).unwrap();
        assert_eq!(float.monthly_usd, MonthlyUsd::Amount(12.5));

        let unl: K = toml::from_str(r#"monthly-usd = "unlimited""#).unwrap();
        assert!(unl.monthly_usd.is_unlimited());
    }

    #[test]
    fn json_uses_kebab_case_keys() {
        let org = OrgConfig {
            constraints_spec: Some("x".to_string()),
            people: vec![OrgPerson {
                id: "p".to_string(),
                name: None,
                roles: vec![],
                chat: None,
                ah_user_ids: Some(vec!["u".to_string()]),
                about: None,
                about_file: Some("f".to_string()),
            }],
            ..Default::default()
        };
        let json = serde_json::to_string(&org).unwrap();
        assert!(json.contains("\"constraints-spec\""), "{json}");
        assert!(json.contains("\"ah-user-ids\""), "{json}");
        assert!(json.contains("\"about-file\""), "{json}");
    }
}
