// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Field-level validation of profile contributions and of the merged result.
//!
//! Each contribution is checked on its own first, so a diagnostic names the
//! layer (or override, or inline field) that wrote the bad value; a field that
//! fails is dropped from that contribution rather than merged. The merged
//! result is then checked for what only the combination can violate (`agent`
//! and `agents` set by different layers).
//!
//! Diagnostics name keys and schema-derived reasons, never the contents of a
//! REST object or a schema-failing value: a profile carries credential
//! references, not secrets, but an inline launch can carry a provider API key
//! in a field this module never reports by value either. Identifiers a fix
//! needs (an unknown capability name) are named.

use std::sync::OnceLock;

use ah_config_types::execution_profiles::{
    ExecutionBindingBody, ExecutionProfileBody, ProfileBudget, ProfileNetwork, capabilities,
};
use ah_config_types::sandbox_profiles::NetworkSetting;
use ah_domain_types::AutoAnswerCategory;
use ah_domain_types::executor_features::RequiredFeature;
use ah_rest_api_contract::fleet::FleetConfig;
use ah_rest_api_contract::{
    DiagnosticCode, ExtensionsRequest, FieldDiagnostic, FieldOrigin, RepoConfig, RuntimeConfig,
    SubSessionLaunchEnvelope, TaskExecutorRequest,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::merge::Merged;
use crate::rules::SPLIT_TABLES;

fn compile<T: schemars::JsonSchema>() -> jsonschema::Validator {
    let schema =
        serde_json::to_value(schemars::schema_for!(T)).expect("a generated JSON schema serializes");
    jsonschema::validator_for(&schema).expect("a generated JSON schema compiles")
}

fn profile_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(compile::<ExecutionProfileBody>)
}

fn binding_validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(compile::<ExecutionBindingBody>)
}

/// `/network/mode` → `network.mode`.
fn dotted(pointer: &str) -> String {
    pointer.trim_start_matches('/').replace('/', ".")
}

/// A value-free description of a schema failure (the instance is never read:
/// a value can be a secret in an inline launch).
fn problem(kind: &jsonschema::error::ValidationErrorKind) -> (Option<Vec<String>>, String) {
    use jsonschema::error::ValidationErrorKind as K;
    match kind {
        K::AdditionalProperties { unexpected } => (
            Some(unexpected.clone()),
            "is not a field of this table".to_string(),
        ),
        K::Required { property } => (None, format!("missing required key {property}")),
        K::Type { .. } => (None, "has the wrong type".to_string()),
        K::Enum { options } => (None, format!("is not one of {options}")),
        K::AnyOf | K::OneOfNotValid | K::OneOfMultipleValid => {
            (None, "matches none of the permitted shapes".to_string())
        }
        _ => (None, "does not validate".to_string()),
    }
}

/// Schema diagnostics of `document` against `validator`.
fn schema_diagnostics(
    validator: &jsonschema::Validator,
    document: &Value,
    origin: &FieldOrigin,
) -> Vec<FieldDiagnostic> {
    let mut out = Vec::new();
    for error in validator.iter_errors(document) {
        let path = dotted(&error.instance_path.to_string());
        let (unexpected, message) = problem(&error.kind);
        match unexpected {
            Some(keys) => {
                for key in keys {
                    let field = if path.is_empty() {
                        key
                    } else {
                        format!("{path}.{key}")
                    };
                    out.push(FieldDiagnostic::error(
                        field,
                        DiagnosticCode::SchemaViolation,
                        message.clone(),
                        vec![origin.clone()],
                    ));
                }
            }
            None => out.push(FieldDiagnostic::error(
                if path.is_empty() {
                    "(table)".to_string()
                } else {
                    path
                },
                DiagnosticCode::SchemaViolation,
                message,
                vec![origin.clone()],
            )),
        }
    }
    out
}

/// Validate the execution keys of a binding against [`ExecutionBindingBody`].
/// Empty when valid. (`concurrency` is a binding key; it is not a profile
/// key.)
pub fn validate_binding_table(document: &Value, origin: &FieldOrigin) -> Vec<FieldDiagnostic> {
    schema_diagnostics(binding_validator(), document, origin)
}

/// The field a diagnostic path belongs to: its first segment, or its first two
/// for the split tables.
fn owning_field(path: &str) -> String {
    let mut segments = path.split('.');
    let first = segments.next().unwrap_or_default();
    match (SPLIT_TABLES.contains(&first), segments.next()) {
        (true, Some(second)) => format!("{first}.{second}"),
        _ => first.to_string(),
    }
}

fn remove_field(table: &mut Map<String, Value>, field: &str) {
    match field.split_once('.') {
        Some((outer, inner)) if SPLIT_TABLES.contains(&outer) => {
            if let Some(Value::Object(map)) = table.get_mut(outer) {
                map.remove(inner);
            }
        }
        _ => {
            table.remove(field);
        }
    }
}

fn get_field<'a>(table: &'a Map<String, Value>, field: &str) -> Option<&'a Value> {
    match field.split_once('.') {
        Some((outer, inner)) if SPLIT_TABLES.contains(&outer) => {
            table.get(outer).and_then(|v| v.get(inner))
        }
        _ => table.get(field),
    }
}

/// Check that `field`'s value deserializes as the REST type `T`.
fn rest_shape<T: DeserializeOwned>(
    table: &Map<String, Value>,
    field: &str,
    rest_name: &str,
    origin: &FieldOrigin,
    out: &mut Vec<FieldDiagnostic>,
) -> Option<T> {
    let value = get_field(table, field)?;
    match serde_json::from_value::<T>(value.clone()) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            // serde's message can quote a value; report only its class and
            // the field. The REST type names what is expected.
            let class = match error.classify() {
                serde_json::error::Category::Data => "does not match",
                _ => "is not",
            };
            out.push(FieldDiagnostic::error(
                field,
                DiagnosticCode::SchemaViolation,
                format!("{class} the REST {rest_name} object"),
                vec![origin.clone()],
            ));
            None
        }
    }
}

/// Validate one contribution. Returns the table with every failing field
/// removed, and the diagnostics.
pub fn validate_contribution(
    table: &Map<String, Value>,
    origin: &FieldOrigin,
) -> (Map<String, Value>, Vec<FieldDiagnostic>) {
    let mut out = schema_diagnostics(profile_validator(), &Value::Object(table.clone()), origin);
    let mut valid = table.clone();
    for diagnostic in &out {
        remove_field(&mut valid, &owning_field(&diagnostic.field));
    }
    let before = out.len();

    if let Some(Value::Array(names)) = valid.get("capabilities") {
        for name in names.iter().filter_map(Value::as_str) {
            if !capabilities::is_known(name) {
                out.push(FieldDiagnostic::error(
                    "capabilities",
                    DiagnosticCode::UnknownCapability,
                    format!(
                        "{name} is not a capability; the vocabulary is {}",
                        capabilities::VOCABULARY.join(", ")
                    ),
                    vec![origin.clone()],
                ));
            }
        }
    }
    // SDS7: every `data-sources` entry names a source the configuration
    // vocabulary knows (`ah_config_types::data_sources::DataSourceName`), so a
    // typo is a diagnostic rather than a grant that silently grants nothing.
    if let Some(Value::Array(names)) = valid.get("data-sources") {
        for item in names {
            let problem = match item.as_str() {
                None => Some("entries must be data source names".to_string()),
                Some(name) => ah_config_types::data_sources::DataSourceName::parse(name).err(),
            };
            if let Some(problem) = problem {
                out.push(FieldDiagnostic::error(
                    "data-sources",
                    DiagnosticCode::InvalidValue,
                    problem,
                    vec![origin.clone()],
                ));
            }
        }
    }
    for field in ["credential-refs", "repositories", "projects"] {
        if let Some(Value::Array(items)) = valid.get(field) {
            if items.iter().any(|item| item.as_str().is_none_or(|s| s.trim().is_empty())) {
                out.push(FieldDiagnostic::error(
                    field,
                    DiagnosticCode::InvalidValue,
                    "entries must be non-empty names",
                    vec![origin.clone()],
                ));
            }
        }
    }
    if let Some(sandbox) = valid.get("sandbox") {
        if sandbox.get("profile").is_some() {
            out.push(FieldDiagnostic::error(
                "sandbox.profile",
                DiagnosticCode::ExclusiveFields,
                "a profile selects its sandbox profile with sandbox-profile, not sandbox.profile",
                vec![origin.clone()],
            ));
        }
    }
    if let Some(network) = valid.get("network") {
        if let Ok(network) = serde_json::from_value::<ProfileNetwork>(network.clone()) {
            match (network.mode, network.allowlist.as_ref()) {
                (NetworkSetting::Allowlist, None) => out.push(FieldDiagnostic::error(
                    "network.allowlist",
                    DiagnosticCode::InvalidValue,
                    "mode = \"allowlist\" needs an allowlist",
                    vec![origin.clone()],
                )),
                (mode, Some(_)) if mode != NetworkSetting::Allowlist => {
                    out.push(FieldDiagnostic::error(
                        "network.allowlist",
                        DiagnosticCode::InvalidValue,
                        "an allowlist applies only to mode = \"allowlist\"",
                        vec![origin.clone()],
                    ))
                }
                _ => {}
            }
        }
    }
    if let Some(budget) = valid.get("budget") {
        if let Ok(budget) = serde_json::from_value::<ProfileBudget>(budget.clone()) {
            if !budget.total.is_finite() || budget.total <= 0.0 {
                out.push(FieldDiagnostic::error(
                    "budget.total",
                    DiagnosticCode::InvalidValue,
                    "must be a positive number",
                    vec![origin.clone()],
                ));
            }
        }
    }
    if let Some(Value::Array(categories)) = valid.get("auto-answer") {
        for category in categories {
            if serde_json::from_value::<AutoAnswerCategory>(category.clone()).is_err() {
                out.push(FieldDiagnostic::error(
                    "auto-answer",
                    DiagnosticCode::InvalidValue,
                    "entries must be auto-answer categories (questions, permissions, feedback, \
                     product-decisions, safety-prompts, all, none)",
                    vec![origin.clone()],
                ));
            }
        }
    }
    rest_shape::<RepoConfig>(&valid, "repository-source", "repo", origin, &mut out);
    rest_shape::<TaskExecutorRequest>(&valid, "task-executor", "taskExecutor", origin, &mut out);
    rest_shape::<ExtensionsRequest>(&valid, "extensions", "extensions", origin, &mut out);
    rest_shape::<RuntimeConfig>(&valid, "runtime", "runtime", origin, &mut out);
    if let Some(fleet) =
        rest_shape::<FleetConfig>(&valid, "executor.fleet", "fleet", origin, &mut out)
    {
        if !fleet.required_hosts.is_empty() || !fleet.optional_hosts.is_empty() {
            out.push(FieldDiagnostic::error(
                "executor.fleet",
                DiagnosticCode::ExclusiveFields,
                "hosts belong in executor.required-hosts and executor.optional-hosts",
                vec![origin.clone()],
            ));
        }
    }
    if let Some(Value::Array(requires)) = get_field(&valid, "executor.requires") {
        for requirement in requires {
            if serde_json::from_value::<RequiredFeature>(requirement.clone()).is_err() {
                out.push(FieldDiagnostic::error(
                    "executor.requires",
                    DiagnosticCode::SchemaViolation,
                    "entries must be executor feature requirements ({ feature, versionReq })",
                    vec![origin.clone()],
                ));
            }
        }
    }
    if let Some(envelope) = rest_shape::<SubSessionLaunchEnvelope>(
        &valid,
        "sub-sessions",
        "sub_session_launch",
        origin,
        &mut out,
    ) {
        if envelope.supervisor.is_some() {
            out.push(FieldDiagnostic::error(
                "sub-sessions.supervisor",
                DiagnosticCode::InvalidValue,
                "the supervisor is bound when a session is launched, not configured",
                vec![origin.clone()],
            ));
        } else if let Err(message) = envelope.validate() {
            out.push(FieldDiagnostic::error(
                "sub-sessions",
                DiagnosticCode::InvalidValue,
                message,
                vec![origin.clone()],
            ));
        }
    }
    if let Some(agents) = valid.get("agents") {
        if agents.as_array().is_some_and(Vec::is_empty) {
            out.push(FieldDiagnostic::error(
                "agents",
                DiagnosticCode::InvalidValue,
                "must name at least one agent",
                vec![origin.clone()],
            ));
        }
    }
    for diagnostic in &out[before..] {
        remove_field(&mut valid, &owning_field(&diagnostic.field));
    }
    (valid, out)
}

/// Validate what only the merged result can violate.
pub fn validate_merged(merged: &Merged) -> Vec<FieldDiagnostic> {
    let mut out = Vec::new();
    if let Some(agents) = merged.field("agents") {
        for shorthand in ["agent", "model"] {
            if let Some(field) = merged.field(shorthand) {
                let mut origins = agents.origins.clone();
                origins.extend(field.origins.iter().cloned());
                out.push(FieldDiagnostic::error(
                    shorthand,
                    DiagnosticCode::ExclusiveFields,
                    format!("{shorthand} and agents are both set; set one agent selection"),
                    origins,
                ));
            }
        }
    }
    if let (Some(model), None) = (merged.field("model"), merged.field("agent")) {
        out.push(FieldDiagnostic::error(
            "model",
            DiagnosticCode::ExclusiveFields,
            "model is the model of the agent shorthand; set agent too",
            model.origins.clone(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn origin() -> FieldOrigin {
        FieldOrigin::Override
    }

    #[test]
    fn unknown_keys_are_named_and_dropped() {
        let table = json!({ "concurrency": "queue", "agent": "claude" });
        let (valid, diagnostics) = validate_contribution(table.as_object().unwrap(), &origin());
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].field, "concurrency");
        assert_eq!(diagnostics[0].code, DiagnosticCode::SchemaViolation);
        assert!(valid.contains_key("agent") && !valid.contains_key("concurrency"));
    }

    #[test]
    fn rest_shaped_objects_are_checked_against_the_rest_types() {
        let table = json!({
            "runtime": { "type": "local" },
            "task-executor": { "engine": "not-an-engine" },
            "sub-sessions": { "sandbox": true, "sandboxType": "local", "supervisor": { "sessionId": "s" } },
        });
        let (valid, diagnostics) = validate_contribution(table.as_object().unwrap(), &origin());
        let fields: Vec<&str> = diagnostics.iter().map(|d| d.field.as_str()).collect();
        assert!(fields.contains(&"task-executor"), "{fields:?}");
        assert!(fields.contains(&"sub-sessions.supervisor"), "{fields:?}");
        assert!(valid.contains_key("runtime"));
        assert!(!valid.contains_key("task-executor"));
    }

    #[test]
    fn diagnostics_never_quote_values() {
        let secret = "sk-very-secret-value";
        let table = json!({ "repository-source": { "mode": secret }, "workspace": 7 });
        let (_, diagnostics) = validate_contribution(table.as_object().unwrap(), &origin());
        assert!(!diagnostics.is_empty());
        for diagnostic in diagnostics {
            assert!(!diagnostic.message.contains(secret), "{diagnostic:?}");
        }
    }
}
