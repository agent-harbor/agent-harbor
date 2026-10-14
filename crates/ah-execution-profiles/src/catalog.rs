// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The execution profiles of one configuration scope.
//!
//! A profile may be defined, in part, by several layers (system, user, the
//! workspace file, the database org/team/workspace fragments, the repository
//! scopes). The catalog collects every layer's `[execution-profiles.<name>]`
//! table as a [`Contribution`] tagged with the layer's scope, trust tier and
//! origin, lowest precedence first, and [`ExecutionProfileCatalog::resolve`]
//! merges them under the field rules. Non-overridable pins were applied by
//! `config-core` before the layers reached the catalog
//! (`Resolved::sandbox_effective_config`).

use std::collections::BTreeSet;

use ah_config_types::execution_profiles::PROFILES_KEY;
use ah_config_types::sandbox_profiles::EffectiveConfig;
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::Value;

use crate::merge::{Contribution, Merged};
use crate::validate::validate_contribution;

/// A profile merged from its layers.
#[derive(Clone, Debug)]
pub struct ResolvedProfile {
    /// The name.
    pub name: String,
    /// The merged fields and their origins.
    pub merged: Merged,
    /// Diagnostics of the layers and of the merge.
    pub diagnostics: Vec<FieldDiagnostic>,
}

/// The execution profiles one scope's configuration defines.
#[derive(Clone, Debug, Default)]
pub struct ExecutionProfileCatalog {
    /// `(name, contribution)`, lowest precedence first.
    contributions: Vec<(String, Contribution)>,
    /// Layers whose `execution-profiles` is not a table of tables.
    malformed: Vec<FieldDiagnostic>,
}

impl ExecutionProfileCatalog {
    /// The catalog of the scope `config` describes.
    pub fn from_config(config: &EffectiveConfig) -> Self {
        let mut catalog = Self::default();
        for layer in config.layers() {
            let Some(profiles) = layer.document.get(PROFILES_KEY) else {
                continue;
            };
            let origin = FieldOrigin::Layer {
                scope: layer.scope.tag.clone(),
                tier: layer.scope.tier.id().to_string(),
                source: layer.origin.clone(),
            };
            let Some(profiles) = profiles.as_object() else {
                catalog.malformed.push(FieldDiagnostic::error(
                    PROFILES_KEY,
                    DiagnosticCode::SchemaViolation,
                    "must be a table of profiles",
                    vec![origin],
                ));
                continue;
            };
            for (name, table) in profiles {
                match table {
                    Value::Object(table) => catalog.contributions.push((
                        name.clone(),
                        Contribution {
                            origin: origin.clone(),
                            table: table.clone(),
                        },
                    )),
                    _ => catalog.malformed.push(FieldDiagnostic::error(
                        format!("{PROFILES_KEY}.{name}"),
                        DiagnosticCode::SchemaViolation,
                        "must be a table",
                        vec![origin.clone()],
                    )),
                }
            }
        }
        catalog
    }

    /// Every profile name, sorted.
    pub fn names(&self) -> Vec<String> {
        let names: BTreeSet<&String> = self.contributions.iter().map(|(name, _)| name).collect();
        names.into_iter().cloned().collect()
    }

    /// Whether `name` is defined in this scope.
    pub fn contains(&self, name: &str) -> bool {
        self.contributions.iter().any(|(n, _)| n == name)
    }

    /// The validated contributions to `name`, lowest precedence first, and
    /// their diagnostics.
    pub fn contributions(&self, name: &str) -> (Vec<Contribution>, Vec<FieldDiagnostic>) {
        let mut diagnostics = self.malformed.clone();
        let mut out = Vec::new();
        for (_, contribution) in self.contributions.iter().filter(|(n, _)| n == name) {
            let (table, mut found) =
                validate_contribution(&contribution.table, &contribution.origin);
            diagnostics.append(&mut found);
            out.push(Contribution {
                origin: contribution.origin.clone(),
                table,
            });
        }
        (out, diagnostics)
    }

    /// Merge `name`'s layers. An unknown name is an `unknown-profile`
    /// diagnostic listing the profiles that resolve here.
    pub fn resolve(&self, name: &str) -> Result<ResolvedProfile, FieldDiagnostic> {
        if !self.contains(name) {
            let names = self.names();
            return Err(FieldDiagnostic::error(
                "execution-profile",
                DiagnosticCode::UnknownProfile,
                if names.is_empty() {
                    format!("no execution profile {name} is defined in this scope")
                } else {
                    format!(
                        "no execution profile {name} is defined in this scope; defined: {}",
                        names.join(", ")
                    )
                },
                Vec::new(),
            ));
        }
        let (contributions, mut diagnostics) = self.contributions(name);
        let mut merged = Merged::of(&contributions);
        diagnostics.append(&mut merged.take_diagnostics());
        Ok(ResolvedProfile {
            name: name.to_string(),
            merged,
            diagnostics,
        })
    }
}
