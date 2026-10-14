// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolving one launch's execution contract.
//!
//! A launch is resolved once, through the same merge as configuration:
//!
//! 1. the profile's layers (or one published revision),
//! 2. the binding's `execution-overrides`, if a binding launched it,
//! 3. the launch's explicit overrides,
//! 4. the launch's inline fields (its anonymous profile).
//!
//! Steps 1–3 merge under the field rules, so a grant is intersected at every
//! step and can never be widened. Inline fields fill only fields steps 1–3 left
//! unset: a field set both inline and by the profile without an explicit
//! override is an `ambiguous-field` diagnostic naming both origins, never a
//! silent precedence decision (`specs/Execution-Profiles.md` § "Compatibility
//! and implementation"). A field set inline that an explicit override also sets
//! yields to the override.

use std::collections::BTreeMap;

use ah_config_types::execution_profiles::{ExecutionBindingBody, ExecutionProfileBody};
use ah_rest_api_contract::{CreateTaskRequest, DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::Value;

use crate::catalog::ResolvedProfile;
use crate::merge::{Contribution, Merged, MergedField};
use crate::normalize::{AnonymousProfile, TaskLaunchInput, launch_request};
use crate::validate::{validate_contribution, validate_merged};

/// Everything one launch names.
#[derive(Clone, Debug, Default)]
pub struct LaunchSettings {
    /// The selected profile, merged from its layers or read from a published
    /// revision.
    pub profile: Option<ResolvedProfile>,
    /// The binding that launched it: its name and execution keys.
    pub binding: Option<(String, ExecutionBindingBody)>,
    /// Explicit per-launch overrides.
    pub overrides: Option<ExecutionProfileBody>,
    /// The launch's inline fields.
    pub inline: Option<AnonymousProfile>,
}

/// A launch's resolved execution contract: every resolved field with its
/// origins, and the diagnostics of the resolution.
#[derive(Clone, Debug)]
pub struct ResolvedExecutionContract {
    /// The profile it was resolved from, if one was named.
    pub profile: Option<String>,
    /// The published revision it was resolved from, if it was pinned.
    pub profile_revision: Option<String>,
    merged: Merged,
    /// Field-level diagnostics.
    pub diagnostics: Vec<FieldDiagnostic>,
}

impl ResolvedExecutionContract {
    /// The resolved fields.
    pub fn merged(&self) -> &Merged {
        &self.merged
    }

    /// The resolved fields as a profile. Fields that failed validation were
    /// dropped (and reported), so this always parses.
    pub fn body(&self) -> ExecutionProfileBody {
        serde_json::from_value(Value::Object(self.merged.table())).unwrap_or_default()
    }

    /// The origins of every resolved field.
    pub fn origins(&self) -> BTreeMap<String, Vec<FieldOrigin>> {
        self.merged.origins()
    }

    /// Whether no diagnostic blocks the launch.
    pub fn is_launchable(&self) -> bool {
        !self.diagnostics.iter().any(FieldDiagnostic::is_error)
    }

    /// The `CreateTaskRequest` this contract launches with `input`.
    pub fn launch_request(
        &self,
        input: &TaskLaunchInput,
    ) -> Result<CreateTaskRequest, Vec<FieldDiagnostic>> {
        if !self.is_launchable() {
            return Err(self.diagnostics.iter().filter(|d| d.is_error()).cloned().collect());
        }
        launch_request(&self.body(), input)
    }
}

fn validated(
    origin: FieldOrigin,
    body: &ExecutionProfileBody,
    out: &mut Vec<FieldDiagnostic>,
) -> Contribution {
    let raw = Contribution::from_body(origin, body);
    let (table, mut diagnostics) = validate_contribution(&raw.table, &raw.origin);
    out.append(&mut diagnostics);
    Contribution {
        origin: raw.origin,
        table,
    }
}

/// Resolve a launch.
pub fn resolve_contract(settings: &LaunchSettings) -> ResolvedExecutionContract {
    let mut diagnostics = Vec::new();
    let mut merged = Merged::default();
    let mut profile_name = None;
    if let Some(profile) = &settings.profile {
        profile_name = Some(profile.name.clone());
        merged = profile.merged.clone();
        diagnostics.extend(profile.diagnostics.iter().cloned());
    }

    if let Some((name, binding)) = &settings.binding {
        if let Some(overrides) = &binding.execution_overrides {
            let contribution = validated(
                FieldOrigin::Binding {
                    binding: name.clone(),
                },
                overrides,
                &mut diagnostics,
            );
            merged.apply(&contribution);
        }
    }

    let mut overridden = Vec::new();
    if let Some(overrides) = &settings.overrides {
        let contribution = validated(FieldOrigin::Override, overrides, &mut diagnostics);
        overridden = crate::rules::flatten(&contribution.table)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        merged.apply(&contribution);
    }

    if let Some(inline) = &settings.inline {
        for contribution in inline.contributions() {
            let (table, mut found) =
                validate_contribution(&contribution.table, &contribution.origin);
            diagnostics.append(&mut found);
            for (path, value) in crate::rules::flatten(&table) {
                if overridden.contains(&path) {
                    diagnostics.push(FieldDiagnostic::warning(
                        path.clone(),
                        DiagnosticCode::AmbiguousField,
                        "set inline and by an explicit override; the override applies",
                        vec![contribution.origin.clone(), FieldOrigin::Override],
                    ));
                    continue;
                }
                match merged.field(&path) {
                    Some(existing) => {
                        let mut origins = existing.origins.clone();
                        origins.push(contribution.origin.clone());
                        diagnostics.push(FieldDiagnostic::error(
                            path.clone(),
                            DiagnosticCode::AmbiguousField,
                            "set both inline and by the execution profile; name it in the \
                             launch's explicit overrides to override the profile, or leave one \
                             of them unset",
                            origins,
                        ));
                    }
                    None => merged.set(
                        &path,
                        MergedField {
                            value,
                            origins: vec![contribution.origin.clone()],
                        },
                    ),
                }
            }
        }
    }

    diagnostics.append(&mut merged.take_diagnostics());
    diagnostics.extend(validate_merged(&merged));
    ResolvedExecutionContract {
        profile: profile_name,
        profile_revision: None,
        merged,
        diagnostics,
    }
}

impl ResolvedExecutionContract {
    /// Mark the contract as resolved from a published revision.
    pub fn pinned_to(mut self, revision: impl Into<String>) -> Self {
        self.profile_revision = Some(revision.into());
        self
    }

    /// Add a diagnostic found after resolution (an unknown workspace, a
    /// closure outside the grant).
    pub fn push_diagnostic(&mut self, diagnostic: FieldDiagnostic) {
        self.diagnostics.push(diagnostic);
    }
}

impl ResolvedExecutionContract {
    /// A contract assembled from already-merged fields (a child narrowed from
    /// its parent's sealed contract, [`crate::admission::child_contract`]).
    pub fn from_parts(
        profile: Option<String>,
        profile_revision: Option<String>,
        merged: Merged,
        diagnostics: Vec<FieldDiagnostic>,
    ) -> Self {
        let mut diagnostics = diagnostics;
        diagnostics.extend(validate_merged(&merged));
        Self {
            profile,
            profile_revision,
            merged,
            diagnostics,
        }
    }
}
