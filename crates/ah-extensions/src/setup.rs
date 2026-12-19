// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Extension's setup plan (`specs/Extensions.md` § "`[setup]`: adapting an
//! Extension after installation" and § "The setup plan and its operations";
//! milestone VA-I4).
//!
//! - [`SetupSection`] is the manifest's optional `[setup]` table: the setup
//!   prompt (a file reference) and the execution profile the setup session runs
//!   under.
//! - [`SetupOperation`] is one typed change a plan lists: a configuration key at
//!   a scope, an execution profile named `ext:<extension>/<id>`, or a file in
//!   the Extension's state directory. Bindings and credential references are
//!   not operations yet, so a plan naming one does not parse.
//! - [`validate_plan`] checks a whole plan against what a setup session may
//!   change, and names the first operation it may not make.
//! - [`plan_hash`] is the hash the plan's approval request is bound to.
//!
//! This module is pure: it neither reads nor writes configuration. The hub
//! applies and reverts the operations (`ah-rest-server`'s `extension_setup`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The manifest's `[setup]` table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupSection {
    /// The setup prompt, a file reference like `readme`.
    pub prompt: String,
    /// The profile the setup session runs under; the built-in narrow
    /// `extension-setup` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_profile: Option<String>,
}

/// The execution profile a setup session runs under when the manifest names
/// none.
pub const DEFAULT_SETUP_PROFILE: &str = "extension-setup";

/// A configuration scope a `config_key` operation writes at, one of the
/// database tiers of the hub's configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupScope {
    /// The organization's own configuration.
    Org,
    /// A team's configuration, named by `scope_key`.
    Team,
    /// A workspace's configuration, named by `scope_key`.
    Workspace,
    /// A repository's configuration held by the hub, named by `scope_key`.
    Repo,
}

/// One typed operation of a setup plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SetupOperation {
    /// Set a configuration key at a scope. `scope_key` names the team,
    /// workspace or repository (empty for `org`).
    ConfigKey {
        /// The scope the key is written at.
        scope: SetupScope,
        /// The team, workspace or repository (empty for `org`).
        #[serde(default)]
        scope_key: String,
        /// A dotted key, `section.sub.key`.
        key: String,
        /// The key's new value.
        value: serde_json::Value,
    },
    /// Create or replace the execution profile `ext:<extension>/<id>`.
    ExecutionProfile {
        /// The profile's id within the Extension (`[a-z0-9-]`, at most 64).
        id: String,
        /// The profile's table.
        profile: serde_json::Value,
    },
    /// Write a file in the Extension's state directory.
    StateFile {
        /// The path relative to the state directory.
        path: String,
        /// The file's contents.
        contents: String,
    },
}

impl SetupOperation {
    /// A short name for the operation's target, for records and messages.
    pub fn target(&self, extension: &str) -> String {
        match self {
            Self::ConfigKey {
                scope,
                scope_key,
                key,
                ..
            } => {
                let scope = serde_json::to_value(scope)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default();
                if scope_key.is_empty() {
                    format!("config {scope}: {key}")
                } else {
                    format!("config {scope} {scope_key}: {key}")
                }
            }
            Self::ExecutionProfile { id, .. } => {
                format!("execution profile {}", profile_name(extension, id))
            }
            Self::StateFile { path, .. } => format!("state file {path}"),
        }
    }
}

/// The name of an execution profile a setup creates.
pub fn profile_name(extension: &str, id: &str) -> String {
    format!("ext:{extension}/{id}")
}

/// Why a plan is refused, naming the first operation a setup may not make.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("operation {index}: {reason}")]
pub struct PlanRefusal {
    /// The refused operation's position in the plan.
    pub index: usize,
    /// Why a setup may not make it.
    pub reason: String,
}

/// The most operations one plan may list.
pub const MAX_OPERATIONS: usize = 256;
/// The largest state file a plan may write, in bytes.
pub const MAX_STATE_FILE_BYTES: usize = 1 << 20;

/// Top-level configuration sections a setup may never write
/// (`specs/Extensions.md`, "What a setup session may change" and the
/// conditions): the capability policy, grants, presets and the organization
/// cap (`org`, `capability_policy`); other Extensions' configuration and
/// enablement (`extensions`, `extras`); credentials, network and sandbox
/// posture, which would widen the install grant; inbound and voice authority
/// policies; and execution profiles, which a plan creates only through its own
/// operation so they are named `ext:<extension>/<id>`.
pub const FORBIDDEN_SECTIONS: &[&str] = &[
    "org",
    "capability_policy",
    "extensions",
    "extras",
    "execution-profiles",
    "credential_storage",
    "credentials",
    "key_scopes",
    "network",
    "llm_policy",
    "llm_proxy",
    "account_policy",
    "policy_floor",
    "sandbox",
    "sandbox_defaults",
    "sandbox_profiles",
    "secret_shielding",
    "session_trust",
    "spend",
    "sudo",
    "inbound_email",
    "inbound-agent-policies",
    "inbound_agent_policies",
    "voice",
];

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 256
        && key.split('.').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// A state-file path: relative, made of plain components (no `..`, `.`,
/// empty or hidden-root parts), at most 256 bytes.
fn valid_state_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 256
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Check every operation of a plan for `extension` against what a setup may
/// change; the first it may not make refuses the whole plan.
pub fn validate_plan(extension: &str, operations: &[SetupOperation]) -> Result<(), PlanRefusal> {
    let refuse = |index: usize, reason: String| Err(PlanRefusal { index, reason });
    if operations.is_empty() {
        return refuse(0, "a plan lists at least one operation".into());
    }
    if operations.len() > MAX_OPERATIONS {
        return refuse(
            MAX_OPERATIONS,
            format!("a plan lists at most {MAX_OPERATIONS} operations"),
        );
    }
    for (index, op) in operations.iter().enumerate() {
        match op {
            SetupOperation::ConfigKey {
                scope,
                scope_key,
                key,
                ..
            } => {
                if !valid_key(key) {
                    return refuse(index, format!("`{key}` is not a configuration key"));
                }
                let section = key.split('.').next().unwrap_or_default();
                if FORBIDDEN_SECTIONS.contains(&section) {
                    return refuse(index, format!("a setup may not write `{section}`"));
                }
                match (scope, scope_key.is_empty()) {
                    (SetupScope::Org, false) => {
                        return refuse(index, "an org key takes no scope_key".into());
                    }
                    (SetupScope::Team | SetupScope::Workspace | SetupScope::Repo, true) => {
                        return refuse(index, "this scope needs a scope_key".into());
                    }
                    _ => {}
                }
            }
            SetupOperation::ExecutionProfile { id, profile } => {
                if !valid_id(id) {
                    return refuse(
                        index,
                        format!("`{id}` is not a profile id (lowercase letters, digits, `-`)"),
                    );
                }
                if !profile.is_object() {
                    return refuse(index, "a profile is a table".into());
                }
            }
            SetupOperation::StateFile { path, contents } => {
                if !valid_state_path(path) {
                    return refuse(
                        index,
                        format!("`{path}` is not a path inside the state directory"),
                    );
                }
                if contents.len() > MAX_STATE_FILE_BYTES {
                    return refuse(
                        index,
                        format!("a state file is at most {MAX_STATE_FILE_BYTES} bytes"),
                    );
                }
            }
        }
        let target = op.target(extension);
        if operations[..index].iter().any(|earlier| earlier.target(extension) == target) {
            return refuse(index, format!("{target} is changed twice"));
        }
    }
    Ok(())
}

/// The SHA-256 of the plan's canonical JSON, hex: what its approval request
/// is bound to. `serde_json` serializes a `Value` object's keys in sorted
/// order (no `preserve_order`), so equal plans hash equally.
pub fn plan_hash(extension: &str, operations: &[SetupOperation]) -> String {
    let canonical = serde_json::json!({ "extension": extension, "operations": operations });
    let bytes = serde_json::to_vec(&canonical).expect("a plan serializes");
    Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ops(value: serde_json::Value) -> Vec<SetupOperation> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn the_three_kinds_parse_and_others_do_not() {
        let plan = ops(json!([
            {"kind": "config_key", "scope": "workspace", "scope_key": "w1", "key": "toy.room", "value": "kitchen"},
            {"kind": "execution_profile", "id": "lesson", "profile": {"agent": "claude"}},
            {"kind": "state_file", "path": "lessons/1.md", "contents": "A"}
        ]));
        assert_eq!(plan.len(), 3);
        for refused in [
            json!([{"kind": "binding", "id": "b"}]),
            json!([{"kind": "credential_reference", "service": "s"}]),
            json!([{"kind": "state_file", "path": "a", "contents": "b", "mode": "0777"}]),
        ] {
            assert!(serde_json::from_value::<Vec<SetupOperation>>(refused).is_err());
        }
    }

    #[test]
    fn a_valid_plan_passes() {
        let plan = ops(json!([
            {"kind": "config_key", "scope": "org", "key": "toy.characters", "value": ["a"]},
            {"kind": "execution_profile", "id": "lesson", "profile": {}},
            {"kind": "state_file", "path": "lessons/1.md", "contents": "A"}
        ]));
        assert_eq!(validate_plan("toy", &plan), Ok(()));
    }

    #[test]
    fn forbidden_writes_are_refused_with_their_index() {
        for (section, at) in [
            ("org.capability_policy.cap", 1),
            ("capability_policy.effects", 1),
            ("extensions.other.enabled", 1),
            ("voice.authority", 1),
            ("network.allow", 1),
            ("execution-profiles.x", 1),
        ] {
            let plan = ops(json!([
                {"kind": "state_file", "path": "a", "contents": ""},
                {"kind": "config_key", "scope": "org", "key": section, "value": 1}
            ]));
            assert_eq!(
                validate_plan("toy", &plan).unwrap_err().index,
                at,
                "{section}"
            );
        }
    }

    #[test]
    fn malformed_targets_are_refused() {
        for bad in [
            json!({"kind": "config_key", "scope": "org", "key": "", "value": 1}),
            json!({"kind": "config_key", "scope": "org", "key": "a..b", "value": 1}),
            json!({"kind": "config_key", "scope": "org", "scope_key": "x", "key": "a", "value": 1}),
            json!({"kind": "config_key", "scope": "repo", "key": "a", "value": 1}),
            json!({"kind": "execution_profile", "id": "Bad Id", "profile": {}}),
            json!({"kind": "execution_profile", "id": "ok", "profile": "not a table"}),
            json!({"kind": "state_file", "path": "../escape", "contents": ""}),
            json!({"kind": "state_file", "path": "/abs", "contents": ""}),
            json!({"kind": "state_file", "path": "a//b", "contents": ""}),
            json!({"kind": "state_file", "path": "a/./b", "contents": ""}),
        ] {
            let plan = ops(json!([bad.clone()]));
            assert_eq!(validate_plan("toy", &plan).unwrap_err().index, 0, "{bad}");
        }
        assert!(validate_plan("toy", &[]).is_err());
    }

    #[test]
    fn a_target_changed_twice_is_refused() {
        let plan = ops(json!([
            {"kind": "state_file", "path": "a", "contents": "1"},
            {"kind": "state_file", "path": "a", "contents": "2"}
        ]));
        assert_eq!(validate_plan("toy", &plan).unwrap_err().index, 1);
    }

    #[test]
    fn the_hash_binds_the_plan_and_its_extension() {
        let a = ops(json!([{"kind": "state_file", "path": "a", "contents": "1"}]));
        let b = ops(json!([{"kind": "state_file", "path": "a", "contents": "2"}]));
        assert_eq!(plan_hash("toy", &a), plan_hash("toy", &a.clone()));
        assert_ne!(plan_hash("toy", &a), plan_hash("toy", &b));
        assert_ne!(plan_hash("toy", &a), plan_hash("other", &a));
        assert_eq!(plan_hash("toy", &a).len(), 64);
        // Key order inside a value does not change the hash.
        let x = ops(json!([{"kind": "execution_profile", "id": "p", "profile": {"a": 1, "b": 2}}]));
        let y = ops(json!([{"kind": "execution_profile", "id": "p", "profile": {"b": 2, "a": 1}}]));
        assert_eq!(plan_hash("toy", &x), plan_hash("toy", &y));
    }

    #[test]
    fn the_manifest_section_is_strict() {
        let s: SetupSection = serde_json::from_value(json!({"prompt": "setup/setup.md"})).unwrap();
        assert_eq!(s.execution_profile, None);
        assert!(
            serde_json::from_value::<SetupSection>(json!({"prompt": "p", "hook": "x"})).is_err()
        );
    }
}
