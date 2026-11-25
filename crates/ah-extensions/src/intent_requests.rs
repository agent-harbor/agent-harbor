// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A UI plugin's intent-form requests (`specs/Intents.md` § Capabilities,
//! INT-AREQ5).
//!
//! A UI plugin requests the intent forms it may send in its `ah-plugin.json`
//! under `capabilities.intents`:
//!
//! ```json
//! { "capabilities": { "intents": [
//!     { "form": "session.open-popup", "scope": { "sessions": "viewed" },
//!       "required": true, "reason": "Open the cost popup from the widget" },
//!     { "form": "input-command.prepare", "scope": { "commands": ["search"] },
//!       "required": false, "reason": "Search sessions from the widget" }
//! ] } }
//! ```
//!
//! [`intent_requests_of_plugin_manifest`] turns each entry into the
//! registry's [`CapabilityRequest`]s: `intent.<form>` with the canonical
//! scope, one request per target or command, so the Extension capability
//! model (install approval, the update policies, revocation) governs intent
//! forms exactly as it governs every other grant. It fails closed: an unknown
//! form, a scope the form does not define, an unknown key or a wrong type is
//! an error, and the install that captured the manifest fails.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::capability::{
    CapabilityAccess, CapabilityName, CapabilityRequest, CapabilityScope, IntentSessionReach,
};

/// The most intent entries one plugin manifest may declare.
const MAX_ENTRIES: usize = 64;

/// The most targets or commands one entry may name.
const MAX_SCOPE_VALUES: usize = 64;

/// The longest `reason`, in bytes.
const MAX_REASON_BYTES: usize = 512;

/// The capability requests of a UI plugin manifest's `capabilities.intents`
/// (empty when it declares none).
pub fn intent_requests_of_plugin_manifest(manifest: &Value) -> Result<Vec<CapabilityRequest>> {
    let Some(capabilities) = manifest.get("capabilities") else {
        return Ok(Vec::new());
    };
    let Some(intents) = capabilities.get("intents") else {
        return Ok(Vec::new());
    };
    let entries = intents.as_array().context("capabilities.intents must be an array")?;
    ensure!(
        entries.len() <= MAX_ENTRIES,
        "capabilities.intents declares more than {MAX_ENTRIES} entries"
    );
    let sessions_read = declares_sessions_read(capabilities);
    let mut requests = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let entry = entry
            .as_object()
            .with_context(|| format!("capabilities.intents[{index}] must be an object"))?;
        requests.extend(
            entry_requests(entry, sessions_read)
                .with_context(|| format!("capabilities.intents[{index}]"))?,
        );
    }
    Ok(requests)
}

/// Whether the manifest's `capabilities.sessions` contains `"read"`, which
/// `sessions: "any"` requires (`specs/Intents.md` § Open a session popup).
fn declares_sessions_read(capabilities: &Value) -> bool {
    capabilities
        .get("sessions")
        .and_then(Value::as_array)
        .is_some_and(|values| values.iter().any(|v| v.as_str() == Some("read")))
}

fn entry_requests(
    entry: &Map<String, Value>,
    sessions_read: bool,
) -> Result<Vec<CapabilityRequest>> {
    for key in entry.keys() {
        ensure!(
            matches!(key.as_str(), "form" | "scope" | "required" | "reason"),
            "unknown key {key:?}"
        );
    }
    let form = entry.get("form").and_then(Value::as_str).context("\"form\" must be a string")?;
    let required = match entry.get("required") {
        None => false,
        Some(value) => value.as_bool().context("\"required\" must be a boolean")?,
    };
    let reason = match entry.get("reason") {
        None => String::new(),
        Some(value) => value.as_str().context("\"reason\" must be a string")?.to_string(),
    };
    ensure!(
        reason.len() <= MAX_REASON_BYTES,
        "\"reason\" is longer than {MAX_REASON_BYTES} bytes"
    );
    let scope = entry
        .get("scope")
        .and_then(Value::as_object)
        .context("\"scope\" must be an object")?;

    let (name, scopes) = match form {
        "open-page" => (
            CapabilityName::IntentOpenPage,
            named_scopes(scope, "targets")?,
        ),
        "session.open-popup" => (
            CapabilityName::IntentSessionOpenPopup,
            vec![sessions_scope(scope, sessions_read)?],
        ),
        "account.switch" => (
            CapabilityName::IntentAccountSwitch,
            vec![sessions_scope(scope, sessions_read)?],
        ),
        "input-command.prepare" => (
            CapabilityName::IntentInputCommandPrepare,
            named_scopes(scope, "commands")?,
        ),
        other => bail!("unknown intent form {other:?}"),
    };
    scopes
        .into_iter()
        .map(|scope| {
            // Canonicalize through the registry now, so an invalid value fails
            // the install here rather than when a grant is first computed.
            CapabilityAccess::new(name, scope.clone())
                .map_err(|e| anyhow::anyhow!("{form}: {e}"))?;
            Ok(CapabilityRequest {
                name,
                scope,
                required,
                reason: reason.clone(),
            })
        })
        .collect()
}

/// `{ "<key>": ["a", "b"] }` as one `Named` scope per value.
fn named_scopes(scope: &Map<String, Value>, key: &str) -> Result<Vec<CapabilityScope>> {
    ensure!(
        scope.len() == 1 && scope.contains_key(key),
        "the scope of this form is {{ \"{key}\": [...] }}"
    );
    let values = scope[key]
        .as_array()
        .with_context(|| format!("\"{key}\" must be an array of strings"))?;
    ensure!(!values.is_empty(), "\"{key}\" must name at least one value");
    ensure!(
        values.len() <= MAX_SCOPE_VALUES,
        "\"{key}\" names more than {MAX_SCOPE_VALUES} values"
    );
    values
        .iter()
        .map(|value| {
            let id = value
                .as_str()
                .with_context(|| format!("\"{key}\" must be an array of strings"))?;
            Ok(CapabilityScope::Named { id: id.to_string() })
        })
        .collect()
}

/// `{ "sessions": "viewed" | "any" }`.
fn sessions_scope(scope: &Map<String, Value>, sessions_read: bool) -> Result<CapabilityScope> {
    ensure!(
        scope.len() == 1 && scope.contains_key("sessions"),
        "the scope of this form is {{ \"sessions\": \"viewed\" | \"any\" }}"
    );
    let sessions = match scope["sessions"].as_str() {
        Some("viewed") => IntentSessionReach::Viewed,
        Some("any") => {
            ensure!(
                sessions_read,
                "\"sessions\": \"any\" requires capabilities.sessions to include \"read\""
            );
            IntentSessionReach::Any
        }
        _ => bail!("\"sessions\" must be \"viewed\" or \"any\""),
    };
    Ok(CapabilityScope::IntentSessions { sessions })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_spec_example_becomes_one_request_per_scope_value() {
        let manifest = json!({ "id": "ci-status", "capabilities": {
            "intents": [
                { "form": "session.open-popup", "scope": { "sessions": "viewed" },
                  "required": true, "reason": "Open the cost popup from the widget" },
                { "form": "input-command.prepare", "scope": { "commands": ["search", "s"] },
                  "required": false, "reason": "Search sessions from the widget" },
                { "form": "open-page", "scope": { "targets": ["task"] } }
            ]
        }});
        let requests = intent_requests_of_plugin_manifest(&manifest).unwrap();
        let summary: Vec<_> =
            requests.iter().map(|r| (r.name, r.scope.clone(), r.required)).collect();
        assert_eq!(
            summary,
            vec![
                (
                    CapabilityName::IntentSessionOpenPopup,
                    CapabilityScope::IntentSessions {
                        sessions: IntentSessionReach::Viewed
                    },
                    true
                ),
                (
                    CapabilityName::IntentInputCommandPrepare,
                    CapabilityScope::Named {
                        id: "search".into()
                    },
                    false
                ),
                (
                    CapabilityName::IntentInputCommandPrepare,
                    CapabilityScope::Named { id: "s".into() },
                    false
                ),
                (
                    CapabilityName::IntentOpenPage,
                    CapabilityScope::Named { id: "task".into() },
                    false
                ),
            ]
        );
        assert!(intent_requests_of_plugin_manifest(&json!({ "id": "x" })).unwrap().is_empty());
    }

    #[test]
    fn it_fails_closed() {
        for (intents, why) in [
            (
                json!([{ "form": "session.delete", "scope": { "sessions": "viewed" } }]),
                "unknown form",
            ),
            (
                json!([{ "form": "create", "scope": {} }]),
                "create is not offered",
            ),
            (
                json!([{ "form": "open-page", "scope": { "targets": ["files"] } }]),
                "unknown target",
            ),
            (
                json!([{ "form": "open-page", "scope": { "sessions": "viewed" } }]),
                "scope of another form",
            ),
            (
                json!([{ "form": "open-page", "scope": { "targets": [] } }]),
                "empty targets",
            ),
            (
                json!([{ "form": "session.open-popup", "scope": { "sessions": "all" } }]),
                "unknown reach",
            ),
            (
                json!([{ "form": "session.open-popup", "scope": { "sessions": "any" } }]),
                "any without sessions.read",
            ),
            (
                json!([{ "form": "input-command.prepare", "scope": { "commands": ["Search"] } }]),
                "bad command id",
            ),
            (
                json!([{ "form": "account.switch", "scope": { "sessions": "viewed" }, "granted": true }]),
                "unknown key",
            ),
            (
                json!([{ "form": "account.switch", "scope": { "sessions": "viewed" }, "required": "yes" }]),
                "required not a bool",
            ),
            (json!({ "form": "open-page" }), "not an array"),
        ] {
            let manifest = json!({ "id": "x", "capabilities": { "intents": intents } });
            assert!(
                intent_requests_of_plugin_manifest(&manifest).is_err(),
                "{why} must fail the install"
            );
        }
        // `any` is accepted with sessions.read.
        let manifest = json!({ "id": "x", "capabilities": {
            "sessions": ["read"],
            "intents": [{ "form": "account.switch", "scope": { "sessions": "any" } }]
        }});
        assert_eq!(
            intent_requests_of_plugin_manifest(&manifest).unwrap().len(),
            1
        );
    }
}
