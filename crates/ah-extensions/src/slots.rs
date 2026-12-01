// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The core **slot registry** (`specs/Extensions.md` §"Slots";
//! Enabled-Practices EP1).
//!
//! A slot is a named role an Extension fills by listing it in its manifest's
//! `provides`. Agent Harbor registers every slot here, with:
//!
//! - a **cardinality** — [`Cardinality::Exclusive`] (at most one effective
//!   provider per scope) or [`Cardinality::Multiple`];
//! - a **contract** — the option keys and types every provider must declare,
//!   which core code reads from the active provider instead of naming any
//!   Extension.
//!
//! The registry is closed: a manifest that provides an unregistered slot is
//! rejected at install-time validation
//! ([`crate::schema::ExtensionManifest::validate`]), and the final enablement
//! resolution step ([`crate::enablement::check_final_step`]) enforces
//! cardinality and contracts.

use crate::schema::OptionType;

/// How many effective providers a slot admits in one scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cardinality {
    /// At most one effective provider; a second is a configuration conflict.
    Exclusive,
    /// Any number of effective providers.
    Multiple,
}

/// One option every provider of a slot must declare in its `[[options]]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContractOption {
    /// The option key core code reads (`landing-branch`).
    pub key: &'static str,
    /// The type the provider must declare it with.
    pub option_type: OptionType,
    /// The value core code assumes when the provider's option resolves to no
    /// value (no stored value and no default), in its interpolation form.
    /// `None` means "unset" — the option is optional and has no core default.
    pub core_default: Option<&'static str>,
}

/// A registered slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotDefinition {
    /// The slot name a manifest lists in `provides`.
    pub name: &'static str,
    /// Human-readable label for the Practices view ("Branching model").
    pub label: &'static str,
    /// How many effective providers the slot admits per scope.
    pub cardinality: Cardinality,
    /// The options every provider must declare.
    pub contract: &'static [ContractOption],
}

/// The `branching-model` slot: one branching practice per scope, whose
/// options tell `ah implement` which branch a milestone lands on and whether
/// to publish that designation (`specs/Enabled-Practices.md` §"Branching
/// practices"). Its optional `[[landing_branch_rules]]` tables are added to the
/// contract by Enabled-Practices EP6.
pub const BRANCHING_MODEL: SlotDefinition = SlotDefinition {
    name: "branching-model",
    label: "Branching model",
    cardinality: Cardinality::Exclusive,
    contract: &[
        ContractOption {
            key: "landing-branch",
            option_type: OptionType::String,
            core_default: None,
        },
        ContractOption {
            key: "publish-landing-branch-on-start",
            option_type: OptionType::Bool,
            core_default: Some("false"),
        },
    ],
};

/// The `build-tool` slot: one build-tool practice per scope (for example
/// `reprobuild`). Its contract is empty.
pub const BUILD_TOOL: SlotDefinition = SlotDefinition {
    name: "build-tool",
    label: "Build tool",
    cardinality: Cardinality::Exclusive,
    contract: &[],
};

/// Every registered slot.
pub const REGISTERED_SLOTS: &[SlotDefinition] = &[BRANCHING_MODEL, BUILD_TOOL];

/// The registered slot named `name`, if any.
pub fn slot(name: &str) -> Option<&'static SlotDefinition> {
    REGISTERED_SLOTS.iter().find(|slot| slot.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registry_holds_the_two_exclusive_slots_with_their_contracts() {
        let branching = slot("branching-model").expect("branching-model is registered");
        assert_eq!(branching.cardinality, Cardinality::Exclusive);
        assert_eq!(
            branching
                .contract
                .iter()
                .map(|option| (option.key, option.option_type, option.core_default))
                .collect::<Vec<_>>(),
            vec![
                ("landing-branch", OptionType::String, None),
                (
                    "publish-landing-branch-on-start",
                    OptionType::Bool,
                    Some("false")
                ),
            ]
        );
        let build = slot("build-tool").expect("build-tool is registered");
        assert_eq!(build.cardinality, Cardinality::Exclusive);
        assert!(build.contract.is_empty());
        assert!(slot("deploy-target").is_none());
        let mut names: Vec<&str> = REGISTERED_SLOTS.iter().map(|s| s.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), REGISTERED_SLOTS.len(), "slot names are unique");
    }
}
