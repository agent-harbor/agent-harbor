// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The policy floor's values in the merged document (`specs/Configuration.md` §
//! "Security-critical keys and the monotonic policy floor").
//!
//! A security-critical key ([`SecurityCriticalKey`]) has the value that the
//! floor leaves of its layers' values, and not the last layer's.
//! [`apply_floor_to_document`] puts these values into the merged document, for
//! every key of the closed set, so that whatever reads the document, or a typed
//! section made of it, reads what `ah config --explain-security` reports.
//!
//! A key that is decided somewhere else is named in [`decided_elsewhere`] with
//! the reason. Every other key is written here, a new one included.
//! `secret-shielding.secrets` is written here too, clamped to a trusted layer's
//! list, while the merge replaces lists; once the layers' lists add up, it is
//! decided there and named in [`decided_elsewhere`].

use ah_config_types::policy_floor::{
    ConfigScopeTier, Constraint, KeyRequest, PolicyFloorReport, SecurityCriticalKey, SecurityValue,
    SessionPolicy, apply_policy_floor, intrinsic_safe_value,
};
use serde_json::Value as J;

use crate::merge::insert_dotted;
use crate::otel_floor::{json_value, remove_at, security_value, value_at};
use crate::provenance::{Provenance, Scope};

/// What decides `key`, when that is not [`apply_floor_to_document`]: a key that
/// names one entry of a table whose names the configuration chooses, the keys of
/// `[agent-config]`, and `[extensions] default`.
pub fn decided_elsewhere(key: SecurityCriticalKey) -> Option<&'static str> {
    use SecurityCriticalKey as Key;
    match key {
        Key::DataSourceAgentAccess
        | Key::DataSourceAllowedProviders
        | Key::DataSourceAllowedAccounts
        | Key::DataSourceHumanAccess
        | Key::DataSourceMasking
        | Key::DataSourceReadBudgetSessions
        | Key::DataSourceReadBudgetSnippets
        | Key::DataSourceReadBudgetBytes
        | Key::DataSourceWritable
        | Key::DataSourceReadOnly
        | Key::DataSourceAllowDynamic
        | Key::DataSourceAllowedOperations
        | Key::DataSourceReadBudgetRows => {
            Some("`ah_config_types::data_sources` folds the layers of each source")
        }
        Key::CredentialsAccountPolicyAllowedClassifications
        | Key::CredentialsAccountPolicyAllowedOrganizations
        | Key::CredentialsAccountPolicyAllowedTags
        | Key::CredentialsAccountPolicyAllowedRepos
        | Key::CredentialsAccountPolicyDeniedRepos => {
            Some("`ah_config_types::account_policy` folds the layers of each account")
        }
        Key::CredentialsPasskeyUnattended => {
            Some("`ah_credentials::config` applies the floor to each provider's entry")
        }
        Key::TelemetryOtelHeadersEnv => {
            Some("`otel_floor` applies the floor to each header's entry")
        }
        Key::VcsActivityMetricsAuthors => {
            Some("the loader takes the table from the host's own layers only")
        }
        Key::ExtensionsDefault => {
            Some("`ah_extensions::floor` decides each name of the list from the layers")
        }
        Key::AgentConfigHooks
        | Key::AgentConfigPermissionsAllow
        | Key::AgentConfigPermissionsAsk
        | Key::AgentConfigPermissionsDeny
        | Key::AgentConfigPermissionsApprovalMode
        | Key::AgentConfigPermissionsStrict
        | Key::AgentConfigEnv
        | Key::AgentConfigMcpServerCommand
        | Key::AgentConfigMcpServerUrl
        | Key::AgentConfigCommandShellTemplate
        | Key::AgentConfigAgentSandbox
        | Key::AgentConfigLspServers
        | Key::AgentConfigShell
        | Key::AgentConfigToolEnvironment
        | Key::AgentConfigAdditionalDirectories
        | Key::AgentConfigNative
        | Key::AgentConfigAgentSpecific
        | Key::AgentConfigDangerousCommandGuard => {
            Some("`ah_config_types::agent_config` merges the section by layer, with consent")
        }
        _ => None,
    }
}

/// Put the values of `report` into `document`, the merged document of the layers
/// that `provenance` records.
///
/// `report` is the floor over the values in `provenance`. For each key that a
/// layer sets:
///
/// - a value that the floor honours stays, with the layer that gives it;
/// - otherwise the floor's value is written, in the form that the trusted layer
///   wrote it in, and [`Provenance::winner`] names that layer. A value that no
///   trusted layer wrote has no origin;
/// - a key without a value left is removed, as if no layer set it;
/// - a refused key gets the value that a third-party grant requires. A key
///   without such a value stays: the launch is refused.
///
/// A key that no layer sets stays unset, whatever a grant requires: the readers
/// of such a key ask the report. [`Provenance::changes`] keeps every layer's
/// value.
pub fn apply_floor_to_document(
    document: &mut J,
    provenance: &mut Provenance,
    report: &PolicyFloorReport,
) {
    for row in &report.rows {
        if decided_elsewhere(row.key).is_some() {
            continue;
        }
        let dotted = row.key.dotted();
        let set_by = |wanted: &dyn Fn(Scope, &J) -> bool| {
            let history = provenance.changes.get(dotted)?;
            let (scope, value) = history
                .iter()
                .rev()
                .find(|(scope, value)| !value.is_null() && wanted(*scope, value))?;
            Some((value.clone(), Some(*scope)))
        };
        let Some(requested) = set_by(&|_, _| true) else {
            continue;
        };
        let decided = match (&row.constraint, &row.effective) {
            (Constraint::Honoured, _) => Some(requested),
            (_, Some(effective)) => Some(
                set_by(&|scope, value| {
                    provenance.trust_tier(scope) != ConfigScopeTier::Untrusted
                        && holds(value, effective)
                })
                .unwrap_or_else(|| (json_value(effective), None)),
            ),
            (Constraint::Refused(_), None) => match required_of(row.key) {
                Some(required) => Some((json_value(&required), None)),
                None => continue,
            },
            (_, None) => None,
        };
        let names: Vec<&str> = dotted.split('.').collect();
        let winner = match decided {
            Some((value, winner)) => {
                if value_at(document, &names) != Some(&value) {
                    insert_dotted(document, dotted, value);
                }
                winner
            }
            None => {
                remove_at(document, &names);
                None
            }
        };
        match winner {
            Some(scope) => provenance.winner.insert(dotted.to_string(), scope),
            None => provenance.winner.remove(dotted),
        };
    }
}

/// Whether the JSON `value` is the floor's `effective`.
fn holds(value: &J, effective: &SecurityValue) -> bool {
    json_value(effective) == *value || security_value(value) == *effective
}

/// The value of a refused `key`: the safest one, or else the one that a
/// third-party grant gives a key that no layer sets.
fn required_of(key: SecurityCriticalKey) -> Option<SecurityValue> {
    intrinsic_safe_value(key).or_else(|| {
        let unset = KeyRequest {
            key,
            history: Vec::new(),
        };
        let report = apply_policy_floor(&[unset], SessionPolicy::THIRD_PARTY);
        report.row(key)?.effective.clone()
    })
}
