// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bindings that select a profile (`specs/Execution-Profiles.md` §
//! "Configuration and revisions"; `specs/Trigger-Bindings.md` § "Definition
//! and configuration").
//!
//! A binding owns its source authentication (`credential`) and its overlap
//! policy (`concurrency`); the profile owns what the run may use. The two
//! credential fields are never interchangeable, in either direction:
//!
//! - the binding's source credential is never released to the run, even when
//!   a profile layer or the binding's own overrides list it in
//!   `credential-refs` ([`resolve_binding`] refuses the contract);
//! - a credential reference the profile releases to runs never authenticates
//!   the event source ([`source_credential`] refuses it, and never falls back
//!   to `credential-refs` when the binding names no credential).

use ah_config_types::execution_profiles::ExecutionBindingBody;
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::Value;

use crate::catalog::ExecutionProfileCatalog;
use crate::contract::{LaunchSettings, ResolvedExecutionContract, resolve_contract};
use crate::validate::validate_binding_table;

fn binding_origin(name: &str) -> FieldOrigin {
    FieldOrigin::Binding {
        binding: name.to_string(),
    }
}

/// Parse and schema-check a binding's execution keys.
pub fn parse_binding(
    name: &str,
    document: &Value,
) -> Result<ExecutionBindingBody, Vec<FieldDiagnostic>> {
    let failures = validate_binding_table(document, &binding_origin(name));
    if !failures.is_empty() {
        return Err(failures);
    }
    serde_json::from_value(document.clone()).map_err(|_| {
        vec![FieldDiagnostic::error(
            "(binding)",
            DiagnosticCode::SchemaViolation,
            "is not a binding table",
            vec![binding_origin(name)],
        )]
    })
}

/// The released credential references of a contract.
fn released(contract: &ResolvedExecutionContract) -> Vec<String> {
    contract.body().credential_refs.unwrap_or_default()
}

/// Resolve the contract a binding launches with: its profile, then its
/// overrides. A contract that would release the binding's source credential
/// to the run is refused with a `credential-not-interchangeable` diagnostic
/// on `credential-refs` naming every origin involved.
pub fn resolve_binding(
    name: &str,
    binding: &ExecutionBindingBody,
    catalog: &ExecutionProfileCatalog,
) -> ResolvedExecutionContract {
    let mut early = Vec::new();
    let profile = match &binding.execution_profile {
        Some(profile) => match catalog.resolve(profile) {
            Ok(resolved) => Some(resolved),
            Err(mut diagnostic) => {
                diagnostic.origins.push(binding_origin(name));
                early.push(diagnostic);
                None
            }
        },
        None => {
            early.push(FieldDiagnostic::error(
                "execution-profile",
                DiagnosticCode::InvalidValue,
                "a binding selects the execution profile its runs use",
                vec![binding_origin(name)],
            ));
            None
        }
    };
    let mut contract = resolve_contract(&LaunchSettings {
        profile,
        binding: Some((name.to_string(), binding.clone())),
        overrides: None,
        inline: None,
        repo_llm_policy: None,
    });
    for diagnostic in early {
        contract.push_diagnostic(diagnostic);
    }
    if let Some(credential) = &binding.credential {
        if released(&contract).contains(credential) {
            let mut origins = contract
                .merged()
                .field("credential-refs")
                .map(|field| field.origins.clone())
                .unwrap_or_default();
            origins.push(binding_origin(name));
            contract.push_diagnostic(FieldDiagnostic::error(
                "credential-refs",
                DiagnosticCode::CredentialNotInterchangeable,
                format!(
                    "{credential} authenticates binding {name}'s event source and is never \
                     released to its runs"
                ),
                origins,
            ));
        }
    }
    contract
}

/// The credential that authenticates a binding's event source: the
/// binding's own `credential`, and never a reference its profile releases to
/// runs.
pub fn source_credential(
    name: &str,
    binding: &ExecutionBindingBody,
    contract: &ResolvedExecutionContract,
) -> Result<String, FieldDiagnostic> {
    let Some(credential) = &binding.credential else {
        return Err(FieldDiagnostic::error(
            "credential",
            DiagnosticCode::CredentialNotInterchangeable,
            format!(
                "binding {name} names no source credential; credential references released to \
                 runs never authenticate an event source"
            ),
            vec![binding_origin(name)],
        ));
    };
    if released(contract).contains(credential) {
        let mut origins = contract
            .merged()
            .field("credential-refs")
            .map(|field| field.origins.clone())
            .unwrap_or_default();
        origins.push(binding_origin(name));
        return Err(FieldDiagnostic::error(
            "credential",
            DiagnosticCode::CredentialNotInterchangeable,
            format!(
                "{credential} is a credential reference released to runs and cannot \
                 authenticate binding {name}'s event source"
            ),
            origins,
        ));
    }
    Ok(credential.clone())
}
