// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Milestone-driven execution policy — M19.
//!
//! `:complexity:` already told `ah implement --milestone-strategy auto` whether
//! to run a milestone single-shot or as a curated backlog. M19 gives it a
//! second consequence: it also picks the TIER the work is given
//! (`Task-Orchestration-SDK.md` §"Requirements, not resources").
//!
//! ## Why the mapping is operator-configured and not a table in the code
//!
//! Which agent `heavy` means is already the user's decision — that is the whole
//! point of the tier indirection. A hardcoded `large ⇒ heavy` would put half of
//! that decision back in the binary: the operator would still choose what
//! `heavy` costs, but not whether their own `large` milestones are worth it.
//! Two deployments that disagree about that would have to fork the code rather
//! than edit a config file.
//!
//! An ABSENT mapping means no tier is chosen, not a default one. A default here
//! would silently promote every `large` milestone in every existing plan to
//! whatever the operator happened to call their expensive tier — a spend
//! increase nobody asked for, arriving with an upgrade.
//!
//! ```toml
//! [milestones.complexity-tiers]
//! small = "cheap"
//! medium = "standard"
//! large = "heavy"
//! ```

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Whether pending specification changes prevent milestone completion.
///
/// See `ah-lib/specs/Milestones-Files.md` § "Review Record". This policy does
/// not change planning-time structural validity or complexity-to-tier selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SpecApprovalMode {
    /// Every non-editorial entry must record an operator approval.
    #[default]
    Required,
    /// Report pending entries while permitting completion.
    Advisory,
}

// Configuration modes are strings. Derived unit-enum deserialization also
// accepts externally tagged objects such as {"advisory": null}; those must not
// select a completion policy through a typed view independently of its schema.
impl<'de> Deserialize<'de> for SpecApprovalMode {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "required" => Ok(Self::Required),
            "advisory" => Ok(Self::Advisory),
            _ => Err(serde::de::Error::unknown_variant(
                &value,
                &["required", "advisory"],
            )),
        }
    }
}

/// `[milestones]` — how milestone properties drive execution.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct MilestonesConfig {
    /// Per-entry specification approval policy (required when absent).
    #[serde(default)]
    pub spec_approval: SpecApprovalMode,

    /// `:complexity:` value ⇒ tier name, as the operator defines it.
    ///
    /// Keys are matched case-insensitively (`Large` and `large` are the same
    /// annotation); values are passed through verbatim, because the tier
    /// vocabulary belongs to whoever wrote `agents[]` and this file has no
    /// business knowing which names are legal. A tier this maps to but the task
    /// does not declare is refused at spawn — see
    /// `ah_rest_server::placement`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub complexity_tiers: BTreeMap<String, String>,
}

// Serde's derived struct visitor also accepts sequences. A config section is a
// table/object, so `[]` must not silently select every default through a typed
// view that is used independently of JSON Schema validation. Deserialize just
// the map shape, retaining ordinary Serde enum/map errors and closed fields.
impl<'de> Deserialize<'de> for MilestonesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PolicyVisitor;
        impl<'de> serde::de::Visitor<'de> for PolicyVisitor {
            type Value = MilestonesConfig;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a milestone policy table")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut spec_approval = None;
                let mut complexity_tiers = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "spec-approval" => {
                            if spec_approval.is_some() {
                                return Err(serde::de::Error::duplicate_field("spec-approval"));
                            }
                            spec_approval = Some(map.next_value()?);
                        }
                        "complexity-tiers" => {
                            if complexity_tiers.is_some() {
                                return Err(serde::de::Error::duplicate_field("complexity-tiers"));
                            }
                            complexity_tiers = Some(map.next_value()?);
                        }
                        _ => {
                            return Err(serde::de::Error::unknown_field(
                                &key,
                                &["spec-approval", "complexity-tiers"],
                            ));
                        }
                    }
                }
                Ok(MilestonesConfig {
                    spec_approval: spec_approval.unwrap_or_default(),
                    complexity_tiers: complexity_tiers.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_map(PolicyVisitor)
    }
}

impl MilestonesConfig {
    /// The tier an operator assigned to this `:complexity:` value.
    ///
    /// `None` when the milestone carries no complexity, when the operator
    /// configured no mapping, or when they configured one that does not mention
    /// this value. All three mean the same thing — nobody said what tier this
    /// work deserves — and inventing one would be inventing a spend decision.
    pub fn tier_for_complexity(&self, complexity: &str) -> Option<&str> {
        let wanted = complexity.trim();
        if wanted.is_empty() {
            return None;
        }
        self.complexity_tiers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(wanted))
            .map(|(_, tier)| tier.as_str())
            .filter(|tier| !tier.trim().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mapping(pairs: &[(&str, &str)]) -> MilestonesConfig {
        MilestonesConfig {
            complexity_tiers: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_operators_mapping_decides_the_tier_and_not_a_table_in_the_code() {
        let operator = mapping(&[("large", "heavy"), ("small", "cheap")]);
        assert_eq!(operator.tier_for_complexity("large"), Some("heavy"));
        assert_eq!(operator.tier_for_complexity("small"), Some("cheap"));

        // A DIFFERENT operator maps the same annotations to different tiers,
        // and gets their own answer. If this were hardcoded the two would be
        // forced to agree.
        let other = mapping(&[("large", "premium"), ("small", "budget")]);
        assert_eq!(other.tier_for_complexity("large"), Some("premium"));
        assert_eq!(other.tier_for_complexity("small"), Some("budget"));
    }

    #[test]
    fn an_unmapped_or_absent_complexity_chooses_no_tier_rather_than_a_default() {
        let operator = mapping(&[("large", "heavy")]);
        assert_eq!(operator.tier_for_complexity("medium"), None);
        assert_eq!(operator.tier_for_complexity(""), None);
        assert_eq!(
            MilestonesConfig::default().tier_for_complexity("large"),
            None,
            "no configured mapping must not silently promote every large milestone"
        );
    }

    #[test]
    fn the_complexity_annotation_is_matched_case_insensitively() {
        let operator = mapping(&[("Large", "heavy")]);
        assert_eq!(operator.tier_for_complexity("large"), Some("heavy"));
        assert_eq!(operator.tier_for_complexity("LARGE"), Some("heavy"));
    }
}
